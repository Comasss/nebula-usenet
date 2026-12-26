// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Lo que se hace con una descarga al terminar de bajarla:
//! 1. Nombres reales con el PAR2, y verificar y reparar cada juego PAR2 que traiga.
//! 2. Extraer en una carpeta provisional, en el disco del destino.
//! 3. Comprobar que no queda nada dañado ni que no se quiera.
//! 4. Entregar: se junta todo en la provisional y pasa al destino de una vez. Desde aquí se puede
//!    seguir donde se quedó si Nebula se cierra o el disco se llena.
//!
//! Hasta el último paso no se toca el destino: Sonarr, Plex o el usuario no ven archivos a medias, y si
//! algo falla lo descargado sigue entero en la carpeta temporal.
use crate::engine::{Cancel, Engine, JobOptions, JobStatus};
use crate::par2::{self, SetId};
use crate::util::{self, Speedo};
use crate::{lerror, linfo, lwarn};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

/// Un archivo de la descarga con artículos que no han llegado, o que han llegado mal.
#[derive(Clone, Debug, PartialEq)]
pub struct Damage {
    pub name: String,
    pub bytes: u64,
    pub articles: u32,
}

/// La entrega al destino, ya empezada. Va con la cola y con el historial, para seguir desde aquí tras
/// un cierre o un fallo (el disco lleno, la red caída) sin descargar ni extraer otra vez.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Moving {
    /// Dónde queda todo.
    pub to: PathBuf,
    /// `to` es una carpeta nueva solo para esta descarga.
    pub own: bool,
    /// Lo que no se entrega de la carpeta temporal: comprimidos ya extraídos y archivos PAR2.
    pub discard: Vec<String>,
    pub warning: Option<String>,
}

/// Lo que ha quedado en el destino.
pub struct Delivered {
    pub dir: PathBuf,
    /// Lo que es solo de esta descarga: su carpeta o, si no tiene, su archivo principal. Es lo que se le
    /// dice a Sonarr y a Radarr, que después de importarlo lo borran.
    pub output: Option<PathBuf>,
    pub warning: Option<String>,
}

pub struct PpCtx {
    pub id: String,
    pub name: String,
    pub work_dir: PathBuf,
    /// Carpeta provisional (ver `staging_dir`).
    pub staging: PathBuf,
    pub dest_dir: PathBuf,
    pub password: Option<String>,
    pub options: JobOptions,
    pub pp_only: bool,
    /// Entregar lo que se pueda aunque algo no se extraiga: lo ha pedido el usuario con una descarga dañada.
    pub salvage: bool,
    pub damaged: Vec<Damage>,
    /// Archivos descargados que tienen que estar en la carpeta temporal.
    pub expected: Vec<String>,
    pub total: u64,
    /// Juegos PAR2 ya verificados o reparados en una pasada anterior.
    pub verified: Vec<SetId>,
    /// Juegos para los que se han bajado más bloques: se reparan sin verificar antes.
    pub repair_next: Vec<SetId>,
    pub moving: Option<Moving>,
    pub cancel: Arc<Cancel>,
    /// par2 y 7-Zip que se van a usar.
    pub par2: PathBuf,
    pub sevenzip: PathBuf,
    /// Desofuscar nombres.
    pub deobfuscate: bool,
    /// Contraseñas que se prueban después de la del trabajo.
    pub extra_passwords: Vec<String>,
    /// Extensiones no deseadas y qué hacer con ellas ("off", "warn", "skip", "fail").
    pub unwanted: Vec<String>,
    pub unwanted_action: String,
}

impl PpCtx {
    /// Contraseñas a probar, en orden: la del trabajo y luego las de reserva (sin repetir).
    fn passwords(&self) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for p in self.password.iter().chain(self.extra_passwords.iter()) {
            let p = p.trim();
            if !p.is_empty() && !v.iter().any(|x| x == p) {
                v.push(p.to_string());
            }
        }
        v
    }
}

/// Por qué ha fallado una descarga.
#[derive(Clone, Debug, Default)]
pub struct Failure {
    pub stage: &'static str,
    pub error: String,
    /// Se puede volver a intentar solo el post-procesado, sin descargar nada.
    pub retry_extract: bool,
    /// No cabía en el disco.
    pub full: bool,
    /// Lo descargado no sirve aunque conste como completo: al reintentar hay que bajarlo otra vez.
    pub bad_data: bool,
}

impl Failure {
    pub fn new(stage: &'static str, error: impl Into<String>) -> Self {
        Self { stage, error: error.into(), ..Default::default() }
    }
    fn retryable(self) -> Self {
        Self { retry_extract: true, ..self }
    }
    fn bad_data(self) -> Self {
        Self { bad_data: true, ..self }
    }
}

enum Flow {
    Done(Delivered),
    /// Hace falta bajar algo más.
    Redownload,
}

/// Dónde se prepara lo que se va a entregar: en el mismo disco que el destino, para que el último paso
/// sea cambiar un nombre. Se saca siempre de las mismas rutas, así se encuentra al volver a abrir Nebula.
pub fn staging_dir(dest_dir: &Path, work_dir: &Path) -> PathBuf {
    let mut name = work_dir.file_name().unwrap_or_default().to_os_string();
    name.push(".out");
    dest_dir.join(INCOMPLETE).join(name)
}

/// Subcarpeta del destino para lo que está a medias.
pub const INCOMPLETE: &str = "_incompleto";

/// Hace algo con el disco en otro hilo.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(f).await.ok()
}

pub async fn run(engine: Arc<Engine>, id: String) {
    let Ok(_permit) = engine.pp_sem.acquire().await else { return };
    let Some(ctx) = engine.pp_context(&id) else { return };
    if ctx.cancel.is() {
        return;
    }
    linfo!("{}", t!("log.pp.start", name = ctx.name));
    match pipeline(&engine, &ctx).await {
        Ok(Flow::Done(d)) => engine.finish_job(&id, d),
        Ok(Flow::Redownload) => engine.back_to_download(&id),
        Err(e) => {
            if !ctx.cancel.is() {
                // A mitad de la entrega, la provisional ya tiene cosas que no están en otro sitio.
                if !engine.is_moving(&id) {
                    wipe(&ctx.staging).await;
                }
                engine.fail_job(&id, e);
            }
        }
    }
}

async fn wipe(dir: &Path) {
    let dir = dir.to_path_buf();
    blocking(move || {
        util::remove_dir_retry(&dir);
        drop_incomplete(&dir);
    })
    .await;
}

/// Quita la carpeta «_incompleto» en la que estaba `dir`, si se ha quedado vacía.
pub fn drop_incomplete(dir: &Path) {
    if let Some(parent) = dir.parent().filter(|p| p.file_name().is_some_and(|n| n == INCOMPLETE)) {
        let _ = std::fs::remove_dir(parent);
    }
}

