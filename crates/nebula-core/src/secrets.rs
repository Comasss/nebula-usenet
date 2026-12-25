// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Cifrado de las contraseñas y claves que se guardan en config.json (campos `*Enc`).
//! - Windows: DPAPI, ligado al usuario de Windows.
//! - Android: base64. config.json vive en la carpeta privada de la app, a la que no llegan
//!   otras apps.
//! - Linux, macOS…: ChaCha20-Poly1305 con una clave aleatoria en `secret.key` dentro de la carpeta
//!   de datos (solo legible por su dueño, 600). Se guarda como `v1:<base64(nonce + cifrado)>`;
//!   lo guardado antes en base64 se sigue leyendo y se cifra al volver a guardar.
//!   La app de escritorio guarda esa clave en el llavero del sistema (Llavero de macOS, libsecret
//!   en Linux) con [`set_key_store`]; el archivo queda solo como reserva si el llavero no funciona.
//!   Un llavero que falla (bloqueado) no es un llavero vacío: su clave no se sustituye.
//!   Si la clave no se puede leer ni crear, no se guarda nada en claro: `protect` falla.
use base64::Engine as _;
#[cfg(not(any(windows, target_os = "android")))]
use std::path::{Path, PathBuf};
#[cfg(not(any(windows, target_os = "android")))]
use std::sync::OnceLock;

#[cfg(not(any(windows, target_os = "android")))]
static KEY_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Carpeta donde vive la clave (la de datos). Sin llamar a esto, fuera de Windows y Android se
/// guarda en base64 como antes.
pub fn init(data_dir: &std::path::Path) {
    #[cfg(not(any(windows, target_os = "android")))]
    let _ = KEY_DIR.set(data_dir.to_path_buf());
    #[cfg(any(windows, target_os = "android"))]
    let _ = data_dir;
}

// ---- DPAPI: cifra la contraseña ligada al usuario de Windows ----

#[cfg(windows)]
pub fn protect(plain: &str) -> Option<String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CRYPT_INTEGER_BLOB};
    let data = plain.as_bytes();
    unsafe {
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        let ok = CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            &mut output,
        );
        if ok == 0 {
            return None;
        }
        let v = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData as _);
        Some(base64::engine::general_purpose::STANDARD.encode(v))
    }
}

#[cfg(windows)]
pub fn unprotect(enc: &str) -> Option<String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB};
    let data = base64::engine::general_purpose::STANDARD.decode(enc).ok()?;
    unsafe {
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        let ok = CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            &mut output,
        );
        if ok == 0 {
            return None;
        }
        let v = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData as _);
        String::from_utf8(v).ok()
    }
}

#[cfg(target_os = "android")]
pub fn protect(plain: &str) -> Option<String> {
    Some(base64::engine::general_purpose::STANDARD.encode(plain.as_bytes()))
}

#[cfg(target_os = "android")]
pub fn unprotect(enc: &str) -> Option<String> {
    let v = base64::engine::general_purpose::STANDARD.decode(enc).ok()?;
    String::from_utf8(v).ok()
}

#[cfg(not(any(windows, target_os = "android")))]
const PREFIX: &str = "v1:";

/// Un llavero del sistema donde guardar la clave en vez de en `secret.key`.
pub trait KeyStore: Send + Sync {
    /// La clave guardada, `None` si no hay ninguna, o el error si no se puede saber.
    fn get(&self) -> Result<Option<Vec<u8>>, String>;
    fn set(&self, key: &[u8]) -> bool;
}

#[cfg(not(any(windows, target_os = "android")))]
static STORE: OnceLock<Box<dyn KeyStore>> = OnceLock::new();

/// Usar un llavero para la clave. Hay que llamarlo antes de leer los ajustes.
pub fn set_key_store(store: Box<dyn KeyStore>) {
    #[cfg(not(any(windows, target_os = "android")))]
    let _ = STORE.set(store);
    #[cfg(any(windows, target_os = "android"))]
    let _ = store;
}

/// Usar las claves que haya sin crear ninguna ni tocar el llavero: los ajustes son de otro programa (la línea de
/// comandos lee los de la app).
pub fn read_only() {
    #[cfg(not(any(windows, target_os = "android")))]
    let _ = BORROWED.set(());
}

#[cfg(not(any(windows, target_os = "android")))]
static BORROWED: OnceLock<()> = OnceLock::new();

/// Las claves: con `main` se cifra; `old` solo sirve para descifrar.
#[cfg(not(any(windows, target_os = "android")))]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Keys {
    main: [u8; 32],
    old: Option<[u8; 32]>,
}

