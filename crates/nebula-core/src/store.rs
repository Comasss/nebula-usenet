// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Archivos de la carpeta de datos (ajustes, cola, historial…).
//! - Se escriben enteros en un archivo temporal, se fuerza su paso al disco y se renombran: tras un
//!   corte de luz queda la versión vieja o la nueva, nunca una a medias.
//! - De los que no se pueden rehacer (ajustes, usuario de la web, emparejamientos) se guarda además
//!   la versión anterior en `<nombre>.bak`.
//! - Al leer, «no existe» no es lo mismo que «no se puede leer»: un archivo dañado no se trata como
//!   un primer arranque ni se sobrescribe con valores por defecto.
//! - En Unix solo los puede leer su dueño (600): llevan contraseñas y direcciones con claves.
//! - Un solo proceso a la vez por carpeta (`lock_dir`).
use parking_lot::Mutex;
use serde::de::{DeserializeOwned, IgnoredAny};
use std::collections::HashMap;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

/// Un archivo que no se ha podido leer.
#[derive(Debug, Clone)]
pub struct Damaged {
    pub path: PathBuf,
    pub error: String,
    /// Dónde se ha apartado, si se ha apartado.
    pub kept: Option<PathBuf>,
}

/// Lo que hay en un archivo de la carpeta de datos.
#[derive(Debug)]
pub enum Stored<T> {
    /// No existe: primer arranque, o borrado a propósito.
    Missing,
    Ok(T),
    /// Estaba dañado y se ha recuperado la versión anterior (`.bak`). El dañado queda apartado.
    Restored(T, Damaged),
    /// No se puede leer ni hay copia que sirva. El archivo sigue donde estaba.
    Unreadable(Damaged),
}

fn sibling(path: &Path, ext: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(ext);
    path.with_file_name(name)
}

/// Un cerrojo por archivo: dos escrituras a la vez comparten el temporal.
fn lock_of(path: &Path) -> Arc<Mutex<()>> {
    static LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = LazyLock::new(Default::default);
    LOCKS.lock().entry(path.to_path_buf()).or_default().clone()
}

/// Escribe `data` en `path` sin que pueda quedar a medias.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    let lock = lock_of(path);
    let _g = lock.lock();
    replace(path, data)
}

/// Como `write_atomic`, guardando antes la versión anterior en `<nombre>.bak`.
pub fn write_backed(path: &Path, data: &[u8]) -> Result<(), String> {
    let lock = lock_of(path);
    let _g = lock.lock();
    if let Ok(old) = std::fs::read(path) {
        if old == data {
            return Ok(());
        }
        // Una versión rota no pisa la copia buena.
        if serde_json::from_slice::<IgnoredAny>(&old).is_ok() {
            replace(&sibling(path, "bak"), &old)?;
        }
    }
    replace(path, data)
}

fn replace(path: &Path, data: &[u8]) -> Result<(), String> {
    let tmp = sibling(path, "tmp");
    if let Err(e) = write_private(&tmp, data) {
        let _ = std::fs::remove_file(&tmp);
        return Err(t!("err.writeFile", path = tmp.display(), error = e));
    }
    rename(&tmp, path).map_err(|e| t!("err.saveFile", path = path.display(), error = e))?;
    sync_parent(path);
    Ok(())
}

/// Escribe un archivo nuevo que solo puede leer su dueño, y fuerza su paso al disco.
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    // Uno que sobró de antes podría tener otros permisos.
    let _ = std::fs::remove_file(path);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut f = opts.open(path)?;
    f.write_all(data)?;
    // Sin esto, tras un corte de luz el nombre nuevo puede apuntar a un archivo vacío.
    f.sync_all()
}

fn sync_parent(path: &Path) {
    #[cfg(unix)]
    if let Some(dir) = path.parent().and_then(|d| std::fs::File::open(d).ok()) {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Crea un archivo entero o ninguno, sin pisar el que hubiera (devuelve `false`).
pub fn create_private(path: &Path, data: &[u8]) -> std::io::Result<bool> {
    let tmp = sibling(path, &format!("{}.tmp", std::process::id()));
    write_private(&tmp, data)?;
    // Un enlace falla si el nombre ya existe. Donde no los hay (exFAT, algunas carpetas de red), se renombra.
    let made = match std::fs::hard_link(&tmp, path) {
        Ok(()) => Ok(true),
        Err(_) if path.exists() => Ok(false),
        Err(_) => std::fs::rename(&tmp, path).map(|_| true),
    };
    let _ = std::fs::remove_file(&tmp);
    sync_parent(path);
    made
}

/// Los guardados por versiones anteriores los podía leer cualquiera.
fn make_private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o077 != 0) {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Reserva la carpeta de datos: con dos procesos en ella, cada uno pisaría la cola y los ajustes del otro.
/// Vale mientras no se suelte lo que devuelve (nada si esa carpeta no admite bloqueos, como algunas de red).
pub fn lock_dir(data: &Path) -> Result<Option<std::fs::File>, String> {
    let path = data.join("nebula.lock");
    let file = match std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path) {
        Ok(f) => f,
        Err(e) => {
            crate::lwarn!("{}", t!("store.noLock", path = path.display(), error = e));
            return Ok(None);
        }
    };
    // Al actualizar o reiniciar, el anterior puede estar acabando de guardar.
    for _ in 0..20 {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(500)),
            Err(std::fs::TryLockError::Error(e)) => {
                crate::lwarn!("{}", t!("store.noLock", path = path.display(), error = e));
                return Ok(None);
            }
        }
    }
    Err(t!("store.inUse", path = data.display()))
}