async fn pipeline(engine: &Arc<Engine>, c: &PpCtx) -> Result<Flow, Failure> {
    // Ya se estaba entregando: solo queda acabar.
    if let Some(m) = &c.moving {
        return deliver(engine, c, m.clone()).await.map(Flow::Done);
    }
    let mut damaged = c.damaged.clone();
    let mut warnings: Vec<String> = Vec::new();

    // Lo que consta como descargado tiene que seguir ahí. Si no está (se ha vaciado la carpeta, o lo ha
    // quitado un antivirus), se vuelve a bajar una vez; si desaparece otra vez, cuenta como dañado.
    if !c.pp_only {
        let (work, names) = (c.work_dir.clone(), c.expected.clone());
        let gone = blocking(move || names.into_iter().filter(|n| !util::exists(&crate::debrid_job::local_path(&work, n))).collect::<Vec<_>>()).await.unwrap_or_default();
        if !gone.is_empty() {
            lwarn!("{}", t!("log.pp.filesGone", name = c.name, n = gone.len(), file = gone[0]));
            match engine.redo_files(&c.id, &gone) {
                Some(lost) => damaged.extend(lost),
                None => return Ok(Flow::Redownload),
            }
        }
    }
    if !c.work_dir.exists() {
        return Err(Failure::new("download", if c.pp_only { t!("pp.workDirGone") } else { t!("pp.nothingDownloaded") }));
    }

    // 1) Nombres reales de los archivos ofuscados, y verificación y reparación PAR2.
    if c.deobfuscate && !c.pp_only {
        let dir = c.work_dir.clone();
        let renamed = blocking(move || crate::deobfuscate::rename_from_par2(&dir)).await.unwrap_or_default();
        rename_damage(&mut damaged, &renamed);
        engine.renamed(&c.id, renamed);
    }
    let mut repaired = false;
    if c.options.par2 && !c.pp_only {
        match check_par2(engine, c, &mut damaged, &mut warnings).await? {
            Checked::More => return Ok(Flow::Redownload),
            Checked::Done { repaired: r } => repaired = r,
        }
    }

    // 2) Extracción (después de la que pueda estar en marcha durante la descarga).
    while engine.is_unpacking(&c.id) && !c.cancel.is() {
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let mut unpacked = engine.unpacked(&c.id);
    // Lo extraído durante la descarga vale si sigue ahí y el PAR2 no ha tenido que reparar nada.
    if repaired || unpacked.is_empty() || !c.staging.is_dir() {
        unpacked.clear();
        wipe(&c.staging).await;
    }
    let mut extracted: HashSet<PathBuf> = HashSet::new();
    if c.options.extract {
        let dir = c.work_dir.clone();
        let mut sets = blocking(move || find_archives(&dir)).await.unwrap_or_default();
        sets.retain(|set| {
            let done = unpacked.contains(&util::file_name(&set.first));
            if done {
                extracted.extend(set.members.iter().cloned());
            }
            !done
        });
        let total: u64 = sets.iter().map(|s| s.size).sum::<u64>().max(1);
        let mut before = 0u64;
        for (i, set) in sets.iter().enumerate() {
            let detail = if sets.len() > 1 { format!("{} ({}/{})", set.label, i + 1, sets.len()) } else { set.label.clone() };
            engine.set_stage(&c.id, JobStatus::Extracting, "extracting", before as f64 / total as f64 * 100.0, 0, &detail);
            match extract_set(engine, c, set, &c.staging, Some((before, total, &detail))).await {
                Ok(()) => {
                    linfo!("{}", t!("log.pp.extracted", name = c.name, file = set.label));
                    extracted.extend(set.members.iter().cloned());
                }
                // Se entrega sin extraer.
                Err(e) if c.salvage && !c.cancel.is() && !e.full => warnings.push(e.error),
                Err(e) if damaged.is_empty() => return Err(e),
                Err(e) => return Err(Failure { error: format!("{} {}", lost_text(c, &damaged), e.error), ..e }),
            }
            before += set.size;
        }
        if !c.salvage {
            extract_nested(engine, c).await?;
        }
    }

    // 3) Lo que se va a entregar.
    // Un comprimido que se ha extraído bien no estaba dañado: 7-Zip comprueba su contenido.
    damaged.retain(|d| !extracted.contains(&c.work_dir.join(&d.name)));
    let (work, staging) = (c.work_dir.clone(), c.staging.clone());
    let (mut files, par2s) = blocking(move || {
        let mut files = util::tree_files(&work);
        files.extend(util::tree_files(&staging));
        (files, par2::files_in(&work))
    })
    .await
    .unwrap_or_default();
    let mut discard: HashSet<PathBuf> = HashSet::new();
    if c.options.delete_archives {
        discard.extend(extracted);
    }
    if c.options.delete_par2 {
        discard.extend(par2s);
    }
    if files.iter().all(|(p, _)| discard.contains(p)) {
        // Un NZB que solo trae PAR2: es lo que se ha pedido.
        discard.clear();
    }
    files.retain(|(p, _)| !discard.contains(p));

    let data: u64 = files.iter().map(|(_, s)| *s).sum();
    let sets = group_archives(files.clone());
    let stake = |d: &Damage| at_stake(&sets, &c.work_dir.join(&d.name), d.bytes);
    let (serious, minor): (Vec<Damage>, Vec<Damage>) = damaged.into_iter().partition(|d| !accessory(&d.name, stake(d), data, 100));
    if !serious.is_empty() && !c.pp_only {
        let names = serious.iter().take(3).map(|d| d.name.as_str()).collect::<Vec<_>>().join(", ");
        return Err(Failure::new("download", format!("{} ({})", lost_text(c, &serious), names)).retryable());
    }
    if !minor.is_empty() {
        warnings.push(lost_text(c, &minor));
    }

    if c.unwanted_action != "off" {
        let bad: Vec<PathBuf> = files.iter().map(|(p, _)| p.clone()).filter(|p| util::has_extension(&util::file_name(p), &c.unwanted)).collect();
        if !bad.is_empty() {
            let list = bad.iter().take(3).map(|p| util::file_name(p)).collect::<Vec<_>>().join(", ");
            lwarn!("{}", t!("log.unwanted", name = c.name, files = list));
            match c.unwanted_action.as_str() {
                "fail" => return Err(Failure::new("extract", t!("err.unwanted", files = list))),
                "skip" => {
                    blocking(move || bad.iter().for_each(|p| drop(std::fs::remove_file(p)))).await;
                    warnings.push(t!("warn.unwantedDeleted", files = list));
                }
                _ => warnings.push(t!("warn.unwanted", files = list)),
            }
        }
    }

    // 4) Entrega.
    let mut discard: Vec<String> = discard.iter().filter(|p| p.parent() == Some(&c.work_dir)).map(|p| util::file_name(p)).collect();
    discard.sort();
    let own = c.options.create_folder;
    let (dest, name) = (c.dest_dir.clone(), util::sanitize_filename(&c.name));
    let to = blocking(move || if own { own_dir(&dest, &name) } else { dest }).await.unwrap_or_else(|| c.dest_dir.clone());
    let moving = Moving { to, own, discard, warning: (!warnings.is_empty()).then(|| warnings.join(" ")) };
    deliver(engine, c, moving).await.map(Flow::Done)
}

/// La carpeta de la descarga: con su nombre, salvo que ya haya otra con cosas dentro.
fn own_dir(dest: &Path, name: &str) -> PathBuf {
    let dir = dest.join(name);
    let empty = std::fs::read_dir(&dir).is_ok_and(|mut rd| rd.next().is_none());
    if empty {
        dir
    } else {
        util::free_dir(&dir)
    }
}

fn lost_text(c: &PpCtx, damaged: &[Damage]) -> String {
    let n: u32 = damaged.iter().map(|d| d.articles).sum();
    if c.options.par2 {
        t!("pp.missingNoPar2", n = n)
    } else {
        t!("pp.missingPar2Off", n = n)
    }
}

/// ¿Es un archivo del que se puede prescindir (texto, carátula, muestra) o que pesa menos de la parte
/// `share` del total? Un `.nfo` dañado no estropea la película.
pub(crate) fn accessory(name: &str, bytes: u64, total: u64, share: u64) -> bool {
    const EXT: [&str; 20] = [
        "nfo", "sfv", "srr", "srs", "txt", "url", "jpg", "jpeg", "png", "gif", "nzb", "md5", "sha1", "diz", "htm", "html", "par2", "log", "m3u", "csv",
    ];
    static SAMPLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|[^a-z])(?:sample|proof)(?:[^a-z]|$)").unwrap());
    let lower = name.to_ascii_lowercase();
    lower.rsplit_once('.').is_some_and(|(_, e)| EXT.contains(&e)) || SAMPLE.is_match(&lower) || bytes.saturating_mul(share) < total
}

/// Lo que se pierde con un archivo dañado: si es un volumen de un comprimido, el comprimido entero.
pub(crate) fn at_stake(sets: &[ArchiveSet], file: &Path, bytes: u64) -> u64 {
    sets.iter().find(|s| s.members.iter().any(|m| m == file)).map_or(bytes, |s| s.size.max(bytes))
}

/// Los nombres de lo dañado, después de un cambio de nombres en la carpeta temporal.
fn rename_damage(damaged: &mut [Damage], renamed: &[(String, String)]) {
    for d in damaged {
        if let Some((_, to)) = renamed.iter().find(|(from, _)| *from == d.name) {
            d.name = to.clone();
        }
    }
}