/// La clave de `secret.key`, creada (600) la primera vez, o la del llavero.
#[cfg(not(any(windows, target_os = "android")))]
fn keys() -> Option<Keys> {
    static KEYS: OnceLock<Option<Keys>> = OnceLock::new();
    *KEYS.get_or_init(|| {
        let file = KEY_DIR.get()?.join("secret.key");
        if BORROWED.get().is_some() {
            return borrowed(STORE.get().map(|s| s.as_ref()), &file);
        }
        match STORE.get() {
            Some(store) => with_store(store.as_ref(), &file),
            None => Some(Keys { main: load_or_create(&file)?, old: None }),
        }
    })
}

/// Las que ya hay, en el llavero y en el archivo.
#[cfg(not(any(windows, target_os = "android")))]
fn borrowed(store: Option<&dyn KeyStore>, file: &Path) -> Option<Keys> {
    let on_file = std::fs::read(file).ok().and_then(|v| <[u8; 32]>::try_from(v).ok());
    let kept = store.and_then(|s| s.get().ok()?).and_then(|v| <[u8; 32]>::try_from(v).ok());
    Some(Keys { main: kept.or(on_file)?, old: on_file })
}

/// La clave con llavero: la del llavero si hay; si no, la del archivo (o una nueva) pasa al
/// llavero, y el archivo se borra solo cuando se ha comprobado que el llavero la devuelve igual.
/// Si el llavero falla, todo sigue con el archivo y al llavero no se le toca lo que tenga.
#[cfg(not(any(windows, target_os = "android")))]
fn with_store(store: &dyn KeyStore, file: &Path) -> Option<Keys> {
    match store.get().map(|k| k.map(<[u8; 32]>::try_from)) {
        Ok(Some(Ok(main))) => {
            let on_file = std::fs::read(file).ok().and_then(|v| <[u8; 32]>::try_from(v).ok());
            if on_file == Some(main) {
                // Un archivo que sobró de antes, con la misma clave: ya no hace falta.
                let _ = std::fs::remove_file(file);
            }
            // Con otra, es de cuando falló el llavero: lo que se cifró entonces aún se puede leer.
            Some(Keys { main, old: on_file.filter(|k| *k != main) })
        }
        Ok(None) => {
            let k = load_or_create(file)?;
            if store.set(&k) && store.get().is_ok_and(|v| v.as_deref() == Some(&k[..])) {
                let _ = std::fs::remove_file(file);
            }
            Some(Keys { main: k, old: None })
        }
        Ok(Some(Err(_))) | Err(_) => Some(Keys { main: load_or_create(file)?, old: None }),
    }
}