/// Renombra. En Windows un antivirus puede tener el archivo abierto un instante: se insiste un poco.
fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(e) if cfg!(windows) && e.kind() == ErrorKind::PermissionDenied && tries < 10 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            r => return r,
        }
    }
}

enum ReadError {
    Missing,
    Io(String),
    Parse(String),
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, ReadError> {
    let mut tries = 0;
    let data = loop {
        match std::fs::read(path) {
            Ok(d) => break d,
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(ReadError::Missing),
            // Puede tenerlo abierto otro programa un momento (antivirus, copia de seguridad).
            Err(_) if tries < 10 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(ReadError::Io(e.to_string())),
        }
    };
    if data.is_empty() {
        return Err(ReadError::Parse(t!("store.empty")));
    }
    serde_json::from_slice(&data).map_err(|e| ReadError::Parse(e.to_string()))
}

/// Lee un archivo JSON sin tocar nada. `None` si no existe o no se puede leer.
pub fn peek<T: DeserializeOwned>(path: &Path) -> Option<T> {
    read_json(path).ok()
}

/// Lee un archivo de los que se guardan con `write_backed`. Si está dañado y su `.bak` sirve, se
/// recupera de ella.
pub fn read_backed<T: DeserializeOwned>(path: &Path) -> Stored<T> {
    let bak = sibling(path, "bak");
    make_private(path);
    make_private(&bak);
    let error = match read_json(path) {
        Ok(v) => {
            // Uno que aún no tenía copia (de una versión anterior, o guardado una sola vez).
            if !bak.exists() {
                let _ = std::fs::copy(path, &bak);
            }
            return Stored::Ok(v);
        }
        Err(ReadError::Missing) => return Stored::Missing,
        Err(ReadError::Io(e) | ReadError::Parse(e)) => e,
    };
    let mut damaged = Damaged { path: path.to_path_buf(), error, kept: None };
    if let Ok(v) = read_json(&bak) {
        damaged.kept = set_aside(path);
        // La copia ocupa su sitio ya: si se cierra antes de guardar, no parecerá un primer arranque.
        if damaged.kept.is_some() && std::fs::copy(&bak, path).is_ok() {
            return Stored::Restored(v, damaged);
        }
    }
    Stored::Unreadable(damaged)
}

/// Aparta un archivo dañado (`<nombre>.damaged-<fecha>`) para no perder lo que se pueda salvar.
pub fn set_aside(path: &Path) -> Option<PathBuf> {
    let to = sibling(path, &format!("damaged-{}", crate::util::now_secs()));
    rename(path, &to).ok().map(|_| to)
}

/// Avisos sobre archivos dañados, para enseñarlos cuando la interfaz esté lista.
static NOTICES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Apunta un aviso en el registro y para la interfaz.
pub fn notice(msg: String) {
    crate::lerror!("{}", msg);
    NOTICES.lock().push(msg);
}

pub fn take_notices() -> Vec<String> {
    std::mem::take(&mut *NOTICES.lock())
}

impl<T> Stored<T> {
    /// Para lo que no impide seguir: si no se puede leer, se aparta, se avisa y se empieza de cero.
    pub fn or_aside(self) -> Option<T> {
        match self {
            Stored::Ok(v) => Some(v),
            Stored::Missing => None,
            Stored::Restored(v, d) => {
                notice(restored_message(&d));
                Some(v)
            }
            Stored::Unreadable(mut d) => {
                d.kept = set_aside(&d.path);
                notice(aside_message(&d));
                None
            }
        }
    }
}

/// Lee un archivo sin copia (cola, historial, estadísticas…). Si está dañado se aparta y se avisa.
pub fn read_or_aside<T: DeserializeOwned>(path: &Path) -> Option<T> {
    make_private(path);
    match read_json(path) {
        Ok(v) => Stored::Ok(v),
        Err(ReadError::Missing) => Stored::Missing,
        Err(ReadError::Io(error) | ReadError::Parse(error)) => Stored::Unreadable(Damaged { path: path.to_path_buf(), error, kept: None }),
    }
    .or_aside()
}

fn name(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().to_string()
}

pub fn restored_message(d: &Damaged) -> String {
    t!("store.restored", file = name(&d.path), error = d.error, kept = d.kept.as_deref().map(name).unwrap_or_default())
}

pub fn aside_message(d: &Damaged) -> String {
    match &d.kept {
        Some(k) => t!("store.aside", file = name(&d.path), error = d.error, kept = name(k)),
        None => t!("store.unreadable", file = d.path.display(), error = d.error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        let d = std::env::temp_dir().join(format!("nebula-store-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn one_process_per_folder() {
        let dir = dir();
        let held = lock_dir(&dir).unwrap();
        assert!(held.is_some());
        // Otra apertura del archivo es como otro proceso: no puede hasta que el primero lo suelta.
        let other = dir.clone();
        let t = std::thread::spawn(move || lock_dir(&other));
        std::thread::sleep(Duration::from_millis(1200));
        assert!(!t.is_finished());
        drop(held);
        assert!(t.join().unwrap().unwrap().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_file_never_replaces_another() {
        let dir = dir();
        let path = dir.join("secret.key");
        assert!(create_private(&path, b"uno").unwrap());
        assert!(!create_private(&path, b"dos").unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"uno");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no quedan temporales");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            // Lo que dejó abierto una versión anterior se cierra al leerlo.
            let old = dir.join("queue.json");
            std::fs::write(&old, b"[1]").unwrap();
            std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(read_or_aside::<Vec<u32>>(&old), Some(vec![1]));
            assert_eq!(mode(&old), 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_file_comes_back_from_its_copy() {
        let dir = dir();
        let path = dir.join("config.json");
        assert!(matches!(read_backed::<Vec<u32>>(&path), Stored::Missing));
        write_backed(&path, b"[0]").unwrap();
        // Aunque solo se haya guardado una vez, al leerlo ya tiene copia.
        assert!(matches!(read_backed::<Vec<u32>>(&path), Stored::Ok(v) if v == [0]));
        assert!(sibling(&path, "bak").exists());
        write_backed(&path, b"[1]").unwrap();
        write_backed(&path, b"[1,2]").unwrap();
        assert!(matches!(read_backed::<Vec<u32>>(&path), Stored::Ok(v) if v == [1, 2]));
        // Un corte de luz a mitad de escritura (o un disco que devuelve ceros).
        for broken in [&b"[1,"[..], b"", b"\0\0\0\0"] {
            std::fs::write(&path, broken).unwrap();
            let Stored::Restored(v, d) = read_backed::<Vec<u32>>(&path) else { panic!("sin recuperar") };
            assert_eq!(v, [1]);
            assert_eq!(std::fs::read(d.kept.unwrap()).unwrap(), broken);
            // Ha vuelto a su sitio.
            assert!(matches!(read_backed::<Vec<u32>>(&path), Stored::Ok(v) if v == [1]));
        }
        // Guardar encima de un archivo roto no estropea la copia buena.
        write_backed(&path, b"[5]").unwrap();
        std::fs::write(&path, b"{roto").unwrap();
        write_backed(&path, b"[6]").unwrap();
        std::fs::write(&path, b"{roto").unwrap();
        assert!(matches!(read_backed::<Vec<u32>>(&path), Stored::Restored(v, _) if v == [1]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn without_a_copy_nothing_is_touched() {
        let dir = dir();
        let path = dir.join("auth.json");
        std::fs::write(&path, b"{\"usuario\":").unwrap();
        assert!(matches!(read_backed::<HashMap<String, String>>(&path), Stored::Unreadable(d) if d.kept.is_none() && !d.error.is_empty()));
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"usuario\":");
        // Lo prescindible se aparta y se empieza de cero.
        assert!(read_or_aside::<Vec<u32>>(&path).is_none() && !path.exists());
        let kept = std::fs::read_dir(&dir).unwrap().flatten().find(|f| f.file_name().to_string_lossy().starts_with("auth.json.damaged-")).unwrap();
        assert_eq!(std::fs::read(kept.path()).unwrap(), b"{\"usuario\":");
        assert!(take_notices().iter().any(|n| n.contains("auth.json")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn simultaneous_writes_leave_one_whole_version() {
        let dir = dir();
        let path = dir.join("queue.json");
        let versions: Vec<Vec<u8>> = (0..8).map(|n| serde_json::to_vec(&vec![n; 20_000 + n]).unwrap()).collect();
        std::thread::scope(|s| {
            for v in &versions {
                let path = &path;
                s.spawn(move || {
                    for _ in 0..5 {
                        write_atomic(path, v).unwrap();
                    }
                });
            }
        });
        assert!(versions.contains(&std::fs::read(&path).unwrap()));
        assert!(!sibling(&path, "tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn private_files_and_copies_are_only_for_their_owner() {
        use std::os::unix::fs::PermissionsExt;
        let dir = dir();
        let path = dir.join("auth.json");
        write_backed(&path, b"1").unwrap();
        write_backed(&path, b"2").unwrap();
        for p in [path.clone(), sibling(&path, "bak")] {
            assert_eq!(std::fs::metadata(p).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