// ---------------------------------------------------------------------------
// Entrega al destino
// ---------------------------------------------------------------------------

async fn deliver(engine: &Arc<Engine>, c: &PpCtx, m: Moving) -> Result<Delivered, Failure> {
    engine.set_stage(&c.id, JobStatus::Moving, "moving", 0.0, 0, "");
    // Primero se apunta y después se mueve: así se sabe seguir si se corta la luz en medio.
    let (e, id, moving) = (engine.clone(), c.id.clone(), m.clone());
    blocking(move || e.set_moving(&id, moving)).await;
    let (e, id, cancel) = (engine.clone(), c.id.clone(), c.cancel.clone());
    let (work, staging) = (c.work_dir.clone(), c.staging.clone());
    let rename = c.deobfuscate.then(|| c.name.clone());
    let moved = blocking(move || {
        let total = util::tree_files(&work).into_iter().filter(|(p, _)| !m.discard.contains(&util::file_name(p))).map(|(_, s)| s).sum::<u64>().max(1);
        let (mut done, mut shown) = (0u64, None::<Instant>);
        let mut speedo = Speedo::new(5000);
        let mut progress = |file: &Path, n: u64| {
            done += n;
            speedo.push(done);
            if shown.is_none_or(|t| t.elapsed() >= Duration::from_millis(250)) {
                shown = Some(Instant::now());
                e.set_stage(&id, JobStatus::Moving, "moving", done as f64 / total as f64 * 100.0, speedo.rate(), &util::file_name(file));
            }
            !cancel.is()
        };
        hand_over(&work, &staging, &m, rename.as_deref(), &mut progress).map(|output| (output, m))
    })
    .await
    .ok_or_else(|| Failure::new("move", t!("pp.moveInternal")).retryable())?;
    match moved {
        Ok((output, m)) => Ok(Delivered { dir: m.to, output, warning: m.warning }),
        Err((file, e)) => {
            let full = crate::disk::is_full(&e);
            let msg = if full { t!("pp.noSpace") } else { t!("pp.moveFailed", file = file, error = e) };
            Err(Failure { full, ..Failure::new("move", msg).retryable() })
        }
    }
}

/// Junta en la carpeta provisional lo que queda en la temporal y la pasa al destino. Cada paso se puede
/// repetir, así que tras un corte basta con volver a llamar.
fn hand_over(work: &Path, staging: &Path, m: &Moving, rename: Option<&str>, progress: util::Progress) -> Result<Option<PathBuf>, (String, std::io::Error)> {
    let at = |p: &Path| {
        let name = util::file_name(p);
        move |e: std::io::Error| (name, e)
    };
    if util::exists(work) {
        // Copias que se quedaron a medias: el original sigue en la temporal.
        for (p, _) in util::tree_files(staging).iter().filter(|(p, _)| util::file_name(p).ends_with(util::COPYING)) {
            let _ = std::fs::remove_file(p);
        }
        let discard: HashSet<&str> = m.discard.iter().map(|s| s.as_str()).collect();
        util::move_tree_except(work, staging, &discard, progress).map_err(at(work))?;
        // Solo queda lo que no se entrega. Si hubiera algo más, no se borra.
        for n in &m.discard {
            let _ = std::fs::remove_file(work.join(n));
        }
        if util::tree_files(work).iter().all(|(p, _)| discard.contains(util::file_name(p).as_str())) {
            util::remove_dir_retry(work);
        }
        drop_incomplete(work);
    } else if !util::exists(staging) {
        // Ya estaba todo entregado, o han borrado las dos carpetas.
        let there = if m.own { util::exists(&m.to) } else { true };
        return if there { Ok(m.own.then(|| m.to.clone())) } else { Err((util::file_name(work), std::io::ErrorKind::NotFound.into())) };
    }
    if let Some(name) = rename {
        if let Some(n) = crate::deobfuscate::rename_main(&util::tree_files(staging), name) {
            linfo!("{}", t!("log.pp.renamedMain", name = name, file = n));
        }
    }
    std::fs::create_dir_all(staging).map_err(at(staging))?;
    let output = if m.own {
        // Una carpeta vacía con ese nombre no estorba; en Windows hay que quitarla antes.
        let _ = std::fs::remove_dir(&m.to);
        if util::exists(&m.to) || !renamed(staging, &m.to) {
            util::move_tree_except(staging, &m.to, &HashSet::new(), progress).map_err(at(&m.to))?;
        }
        Some(m.to.clone())
    } else {
        publish(staging, &m.to, progress).map_err(at(&m.to))?
    };
    util::remove_empty(staging);
    drop_incomplete(staging);
    Ok(output)
}

/// Cambia de nombre una carpeta. En Windows, un antivirus que esté mirando lo recién extraído lo impide
/// un momento: se insiste un poco antes de mover los archivos uno a uno.
fn renamed(from: &Path, to: &Path) -> bool {
    let tries = if cfg!(windows) { 10 } else { 1 };
    (0..tries).any(|i| {
        if i > 0 {
            std::thread::sleep(Duration::from_millis(200));
        }
        std::fs::rename(from, to).is_ok()
    })
}

/// Pasa el contenido de la provisional a una carpeta que también tiene otras cosas, sin sustituir
/// ninguna. Si algún nombre está cogido, se numeran todos: el subtítulo se sigue llamando como su vídeo.
fn publish(staging: &Path, to: &Path, progress: util::Progress) -> std::io::Result<Option<PathBuf>> {
    std::fs::create_dir_all(to)?;
    let mut entries: Vec<(String, bool)> =
        std::fs::read_dir(staging)?.flatten().map(|e| (e.file_name().to_string_lossy().to_string(), e.file_type().is_ok_and(|t| t.is_dir()))).collect();
    entries.sort();
    let named = |(name, dir): &(String, bool), n: u32| match (n, dir) {
        (1, _) => name.clone(),
        (_, true) => format!("{} ({})", name, n),
        (_, false) => util::numbered(name, n),
    };
    let n = (1..).find(|&n| entries.iter().all(|e| !util::exists(&to.join(named(e, n))))).unwrap_or(1);
    let mut main: Option<(u64, PathBuf)> = None;
    for e in &entries {
        let (from, target) = (staging.join(&e.0), to.join(named(e, n)));
        let size = if e.1 { util::tree_files(&from).iter().map(|(_, s)| s).sum() } else { from.metadata().map_or(0, |m| m.len()) };
        if e.1 && std::fs::rename(&from, &target).is_err() {
            util::move_tree_except(&from, &target, &HashSet::new(), progress)?;
        } else if !e.1 {
            util::move_file(&from, &target, progress)?;
        }
        if main.as_ref().is_none_or(|(s, _)| size > *s) {
            main = Some((size, target));
        }
    }
    Ok(main.map(|(_, p)| p))
}

// ---------------------------------------------------------------------------
// Extracción durante la descarga (direct unpack)
// ---------------------------------------------------------------------------