#[cfg(not(any(windows, target_os = "android")))]
fn load_or_create(path: &Path) -> Option<[u8; 32]> {
    match std::fs::read(path) {
        Ok(v) => match <[u8; 32]>::try_from(v) {
            Ok(k) => return Some(k),
            // Vacío o cortado (un corte de luz al crearlo): con él no se puede descifrar nada. Se aparta
            // y se empieza con otra, avisando de que hay que volver a escribir las contraseñas.
            Err(_) => {
                let kept = crate::store::set_aside(path)?;
                crate::store::notice(t!("store.keyDamaged", kept = crate::util::file_name(&kept)));
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            crate::lerror!("{}", t!("store.unreadable", file = path.display(), error = e));
            return None;
        }
    }
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(uuid::Uuid::new_v4().as_bytes());
    h.update(uuid::Uuid::new_v4().as_bytes());
    let key: [u8; 32] = h.finalize().into();
    let _ = std::fs::create_dir_all(path.parent()?);
    match crate::store::create_private(path, &key) {
        Ok(true) => Some(key),
        // Otro proceso la creó a la vez: se usa la suya.
        Ok(false) => std::fs::read(path).ok()?.try_into().ok(),
        Err(e) => {
            crate::lerror!("{}", t!("err.saveFile", path = path.display(), error = e));
            None
        }
    }
}

#[cfg(not(any(windows, target_os = "android")))]
pub fn protect(plain: &str) -> Option<String> {
    use chacha20poly1305::aead::{Aead, KeyInit};
    use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
    let b64 = base64::engine::general_purpose::STANDARD;
    if KEY_DIR.get().is_none() {
        // Sin carpeta de datos no hay dónde guardar una clave.
        return Some(b64.encode(plain.as_bytes()));
    }
    // Sin clave es mejor no guardar que hacerlo en claro sin decirlo.
    let k = keys()?;
    let nonce: [u8; 12] = uuid::Uuid::new_v4().as_bytes()[..12].try_into().ok()?;
    let ct = ChaCha20Poly1305::new(Key::from_slice(&k.main)).encrypt(Nonce::from_slice(&nonce), plain.as_bytes()).ok()?;
    let mut out = nonce.to_vec();
    out.extend_from_slice(&ct);
    Some(format!("{}{}", PREFIX, b64.encode(out)))
}

#[cfg(not(any(windows, target_os = "android")))]
pub fn unprotect(enc: &str) -> Option<String> {
    use chacha20poly1305::aead::{Aead, KeyInit};
    use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
    let b64 = base64::engine::general_purpose::STANDARD;
    let Some(rest) = enc.strip_prefix(PREFIX) else {
        // Guardado antes en base64.
        return String::from_utf8(b64.decode(enc).ok()?).ok();
    };
    let data = b64.decode(rest).ok()?;
    if data.len() < 12 {
        return None;
    }
    let k = keys()?;
    let open = |key: &[u8; 32]| ChaCha20Poly1305::new(Key::from_slice(key)).decrypt(Nonce::from_slice(&data[..12]), &data[12..]).ok();
    String::from_utf8(open(&k.main).or_else(|| open(k.old.as_ref()?))?).ok()
}

#[cfg(all(test, not(any(windows, target_os = "android"))))]
mod tests {
    use super::*;

    #[test]
    fn key_file_round_trip_and_legacy() {
        let dir = std::env::temp_dir().join(format!("nebula-secret-{}", std::process::id()));
        let path = dir.join("secret.key");
        let k = load_or_create(&path).unwrap();
        assert_eq!(load_or_create(&path), Some(k));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // Vacío o cortado: se aparta y se crea otra, no se guarda sin cifrar.
        for broken in [&b""[..], &b"corta"[..]] {
            std::fs::write(&path, broken).unwrap();
            let k2 = load_or_create(&path).unwrap();
            assert_ne!(k2, k);
            assert_eq!(std::fs::read(&path).unwrap(), k2);
            assert!(std::fs::read_dir(&dir).unwrap().flatten().any(|f| std::fs::read(f.path()).unwrap() == broken));
        }
        let _ = std::fs::remove_dir_all(&dir);
        // Si no se puede leer ni crear, no hay clave.
        std::fs::create_dir_all(&path).unwrap();
        assert_eq!(load_or_create(&path), None);
        let _ = std::fs::remove_dir_all(&dir);
        // Con llavero: el archivo pasa al llavero y se borra; después sale del llavero.
        struct Mem {
            key: std::sync::Mutex<Option<Vec<u8>>>,
            works: bool,
            locked: bool,
        }
        let mem = |works, locked| Mem { key: Default::default(), works, locked };
        impl KeyStore for Mem {
            fn get(&self) -> Result<Option<Vec<u8>>, String> {
                if self.locked {
                    return Err("bloqueado".into());
                }
                Ok(self.key.lock().unwrap().clone())
            }
            fn set(&self, key: &[u8]) -> bool {
                if self.works {
                    *self.key.lock().unwrap() = Some(key.to_vec());
                }
                self.works
            }
        }
        let only = |main| Some(Keys { main, old: None });
        // Desde otro programa se leen las que haya, sin crear nada.
        assert!(borrowed(None, &path).is_none() && borrowed(Some(&mem(true, true)), &path).is_none() && !dir.exists());
        let k = load_or_create(&path).unwrap();
        let mut app = mem(true, false);
        app.key = std::sync::Mutex::new(Some(vec![7; 32]));
        assert_eq!(borrowed(Some(&app), &path), Some(Keys { main: [7; 32], old: Some(k) }));
        assert_eq!(borrowed(None, &path).unwrap().main, k);
        let mut ok = mem(true, false);
        assert_eq!(with_store(&ok, &path), only(k));
        assert!(!path.exists());
        assert_eq!(with_store(&ok, &path), only(k));
        // El llavero está bloqueado: se usa un archivo, sin cambiar la clave que guarda el llavero…
        ok.locked = true;
        let k3 = with_store(&ok, &path).unwrap().main;
        assert!(path.exists() && k3 != k);
        assert_eq!(ok.key.lock().unwrap().as_deref(), Some(&k[..]));
        // …y al desbloquearlo manda la suya, pero la del archivo sigue sirviendo para leer.
        ok.locked = false;
        assert_eq!(with_store(&ok, &path), Some(Keys { main: k, old: Some(k3) }));
        let _ = std::fs::remove_file(&path);
        // Un llavero que no guarda: el archivo se queda.
        let broken = mem(false, false);
        let k2 = with_store(&broken, &path).unwrap().main;
        assert!(path.exists());
        assert_eq!(load_or_create(&path), Some(k2));
        let _ = std::fs::remove_dir_all(&dir);
        // Lo que se guardó en base64 antes de cifrar se sigue leyendo.
        assert_eq!(unprotect("c2VjcmV0").as_deref(), Some("secret"));
        assert_eq!(unprotect(&protect("pässwörd").unwrap()).as_deref(), Some("pässwörd"));
    }
}