/// Extrae, uno tras otro, los archivos comprimidos del trabajo que ya están completos y sin
/// errores mientras se descarga el resto. Lo que falle se vuelve a intentar al final, en el
/// post-procesado normal.
pub async fn direct_unpack(engine: Arc<Engine>, id: String) {
    let Ok(_permit) = engine.unpack_sem.acquire().await else { return };
    while let Some((set, ctx)) = engine.next_unpack(&id) {
        linfo!("{}", t!("log.pp.directStart", name = ctx.name, file = set.label));
        match extract_set(&engine, &ctx, &set, &ctx.staging, None).await {
            Ok(()) => {
                linfo!("{}", t!("log.pp.directDone", file = set.label));
                engine.unpack_done(&id, util::file_name(&set.first));
            }
            Err(e) => {
                if ctx.cancel.is() {
                    break;
                }
                lwarn!("{}", t!("log.pp.directFailed", file = set.label, error = e.error));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Procesos externos
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn job_object() -> Option<usize> {
    static JOB: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let h = *JOB.get_or_init(|| unsafe {
        use windows_sys::Win32::System::JobObjects::*;
        let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if h.is_null() {
            return 0;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            h,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const _,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        h as usize
    });
    if h == 0 {
        None
    } else {
        Some(h)
    }
}

/// Asocia el proceso hijo a un Job Object para que muera si Nebula se cierra.
#[cfg(windows)]
fn attach_child(child: &tokio::process::Child) {
    if let (Some(job), Some(handle)) = (job_object(), child.raw_handle()) {
        unsafe {
            windows_sys::Win32::System::JobObjects::AssignProcessToJobObject(job as _, handle as _);
        }
    }
}

/// En Android y Linux el hijo muere con Nebula porque comparte su proceso (kill_on_drop) y
/// la app entera se cierra de golpe; no hace falta un Job Object.
#[cfg(not(windows))]
fn attach_child(_child: &tokio::process::Child) {}

fn command(exe: &Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(exe);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    #[cfg(unix)]
    unsafe {
        // Prioridad baja, como BELOW_NORMAL en Windows, para no entorpecer al resto del sistema.
        cmd.pre_exec(|| {
            libc::setpriority(libc::PRIO_PROCESS, 0, 10);
            Ok(())
        });
    }
    cmd
}

/// Lee stdout troceando por \r, \n y \x08; llama a `on_piece` con cada fragmento.
async fn pump<F: FnMut(&str)>(
    child: &mut tokio::process::Child,
    cancel: &Cancel,
    mut on_piece: F,
) -> Result<(i32, String), String> {
    let mut stdout = child.stdout.take().ok_or_else(|| t!("pp.noStdout"))?;
    let mut stderr = child.stderr.take().ok_or_else(|| t!("pp.noStderr"))?;
    let err_task = tokio::spawn(async move {
        let mut s = Vec::new();
        let _ = stderr.read_to_end(&mut s).await;
        String::from_utf8_lossy(&s).to_string()
    });
    let mut buf = vec![0u8; 16 * 1024];
    let mut acc: Vec<u8> = Vec::new();
    loop {
        let n = tokio::select! {
            r = stdout.read(&mut buf) => r.unwrap_or(0),
            _ = cancel.wait() => {
                let _ = child.kill().await;
                return Err(t!("pp.cancelled"));
            }
        };
        if n == 0 {
            break;
        }
        for &b in &buf[..n] {
            if b == b'\r' || b == b'\n' || b == 0x08 {
                if !acc.is_empty() {
                    let s = String::from_utf8_lossy(&acc).to_string();
                    acc.clear();
                    let t = s.trim();
                    if !t.is_empty() {
                        on_piece(t);
                    }
                }
            } else {
                acc.push(b);
            }
        }
    }
    if !acc.is_empty() {
        let s = String::from_utf8_lossy(&acc).to_string();
        if !s.trim().is_empty() {
            on_piece(s.trim());
        }
    }
    let status = child.wait().await.map_err(|_| t!("pp.waitFailed"))?;
    let err = err_task.await.unwrap_or_default();
    Ok((status.code().unwrap_or(-1), err))
}

// ---------------------------------------------------------------------------
// PAR2
// ---------------------------------------------------------------------------

enum Par2Result {
    AllCorrect,
    RepairPossible,
    /// Bloques que faltan y tamaño de bloque del juego PAR2, si par2 lo indicó.
    NeedBlocks(u32, Option<u64>),
    /// Reparado; con los archivos de los que ha sacado los datos (nombre y bloques) y el tamaño de bloque.
    Repaired(Vec<(String, u64)>, u64),
    /// No ha podido. Si es porque lo reparado no cabe en el disco, con el espacio que hace falta.
    Failed(String, Option<u64>),
}

enum Checked {
    /// Hay que bajar más archivos PAR2 y volver.
    More,
    Done { repaired: bool },
}

static RE_NEED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"You need (\d+) more recovery blocks").unwrap());
static RE_BLOCK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"block size used was (\d+) bytes").unwrap());
static RE_TOTAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"total size of the data files is (\d+) bytes").unwrap());
static RE_PROGRESS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([A-Za-z ]+):\s*([\d.]+)%").unwrap());
static RE_SOURCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"^File: "(.+)" - found (\d+) of \d+ data blocks from ""#).unwrap());
static RE_TARGET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"^Target: "(.+)" - (?:damaged|missing)"#).unwrap());

/// Verifica todos los juegos PAR2 de la descarga y repara los que lo necesiten. Quita de `damaged` lo
/// que queda comprobado.
async fn check_par2(engine: &Arc<Engine>, c: &PpCtx, damaged: &mut Vec<Damage>, warnings: &mut Vec<String>) -> Result<Checked, Failure> {
    let dir = c.work_dir.clone();
    let (renamed, sets) = blocking(move || {
        let renamed = give_par2_extension(&dir);
        (renamed, par2::sets_in(&dir))
    })
    .await
    .unwrap_or_default();
    engine.renamed(&c.id, renamed);
    let sets: Vec<par2::Set> = sets.into_iter().filter(|s| s.usable()).collect();
    let names = |s: &par2::Set| s.par2.iter().map(|p| util::file_name(p)).collect::<Vec<_>>();
    // De los juegos cuyo índice no ha llegado se baja un volumen, que también lo trae.
    let mut more = engine.release_index(&c.id, &sets.iter().flat_map(names).collect::<Vec<_>>());
    let mut repaired = false;
    let mut verified: HashSet<SetId> = c.verified.iter().copied().collect();
    for (i, set) in sets.iter().enumerate() {
        if verified.contains(&set.id) || c.cancel.is() {
            continue;
        }
        let label = if sets.len() > 1 { format!("{} ({}/{})", set.label(), i + 1, sets.len()) } else { String::new() };
        let mut result = if c.repair_next.contains(&set.id) {
            Par2Result::RepairPossible
        } else {
            engine.set_stage(&c.id, JobStatus::Verifying, "verifying", 0.0, 0, &label);
            run_par2(engine, c, "v", set, &sets, &label).await?
        };
        let repairing = matches!(result, Par2Result::RepairPossible);
        if repairing {
            engine.set_stage(&c.id, JobStatus::Repairing, "repairing", 0.0, 0, &label);
            // Desde aquí par2 puede cambiar nombres: ya no se compara la carpeta con lo descargado.
            let (e, id) = (engine.clone(), c.id.clone());
            blocking(move || e.mark_touched(&id)).await;
            let before: HashSet<PathBuf> = util::list_files(&c.work_dir).into_iter().map(|(p, _)| p).collect();
            result = run_par2(engine, c, "r", set, &sets, &label).await?;
            let good = matches!(result, Par2Result::Repaired(..) | Par2Result::AllCorrect);
            settle_backups(&c.work_dir, &before, good);
        }
        match result {
            Par2Result::AllCorrect => {
                linfo!("{}", t!("log.pp.verified", name = c.name));
                verified.insert(set.id);
            }
            Par2Result::Repaired(sources, block) => {
                linfo!("{}", t!("log.pp.repaired", name = c.name));
                repaired = true;
                verified.insert(set.id);
                // Un archivo dañado con otro nombre: su contenido ya está en el reparado.
                for name in spent_sources(&c.work_dir, &sources, block, &sets) {
                    if std::fs::remove_file(c.work_dir.join(&name)).is_ok() {
                        damaged.retain(|d| d.name != name);
                    }
                }
            }
            Par2Result::NeedBlocks(n, block) => {
                if !engine.unhold_vols(&c.id, set.id, &names(set), n, block) {
                    let (stage, msg) = if c.repair_next.contains(&set.id) { ("repair", t!("pp.needBlocks", n = n)) } else { ("verify", t!("pp.needBlocksNoMore", n = n)) };
                    let msg = if label.is_empty() { msg } else { format!("{}: {}", set.label(), msg) };
                    return Err(Failure::new(stage, msg).retryable());
                }
                more = true;
            }
            Par2Result::Failed(_, Some(need)) => {
                return Err(Failure { full: true, ..Failure::new("repair", t!("pp.repairNoSpace", size = util::fmt_bytes(need))).retryable() });
            }
            // `par2 v` no ha podido con este juego. Si ha llegado todo, no es para tirar la descarga.
            Par2Result::Failed(msg, None) if damaged.is_empty() && !repairing => {
                lwarn!("{}", t!("log.pp.verifyFailedContinue", name = c.name, error = msg));
                warnings.push(t!("pp.verifyFailed", error = msg));
            }
            Par2Result::Failed(msg, None) => return Err(Failure::new("repair", t!("pp.repairFailed", error = msg)).retryable()),
            Par2Result::RepairPossible => {}
        }
    }
    engine.set_verified(&c.id, verified.iter().copied().collect());
    if more {
        return Ok(Checked::More);
    }
    for set in sets.iter().filter(|s| verified.contains(&s.id)) {
        damaged.retain(|d| !set.files.iter().any(|f| f.raw == d.name || f.name == d.name));
    }
    Ok(Checked::Done { repaired })
}

/// par2 rechaza un índice sin extensión `.par2`, y no mira dentro de los demás si no la llevan. Es lo que
/// queda cuando yEnc los llama por un hash.
fn give_par2_extension(dir: &Path) -> Vec<(String, String)> {
    let mut renamed = Vec::new();
    for p in par2::files_in(dir) {
        let name = util::file_name(&p);
        if name.contains(".par2") || name.contains(".PAR2") {
            continue;
        }
        let to = util::free_name(&dir.join(format!("{}.par2", name)));
        if std::fs::rename(&p, &to).is_ok() {
            renamed.push((name, util::file_name(&to)));
        }
    }
    renamed
}

/// Al reparar, par2 deja lo dañado como `nombre.1`. Si ha ido bien, sobra; si no, vuelve a su sitio
/// para que un segundo intento parta de lo descargado.
fn settle_backups(dir: &Path, before: &HashSet<PathBuf>, good: bool) {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(.+)\.\d+$").unwrap());
    for (p, _) in util::list_files(dir) {
        if before.contains(&p) {
            continue;
        }
        let name = util::file_name(&p);
        let Some(original) = RE.captures(&name).map(|c| dir.join(&c[1])) else { continue };
        if !before.contains(&original) {
            continue;
        }
        if good && original.exists() {
            let _ = std::fs::remove_file(&p);
        } else if !good {
            let _ = std::fs::remove_file(&original);
            let _ = std::fs::rename(&p, &original);
        }
    }
}

/// Archivos de los que par2 ha sacado casi todo lo que tenían para rehacer otro.
fn spent_sources(dir: &Path, sources: &[(String, u64)], block: u64, sets: &[par2::Set]) -> Vec<String> {
    sources
        .iter()
        .filter(|(name, _)| !sets.iter().any(|s| s.files.iter().any(|f| f.raw == *name || f.name == *name)))
        .filter(|(name, blocks)| dir.join(name).metadata().is_ok_and(|m| blocks.saturating_mul(block).saturating_mul(2) >= m.len()))
        .map(|(name, _)| name.clone())
        .collect()
}

/// Lo que cabe en la orden de un proceso. Windows admite 32.767 caracteres; Linux y macOS, un mega o más.
const MAX_ARGS: usize = if cfg!(windows) { 30_000 } else { 900_000 };

async fn run_par2(engine: &Arc<Engine>, c: &PpCtx, mode: &str, set: &par2::Set, all: &[par2::Set], label: &str) -> Result<Par2Result, Failure> {
    // Con `./` delante, un nombre que empiece por `-` o por `@` no se toma por una opción.
    let here = |name: &str| format!(".{}{}", std::path::MAIN_SEPARATOR, name);
    let mut cmd = command(&c.par2);
    cmd.current_dir(&c.work_dir).arg(mode);
    let mut args: Vec<String> = set.par2.iter().map(|p| here(&util::file_name(p))).collect();
    // Los archivos que no están en ninguna lista pueden ser de este juego con otro nombre. Con varios
    // juegos se miran solo si al juego le falta alguno: si no, cada par2 se los leería todos.
    let incomplete = set.files.iter().any(|f| !c.work_dir.join(&f.raw).exists());
    if all.len() == 1 || incomplete {
        let listed: HashSet<&str> = all.iter().flat_map(|s| s.files.iter().map(|f| f.raw.as_str())).collect();
        let par2s: HashSet<PathBuf> = par2::files_in(&c.work_dir).into_iter().collect();
        args.extend(
            util::list_files(&c.work_dir).into_iter().filter(|(p, _)| !par2s.contains(p)).map(|(p, _)| util::file_name(&p)).filter(|n| !listed.contains(n.as_str())).map(|n| here(&n)),
        );
    }
    if args.iter().map(|a| a.len() + 3).sum::<usize>() > MAX_ARGS {
        args.truncate(1);
        // En Windows par2 entiende los comodines; en los demás los resuelve la consola, que aquí no hay.
        if cfg!(windows) {
            args.push(here("*"));
        }
    }
    cmd.args(&args);
    let stage_err: &'static str = if mode == "r" { "repair" } else { "verify" };
    // Sin par2 lo descargado sigue ahí: al instalarlo basta con reintentar.
    let mut child = cmd.spawn().map_err(|e| Failure::new(stage_err, t!("pp.par2Spawn", error = e)).retryable())?;
    attach_child(&child);

    let mut total_data = c.total.max(1);
    let mut text = String::new();
    let mut sources: Vec<(String, u64)> = Vec::new();
    // Archivos que tiene que rehacer enteros.
    let mut targets: HashSet<String> = HashSet::new();
    let mut speedo = Speedo::new(2500);
    let mut last_stage = String::new();
    let mut last_emit: Option<Instant> = None;
    let mut verifying_repair = false;
    let status = if mode == "r" { JobStatus::Repairing } else { JobStatus::Verifying };

    let res = pump(&mut child, &c.cancel, |piece| {
        if let Some(cap) = RE_PROGRESS.captures(piece) {
            let key = cap[1].trim().to_string();
            let pct: f64 = cap[2].parse().unwrap_or(0.0);
            let stage = match key.as_str() {
                "Loading" => "loadingPar2",
                "Scanning" if verifying_repair => "checkingRepair",
                "Scanning" => "verifying",
                "Repairing" => "repairing",
                "Constructing" | "Solving" => "computingRepair",
                _ => "verifying",
            };
            if stage != last_stage {
                last_stage = stage.to_string();
                speedo.reset();
            }
            let bytes = (pct / 100.0 * total_data as f64) as u64;
            speedo.push(bytes);
            if last_emit.is_none_or(|t| t.elapsed() >= Duration::from_millis(250)) {
                last_emit = Some(Instant::now());
                let speed = if matches!(stage, "verifying" | "repairing" | "checkingRepair") { speedo.rate() } else { 0 };
                engine.set_stage(&c.id, status, stage, pct, speed, label);
            }
            return;
        }
        if let Some(cap) = RE_TOTAL.captures(piece) {
            total_data = cap[1].parse().unwrap_or(total_data).max(1);
        }
        if let Some(cap) = RE_SOURCE.captures(piece) {
            sources.push((cap[1].to_string(), cap[2].parse().unwrap_or(0)));
        }
        if let Some(cap) = RE_TARGET.captures(piece) {
            targets.insert(cap[1].to_string());
        }
        if piece.starts_with("Verifying repaired files") {
            verifying_repair = true;
        }
        text.push_str(piece);
        text.push('\n');
    })
    .await;

    let (code, stderr) = match res {
        Ok(r) => r,
        Err(e) => return Err(Failure::new(stage_err, t!("pp.par2Interrupted", error = e)).retryable()),
    };
    let all = format!("{}\n{}", text, stderr);
    let need = RE_NEED.captures(&all).and_then(|c| c[1].parse::<u32>().ok());
    let block = RE_BLOCK.captures(&all).and_then(|c| c[1].parse::<u64>().ok());
    let result = match (mode, code) {
        ("v", 0) => Par2Result::AllCorrect,
        ("v", 1) => Par2Result::RepairPossible,
        (_, 2) if need.is_some() => Par2Result::NeedBlocks(need.unwrap_or(0), block),
        ("r", 0) => {
            if all.contains("All files are correct") {
                Par2Result::AllCorrect
            } else {
                Par2Result::Repaired(sources, block.unwrap_or(0))
            }
        }
        (_, code) => {
            let reason = match code {
                2 => t!("par2.code2"),
                3 => t!("par2.code3"),
                4 => t!("par2.code4"),
                5 => t!("par2.code5"),
                6 => t!("par2.code6"),
                7 => t!("par2.code7"),
                8 => t!("par2.code8"),
                _ => t!("par2.unknown"),
            };
            let last = all.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").chars().take(160).collect::<String>();
            lerror!("{}", t!("log.pp.par2Error", mode = mode, code = code, detail = last));
            // Al fallar borra lo que llevaba hecho, así que el sitio que queda es el que tenía. Se mira porque el
            // aviso del sistema sale en su idioma.
            let need: u64 = set.files.iter().filter(|f| targets.contains(&f.raw)).map(|f| f.size).sum();
            let full = mode == "r" && code == 6 && (says_full(&all) || room(&c.work_dir).await.is_some_and(|free| free < need));
            Par2Result::Failed(t!("par2.withCode", reason = reason, code = code), full.then_some(need))
        }
    };
    Ok(result)
}

// ---------------------------------------------------------------------------
// Extracción (7-Zip)
// ---------------------------------------------------------------------------

pub struct ArchiveSet {
    pub first: PathBuf,
    pub members: Vec<PathBuf>,
    pub size: u64,
    pub label: String,
    /// Falta algún volumen de en medio. 7-Zip no siempre lo dice: un archivo partido en `.001`, `.002`…
    /// lo da por bueno con lo que haya hasta el hueco.
    pub gap: bool,
}

static RE_PART: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(.*)\.part(\d+)\.rar$").unwrap());
static RE_RAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(.*)\.rar$").unwrap());
static RE_ZOLD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(.*)\.z(\d{2})$").unwrap());
static RE_ROLD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(.*)\.([r-y])(\d{2})$").unwrap());
static RE_7ZSPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(.*)\.7z\.(\d{3})$").unwrap());
static RE_7Z: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(.*)\.7z$").unwrap());
static RE_ZIP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(.*)\.zip$").unwrap());
static RE_SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(.*)\.(\d{3})$").unwrap());

pub fn find_archives(dir: &Path) -> Vec<ArchiveSet> {
    group_archives(util::list_files(dir))
}

/// Agrupa archivos (ruta, tamaño) en conjuntos de volúmenes con su primer volumen.
pub fn group_archives(files: Vec<(PathBuf, u64)>) -> Vec<ArchiveSet> {
    struct Acc {
        first: Option<(u32, PathBuf)>,
        members: Vec<PathBuf>,
        numbers: Vec<u32>,
        size: u64,
        label: String,
    }
    let mut sets: HashMap<(PathBuf, u8, String), Acc> = HashMap::new();
    // `number`: su lugar en el conjunto; `first`: por él se empieza a extraer.
    let mut add = |kind: u8, base: &str, path: &PathBuf, size: u64, number: u32, first: bool, label: String| {
        let dir = path.parent().unwrap_or(Path::new("")).to_path_buf();
        let acc = sets.entry((dir, kind, base.to_ascii_lowercase())).or_insert(Acc { first: None, members: Vec::new(), numbers: Vec::new(), size: 0, label });
        acc.members.push(path.clone());
        acc.numbers.push(number);
        acc.size += size;
        if first && acc.first.as_ref().is_none_or(|(n, _)| number < *n) {
            acc.first = Some((number, path.clone()));
        }
    };
    for (p, size) in files {
        let name = util::file_name(&p);
        if par2::has_extension(&name) {
            continue;
        }
        let num = |s: &str| s.parse::<u32>().unwrap_or(9999);
        if let Some(c) = RE_PART.captures(&name) {
            add(0, &c[1], &p, size, num(&c[2]), true, format!("{}.rar", &c[1]));
        } else if let Some(c) = RE_RAR.captures(&name) {
            add(1, &c[1], &p, size, 0, true, name.clone());
        } else if let Some(c) = RE_ZOLD.captures(&name) {
            add(3, &c[1], &p, size, num(&c[2]), false, format!("{}.zip", &c[1]));
        } else if let Some(c) = RE_ROLD.captures(&name) {
            // .r00 … .r99, .s00 …
            let letter = c[2].to_ascii_lowercase().bytes().next().unwrap_or(b'r') - b'r';
            add(1, &c[1], &p, size, letter as u32 * 100 + num(&c[3]) + 1, false, format!("{}.rar", &c[1]));
        } else if let Some(c) = RE_7ZSPLIT.captures(&name) {
            add(2, &c[1], &p, size, num(&c[2]), num(&c[2]) == 1, format!("{}.7z", &c[1]));
        } else if let Some(c) = RE_7Z.captures(&name) {
            add(5, &c[1], &p, size, 0, true, name.clone());
        } else if let Some(c) = RE_ZIP.captures(&name) {
            // El .zip de un juego .z01, .z02… es el último volumen y no lleva número.
            add(3, &c[1], &p, size, 0, true, name.clone());
        } else if let Some(c) = RE_SPLIT.captures(&name) {
            add(4, &c[1], &p, size, num(&c[2]), num(&c[2]) == 1, c[1].to_string());
        }
    }
    let mut out: Vec<ArchiveSet> = sets
        .into_values()
        .filter_map(|mut a| {
            let (_, first) = a.first?;
            a.numbers.sort_unstable();
            a.numbers.dedup();
            let gap = a.numbers.windows(2).any(|w| w[1] - w[0] > 1);
            Some(ArchiveSet { first, members: a.members, size: a.size, label: a.label, gap })
        })
        .collect();
    out.sort_by(|a, b| a.first.cmp(&b.first));
    out
}

static RE_PCT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d{1,3})%").unwrap());

/// Extrae en `to` un archivo con la contraseña del trabajo (o sin ninguna) y, si 7-Zip dice que no es
/// la buena, con las de reserva una tras otra. Cada intento va a una carpeta aparte y solo pasa a `to`
/// lo que ha salido bien. `progress`: (bytes extraídos antes, total, detalle) para mostrar el avance; sin
/// él (extracción durante la descarga) no se toca el estado del trabajo.
pub(crate) async fn extract_set(engine: &Arc<Engine>, c: &PpCtx, set: &ArchiveSet, to: &Path, progress: Option<(u64, u64, &str)>) -> Result<(), Failure> {
    if set.gap {
        return Err(Failure::new("extract", t!("pp.missingVolumes", file = set.label)).retryable().bad_data());
    }
    let first = c.password.clone().filter(|p| !p.trim().is_empty());
    let mut tries: Vec<Option<String>> = vec![first.clone()];
    tries.extend(c.passwords().into_iter().filter(|p| Some(p) != first.as_ref()).map(Some));
    let tmp = c.staging.join(format!(".{}", &util::new_id()[..8]));
    let mut last = None;
    for (i, pw) in tries.iter().enumerate() {
        let done = extract_once(engine, c, set, &tmp, pw.as_deref(), progress).await;
        let (from, to) = (tmp.clone(), to.to_path_buf());
        let good = done.is_ok();
        let merged = blocking(move || {
            let r = if good { util::move_tree(&from, &to, &mut |_, _| true) } else { Ok(()) };
            util::remove_dir_retry(&from);
            r
        })
        .await;
        match done {
            Ok(()) => {
                if let Some(Err(e)) = merged {
                    return Err(Failure::new("extract", t!("pp.moveFailed", file = set.label, error = e)).retryable());
                }
                if i > 0 {
                    linfo!("{}", t!("log.pp.passwordFound", file = set.label));
                }
                return Ok(());
            }
            Err((e, wrong_pw)) => {
                if !wrong_pw || c.cancel.is() {
                    return Err(e);
                }
                last = Some(e);
            }
        }
    }
    Err(last.unwrap_or_else(|| Failure::new("extract", t!("pp.wrongPassword")).retryable()))
}

/// Un comprimido que solo traía otros comprimidos (un ZIP con los RAR dentro): se siguen extrayendo
/// hasta que sale lo que contienen. Si junto a ellos hay algo más no se tocan, que pueden ser parte de un
/// programa o de un juego.
async fn extract_nested(engine: &Arc<Engine>, c: &PpCtx) -> Result<(), Failure> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for _ in 0..4 {
        let dir = c.staging.clone();
        let files = blocking(move || util::tree_files(&dir)).await.unwrap_or_default();
        let sets = group_archives(files.clone());
        let members: HashSet<&PathBuf> = sets.iter().flat_map(|s| s.members.iter()).collect();
        let packed: u64 = sets.iter().map(|s| s.size).sum();
        if files.iter().any(|(p, size)| !members.contains(p) && !accessory(&util::file_name(p), *size, packed, 20)) {
            return Ok(());
        }
        let sets: Vec<ArchiveSet> = sets.into_iter().filter(|s| seen.insert(s.first.clone())).collect();
        if sets.is_empty() {
            return Ok(());
        }
        let total = packed.max(1);
        let mut before = 0;
        for set in sets {
            engine.set_stage(&c.id, JobStatus::Extracting, "extracting", before as f64 / total as f64 * 100.0, 0, &set.label);
            let to = set.first.parent().unwrap_or(&c.staging).to_path_buf();
            extract_set(engine, c, &set, &to, Some((before, total, &set.label))).await?;
            linfo!("{}", t!("log.pp.extracted", name = c.name, file = set.label));
            before += set.size;
            if c.options.delete_archives {
                blocking(move || set.members.iter().for_each(|p| drop(std::fs::remove_file(p)))).await;
            }
        }
    }
    Ok(())
}

async fn extract_once(engine: &Arc<Engine>, c: &PpCtx, set: &ArchiveSet, to: &Path, pw: Option<&str>, progress: Option<(u64, u64, &str)>) -> Result<(), (Failure, bool)> {
    let out = to.to_path_buf();
    if let Some(Err(e)) = blocking(move || std::fs::create_dir_all(&out)).await {
        let full = crate::disk::is_full(&e);
        return Err((Failure { full, ..Failure::new("extract", t!("pp.createDest", error = e)).retryable() }, false));
    }
    let pw = pw.unwrap_or(NO_PASSWORD);
    let mut cmd = command(&c.sevenzip);
    cmd.current_dir(&c.work_dir)
        .arg("x")
        .arg("-y")
        .arg("-aoa")
        .arg("-bsp1")
        .arg("-bso1")
        .arg("-bse2")
        .arg("-sccUTF-8")
        .arg(format!("-p{}", pw))
        .arg(format!("-o{}", to.display()))
        .arg(&set.first);
    let mut child = cmd.spawn().map_err(|e| (Failure::new("extract", t!("pp.7zSpawn", error = e)).retryable(), false))?;
    attach_child(&child);

    let mut speedo = Speedo::new(2500);
    let mut last_emit: Option<Instant> = None;
    let mut text = String::new();
    let res = pump(&mut child, &c.cancel, |piece| {
        if let Some(cap) = RE_PCT.captures(piece) {
            let Some((before, total, detail)) = progress else { return };
            let pct: f64 = cap[1].parse().unwrap_or(0.0);
            let done = before + (pct / 100.0 * set.size as f64) as u64;
            speedo.push(done);
            if last_emit.is_none_or(|t| t.elapsed() >= Duration::from_millis(250)) {
                last_emit = Some(Instant::now());
                engine.set_stage(&c.id, JobStatus::Extracting, "extracting", done as f64 / total as f64 * 100.0, speedo.rate(), detail);
            }
        } else {
            text.push_str(piece);
            text.push('\n');
        }
    })
    .await;
    let (code, stderr) = match res {
        Ok(r) => r,
        Err(e) => return Err((Failure::new("extract", t!("pp.7zInterrupted", error = e)).retryable(), false)),
    };
    if code == 0 {
        return Ok(());
    }
    let all = format!("{}\n{}", text, stderr);
    if code == 1 {
        lwarn!("{}", t!("log.pp.7zWarnings", file = set.label, detail = stderr.trim()));
        return Ok(());
    }
    lerror!("7-Zip ({}): {}", set.label, all.trim().lines().rev().take(4).collect::<Vec<_>>().join(" | "));
    let fail = |msg: String| Failure::new("extract", msg).retryable();
    let mut kind = sevenzip_error(&all);
    // El aviso de disco lleno es del sistema, en su idioma. Lo que se estaba escribiendo sigue ahí.
    if kind == SevenZip::Other && room(to).await.is_some_and(|free| free < 64 * 1024 * 1024) {
        kind = SevenZip::Full;
    }
    Err(match kind {
        SevenZip::Password if pw == NO_PASSWORD => (fail(t!("pp.passwordNeeded")), true),
        SevenZip::Password => (fail(t!("pp.wrongPassword")), true),
        SevenZip::Full => (Failure { full: true, ..fail(t!("pp.noSpace")) }, false),
        SevenZip::Volumes => (fail(t!("pp.missingVolumes", file = set.label)).bad_data(), false),
        SevenZip::Crc => (fail(t!("pp.crc", file = set.label)).bad_data(), false),
        SevenZip::NotArchive => (fail(t!("pp.notArchive", file = set.label)).bad_data(), false),
        SevenZip::Other => {
            let last = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
            let detail = if last.is_empty() { String::new() } else { format!(": {}", last) };
            (fail(format!("{}{}", t!("pp.extractError", file = set.label, code = code), detail)).bad_data(), false)
        }
    })
}

const NO_PASSWORD: &str = "nebula-no-password";

/// Espacio libre en el disco de una carpeta.
async fn room(dir: &Path) -> Option<u64> {
    let dir = dir.to_path_buf();
    blocking(move || crate::sys::disk_free(&dir)).await.flatten()
}

/// ¿Dice que el disco está lleno? Solo en inglés; los dos últimos, en Linux y macOS.
fn says_full(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    ["not enough space", "disk is full", "no space left", "disk quota exceeded"].iter().any(|t| lower.contains(t))
}

#[derive(Debug, PartialEq)]
enum SevenZip {
    Password,
    Full,
    Volumes,
    Crc,
    NotArchive,
    Other,
}

/// Qué ha pasado, según lo que escribe 7-Zip.
fn sevenzip_error(text: &str) -> SevenZip {
    let lower = text.to_ascii_lowercase();
    let says = |list: &[&str]| list.iter().any(|t| lower.contains(t));
    if says(&["wrong password", "encrypted archive"]) {
        SevenZip::Password
    } else if says_full(text) {
        SevenZip::Full
    } else if says(&["unexpected end of archive", "missing volume"]) {
        SevenZip::Volumes
    } else if says(&["crc failed", "data error"]) {
        SevenZip::Crc
    } else if says(&["can not open the file as archive", "can't open as archive", "cannot open the file as archive"]) {
        SevenZip::NotArchive
    } else {
        SevenZip::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let d = std::env::temp_dir().join(format!("nebula-pp-{}", util::new_id()));
            std::fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
        fn put(&self, path: &str, data: &[u8]) -> PathBuf {
            let p = self.0.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, data).unwrap();
            p
        }
        /// Rutas relativas de todo lo que hay, con `/`.
        fn all(&self, sub: &str) -> Vec<String> {
            let root = self.0.join(sub);
            util::tree_files(&root).iter().map(|(p, _)| p.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/")).collect()
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn archive_sets() {
        let dir = Dir::new();
        for n in [
            "a.part01.rar", "a.part02.rar", "a.part03.rar", "b.rar", "b.r00", "b.r01", "c.7z.001", "c.7z.002",
            "d.zip", "movie.mkv", "x.par2", "x.vol00+01.par2", "e.001", "e.002",
        ] {
            dir.put(n, b"x");
        }
        let sets = find_archives(&dir.0);
        let firsts: Vec<String> = sets.iter().map(|s| util::file_name(&s.first)).collect();
        assert_eq!(firsts, vec!["a.part01.rar", "b.rar", "c.7z.001", "d.zip", "e.001"]);
        assert_eq!(sets[0].members.len(), 3);
        assert_eq!(sets[1].members.len(), 3);
        assert!(sets.iter().all(|s| !s.gap));
    }

    #[test]
    fn a_missing_volume_in_the_middle_shows() {
        let gap = |names: &[&str]| {
            let sets = group_archives(names.iter().map(|n| (PathBuf::from(n), 1)).collect());
            assert_eq!(sets.len(), 1, "{:?}", names);
            sets[0].gap
        };
        let nums = |f: &dyn Fn(u32) -> String, skip: u32, max: u32| (0..=max).filter(|n| *n != skip).map(f).collect::<Vec<_>>();
        assert!(gap(&["e.001", "e.003"]) && gap(&["c.7z.001", "c.7z.002", "c.7z.004"]) && gap(&["a.part1.rar", "a.part3.rar"]));
        assert!(gap(&["b.rar", "b.r01"]) && gap(&["d.zip", "d.z02"]) && !gap(&["d.zip", "d.z01", "d.z02"]));
        assert!(!gap(&["solo.rar"]) && !gap(&["a.part00.rar", "a.part01.rar"]));
        // De .r99 se pasa a .s00.
        let old = |n: u32| if n == 0 { "b.rar".into() } else { format!("b.{}{:02}", (b'r' + ((n - 1) / 100) as u8) as char, (n - 1) % 100) };
        assert!(!gap(&nums(&old, 999, 130).iter().map(|s| s.as_str()).collect::<Vec<_>>()));
        assert!(gap(&nums(&old, 100, 130).iter().map(|s| s.as_str()).collect::<Vec<_>>()));
        // En carpetas distintas son conjuntos distintos.
        assert_eq!(group_archives(vec![("x/a.rar".into(), 1), ("y/a.rar".into(), 1)]).len(), 2);
    }

    #[test]
    fn what_7zip_says() {
        for (text, want) in [
            ("ERROR: Wrong password : Peli.mkv", SevenZip::Password),
            ("System ERROR:\nerrno=28 : No space left on device", SevenZip::Full),
            ("ERROR: There is not enough space on the disk.", SevenZip::Full),
            ("ERRORS:\nUnexpected end of archive", SevenZip::Volumes),
            ("ERROR: CRC Failed : Peli.mkv", SevenZip::Crc),
            ("ERROR: x.zip\nCannot open the file as archive", SevenZip::NotArchive),
            ("ERROR: E_FAIL", SevenZip::Other),
        ] {
            assert_eq!(sevenzip_error(text), want, "{}", text);
        }
    }

    #[test]
    fn what_a_damaged_file_matters() {
        assert!(accessory("peli.nfo", 5_000, 10_000, 100) && accessory("Peli-sample.mkv", 50, 100, 100) && accessory("foto.webp", 1, 1_000, 100));
        assert!(!accessory("Peli.mkv", 900, 1_000, 100) && !accessory("Resample.mkv", 900, 1_000, 100) && !accessory("pista01.flac", 80, 1_000, 100));
        // Un volumen pesa poco, pero sin él no se abre el comprimido.
        let volumes: Vec<(PathBuf, u64)> = (1..=200).map(|n| (PathBuf::from(format!("Peli.part{n:03}.rar")), 50)).chain([(PathBuf::from("subs.zip"), 20)]).collect();
        let sets = group_archives(volumes);
        let stake = |f: &str, bytes| at_stake(&sets, Path::new(f), bytes);
        assert_eq!((stake("Peli.part077.rar", 50), stake("subs.zip", 20), stake("otro.bin", 9)), (10_000, 20, 9));
        assert!(!accessory("Peli.part077.rar", stake("Peli.part077.rar", 50), 10_020, 100) && accessory("subs.zip", stake("subs.zip", 20), 10_020, 100));
    }

    fn moving(to: PathBuf, own: bool, discard: &[&str]) -> Moving {
        Moving { to, own, discard: discard.iter().map(|s| s.to_string()).collect(), warning: None }
    }

    #[test]
    fn everything_arrives_at_once_in_its_own_folder() {
        let d = Dir::new();
        d.put("tmp/Peli.123/Peli.part1.rar", b"r");
        d.put("tmp/Peli.123/Peli.nfo", b"nfo");
        d.put("tmp/Peli.123/Subs/es.srt", b"es");
        d.put("dl/_incompleto/Peli.123.out/Peli.mkv", b"video");
        let (work, staging) = (d.0.join("tmp/Peli.123"), d.0.join("dl/_incompleto/Peli.123.out"));
        let m = moving(d.0.join("dl/Peli"), true, &["Peli.part1.rar"]);
        let out = hand_over(&work, &staging, &m, None, &mut |_, _| true).unwrap();
        assert_eq!(out, Some(d.0.join("dl/Peli")));
        assert_eq!(d.all("dl"), ["Peli/Peli.mkv", "Peli/Peli.nfo", "Peli/Subs/es.srt"]);
        assert!(!work.exists() && !d.0.join("dl/_incompleto").exists());
        // Repetirlo (un corte justo antes de apuntar que había acabado) no cambia nada.
        assert_eq!(hand_over(&work, &staging, &m, None, &mut |_, _| true).unwrap(), Some(d.0.join("dl/Peli")));
        std::fs::remove_dir_all(d.0.join("dl/Peli")).unwrap();
        assert!(hand_over(&work, &staging, &m, None, &mut |_, _| true).is_err());
    }

    #[test]
    fn a_shared_folder_keeps_what_it_had() {
        let d = Dir::new();
        d.put("dl/video.mkv", b"mio");
        d.put("dl/_incompleto/x.1/video.mkv", b"nuevo y mas largo");
        d.put("dl/_incompleto/x.1/video.es.srt", b"sub");
        let (work, staging) = (d.0.join("dl/_incompleto/x.1"), d.0.join("dl/_incompleto/x.1.out"));
        let out = hand_over(&work, &staging, &moving(d.0.join("dl"), false, &[]), None, &mut |_, _| true).unwrap();
        assert_eq!(out, Some(d.0.join("dl/video (2).mkv")));
        assert_eq!(d.all("dl"), ["video (2).es.srt", "video (2).mkv", "video.mkv"]);
        assert_eq!(std::fs::read(d.0.join("dl/video.mkv")).unwrap(), b"mio");
    }

    /// Un fallo a mitad (aquí, un archivo donde tendría que ir una carpeta) no pierde nada y se puede repetir.
    #[test]
    fn a_failed_delivery_can_be_resumed() {
        let d = Dir::new();
        d.put("tmp/x.1/a.mkv", b"uno");
        d.put("tmp/x.1/Extras/b.mkv", b"dos");
        d.put("estorbo", b"");
        let (work, staging) = (d.0.join("tmp/x.1"), d.0.join("dl/_incompleto/x.1.out"));
        let m = moving(d.0.join("estorbo/x"), true, &[]);
        assert!(hand_over(&work, &staging, &m, None, &mut |_, _| true).is_err());
        assert_eq!(d.all("dl/_incompleto/x.1.out"), ["Extras/b.mkv", "a.mkv"]);
        std::fs::remove_file(d.0.join("estorbo")).unwrap();
        hand_over(&work, &staging, &m, None, &mut |_, _| true).unwrap();
        assert_eq!(d.all("estorbo/x"), ["Extras/b.mkv", "a.mkv"]);
    }

    #[test]
    fn backups_go_back_when_a_repair_fails() {
        let d = Dir::new();
        let a = d.put("a.mkv", b"danado");
        let before: HashSet<PathBuf> = [a.clone(), d.put("b.001", b"trozo")].into();
        for good in [false, true] {
            std::fs::rename(&a, d.0.join("a.mkv.1")).unwrap();
            d.put("a.mkv", b"rehecho");
            settle_backups(&d.0, &before, good);
            assert_eq!(std::fs::read(&a).unwrap(), if good { b"rehecho".to_vec() } else { b"danado".to_vec() });
            assert_eq!(d.all(""), ["a.mkv", "b.001"]);
        }
    }

    #[test]
    fn the_job_folder_is_never_someone_elses() {
        let d = Dir::new();
        assert_eq!(own_dir(&d.0, "Peli.1080p"), d.0.join("Peli.1080p"));
        std::fs::create_dir(d.0.join("Peli.1080p")).unwrap();
        assert_eq!(own_dir(&d.0, "Peli.1080p"), d.0.join("Peli.1080p"));
        d.put("Peli.1080p/x", b"x");
        assert_eq!(own_dir(&d.0, "Peli.1080p"), d.0.join("Peli.1080p (2)"));
    }
}
