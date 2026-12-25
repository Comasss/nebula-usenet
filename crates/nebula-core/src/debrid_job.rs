// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Descargas a través de un servicio debrid: envío del NZB, espera y descarga HTTP de los archivos.
//!
//! Cada archivo remoto se trocea en fragmentos de `CHUNK` bytes que se piden por rangos con varias
//! conexiones a la vez y se escriben directamente en su posición. Los fragmentos reutilizan los
//! segmentos del motor, así que el progreso, la pausa y la reanudación tras cerrar Nebula funcionan
//! igual que con NNTP. Al terminar se pasa por el mismo post-procesado (PAR2, extracción y mover).
//!
//! Cada descarga avanza por su cuenta, menos al enviar el NZB: de eso va una cada vez por servicio, en el
//! orden de la cola, y lo que el servicio pida esperar lo esperan todas (`Gate`).
use crate::categories::PRIO_FORCE;
use crate::config::{DebridConfig, Settings};
use crate::debrid::{self, DebridError, ErrKind, Remote, RemoteFile, RemoteState, Submitted, Upload};
use crate::disk::OutFile;
use crate::engine::{Cancel, Engine, Job, JobFile, JobOptions, JobStatus, PostInfo, SegState, Segment};
use crate::postproc::Failure;
use crate::{lerror, linfo, lwarn, nzb, util};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Tamaño de cada fragmento pedido por rango.
pub const CHUNK: u64 = 32 * 1024 * 1024;
/// Datos acumulados antes de escribir en disco.
const FLUSH: usize = 4 * 1024 * 1024;
/// Los enlaces de TorBox caducan a las 3 h si no se han empezado a usar: se renuevan antes.
const LINK_TTL: Duration = Duration::from_secs(2 * 3600);
/// Intervalo de consulta del estado en el servicio (TorBox lo actualiza cada 5 s).
const POLL: Duration = Duration::from_secs(5);
/// Tiempo máximo sin recibir datos de una conexión.
const READ_TIMEOUT: Duration = Duration::from_secs(60);
/// Tras una subida sin confirmar, tiempo que se busca el NZB en el servicio antes de volver a subirlo.
const CONFIRM_WAIT: Duration = Duration::from_secs(15 * 60);
/// Subidas sin confirmar seguidas antes de darse por vencido con este servicio.
const MAX_UNCONFIRMED: u32 = 3;
/// Con el NZB ya subido, cada cuánto se mira si el servicio lo ha añadido sin esperar a su respuesta.
const LOOKUP_EVERY: Duration = Duration::from_secs(5);
/// Lo que se espera a que aparezca una descarga enviada, o los archivos de una terminada.
const LIMBO: Duration = Duration::from_secs(5 * 60);
/// Con un servicio que no funciona, cuándo se pasa a otro método si lo hay.
const PATIENCE: Duration = Duration::from_secs(3600);
/// Y cuándo se da por fallida si no hay otro, siempre que el servicio conteste. Sin conexión se espera lo
/// que haga falta, como con NNTP.
const LAST_RESORT: Duration = Duration::from_secs(12 * 3600);
/// Veces seguidas que se vuelve a preguntar qué archivos hay cuando no son como decía el servicio.
const RECHECKS: u32 = 4;
/// Código de los errores en los que merece la pena volver a preguntarlo.
const RECHECK: &str = "RECHECK";
const HOUR: Duration = Duration::from_secs(3600);

// ---------------------------------------------------------------------------
// Modelo
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub enum DebridPhase {
    /// Pendiente de enviar el NZB al servicio.
    #[default]
    Submit,
    /// El servicio lo está descargando.
    Remote,
    /// Bajando los archivos al PC.
    Fetch,
}

pub struct DebridJob {
    /// Id del servicio en la configuración.
    pub provider: String,
    pub kind: String,
    pub label: String,
    pub phase: DebridPhase,
    pub remote_id: String,
    pub remote_hash: String,
    /// Carpeta creada en el servicio solo para esta descarga.
    pub remote_folder: String,
    /// Los archivos no están en una carpeta propia.
    pub loose: bool,
    /// El servicio ya lo tenía al enviarlo.
    pub existing: bool,
    /// Veces que se ha vuelto a enviar porque ya no estaba en el servicio.
    pub resent: u32,
    /// Veces seguidas que se ha vuelto a preguntar qué archivos hay.
    pub rechecks: u32,
    /// Desde cuándo no aparece en el servicio, o aparece terminado y sin archivos.
    pub limbo_since: Option<Instant>,
    /// Espera tras un error al enviar: entretanto pueden pasar otras.
    pub resting: bool,
    /// Elegido por defecto (no a mano): si falla se puede probar el siguiente servicio.
    pub auto: bool,
    /// Servicios que ya fallaron con este NZB.
    pub tried: Vec<String>,
    /// Tamaño estimado hasta conocer los archivos finales.
    pub estimate: u64,
    pub remote_percent: f64,
    pub remote_speed: u64,
    pub remote_eta: u64,
    pub remote_state: String,
    /// Aviso temporal (reintentos, esperas).
    pub notice: Option<String>,
    /// Hay un gestor en marcha para este trabajo.
    pub running: bool,
    /// Enlaces de descarga por índice de archivo.
    pub links: HashMap<u32, (String, Instant)>,
    /// Progreso de la subida del NZB: bytes entregados, total y velocidad.
    pub upload_sent: Arc<AtomicU64>,
    pub upload_total: u64,
    pub upload_speed: u64,
    /// La subida no se confirmó: hasta cuándo se busca el NZB por su hash antes de reenviarlo.
    pub confirm_until: Option<Instant>,
    /// Subidas seguidas que el servicio no confirmó.
    pub unconfirmed: u32,
    /// Desde cuándo se espera al servicio con el NZB ya subido (para mostrar el tiempo).
    pub wait_since: Option<Instant>,
}

impl DebridJob {
    pub fn new(cfg: &DebridConfig, auto: bool, estimate: u64) -> Self {
        Self {
            provider: cfg.id.clone(),
            kind: cfg.kind.clone(),
            label: cfg.label(),
            phase: DebridPhase::Submit,
            remote_id: String::new(),
            remote_hash: String::new(),
            remote_folder: String::new(),
            loose: false,
            existing: false,
            resent: 0,
            rechecks: 0,
            limbo_since: None,
            resting: false,
            auto,
            tried: Vec::new(),
            estimate,
            remote_percent: 0.0,
            remote_speed: 0,
            remote_eta: 0,
            remote_state: t!("dj.willSend", name = cfg.label()),
            notice: None,
            running: false,
            links: HashMap::new(),
            upload_sent: Arc::default(),
            upload_total: 0,
            upload_speed: 0,
            confirm_until: None,
            unconfirmed: 0,
            wait_since: None,
        }
    }

    pub fn saved(&self) -> SavedDebrid {
        SavedDebrid {
            provider: self.provider.clone(),
            kind: self.kind.clone(),
            label: self.label.clone(),
            phase: self.phase,
            remote_id: self.remote_id.clone(),
            remote_hash: self.remote_hash.clone(),
            remote_folder: self.remote_folder.clone(),
            loose: self.loose,
            existing: self.existing,
            resent: self.resent,
            auto: self.auto,
            tried: self.tried.clone(),
            estimate: self.estimate,
            confirming: self.confirm_until.is_some(),
            unconfirmed: self.unconfirmed,
        }
    }

    pub fn from_saved(s: SavedDebrid) -> Self {
        let state = match s.phase {
            DebridPhase::Submit => t!("dj.willSend", name = s.label),
            DebridPhase::Remote => t!("dj.checking", name = s.label),
            DebridPhase::Fetch => t!("dj.fetching", name = s.label),
        };
        Self {
            provider: s.provider,
            kind: s.kind,
            label: s.label,
            phase: s.phase,
            remote_id: s.remote_id,
            remote_hash: s.remote_hash,
            remote_folder: s.remote_folder,
            loose: s.loose,
            existing: s.existing,
            resent: s.resent,
            rechecks: 0,
            limbo_since: None,
            resting: false,
            auto: s.auto,
            tried: s.tried,
            estimate: s.estimate,
            remote_percent: 0.0,
            remote_speed: 0,
            remote_eta: 0,
            remote_state: state,
            notice: None,
            running: false,
            links: HashMap::new(),
            upload_sent: Arc::default(),
            upload_total: 0,
            upload_speed: 0,
            // Se cerró Nebula mientras se comprobaba: se vuelve a dar el plazo completo.
            confirm_until: s.confirming.then(|| Instant::now() + CONFIRM_WAIT),
            unconfirmed: s.unconfirmed,
            wait_since: s.confirming.then(Instant::now),
        }
    }

    /// Lo que hay de esta descarga en el servicio.
    pub fn remote(&self, files: &[JobFile]) -> Remote {
        let loose = if self.loose { files.iter().filter_map(|f| f.remote.clone()).collect() } else { Vec::new() };
        Remote { id: self.remote_id.clone(), hash: self.remote_hash.clone(), folder: self.remote_folder.clone(), loose }
    }

    /// Porcentaje subido del NZB.
    pub fn upload_percent(&self) -> f64 {
        if self.upload_total == 0 {
            return 0.0;
        }
        (self.upload_sent.load(Ordering::Relaxed) as f64 / self.upload_total as f64 * 100.0).min(100.0)
    }

    pub fn view(&self) -> DebridView {
        DebridView {
            provider: self.label.clone(),
            kind: self.kind.clone(),
            phase: self.phase,
            state: self.remote_state.clone(),
            upload: if self.phase == DebridPhase::Submit { self.upload_percent() } else { 100.0 },
            waiting: self.wait_since.is_some(),
            remote: match self.phase {
                DebridPhase::Submit => 0.0,
                DebridPhase::Remote => self.remote_percent,
                DebridPhase::Fetch => 100.0,
            },
        }
    }
}

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default, rename_all = "camelCase")]
pub struct SavedDebrid {
    pub provider: String,
    pub kind: String,
    pub label: String,
    pub phase: DebridPhase,
    pub remote_id: String,
    pub remote_hash: String,
    pub remote_folder: String,
    pub loose: bool,
    pub existing: bool,
    pub resent: u32,
    pub auto: bool,
    pub tried: Vec<String>,
    pub estimate: u64,
    pub confirming: bool,
    pub unconfirmed: u32,
}

#[derive(Serialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DebridView {
    pub provider: String,
    pub kind: String,
    pub phase: DebridPhase,
    pub state: String,
    /// Progreso de cada fase (0-100): subida del NZB y descarga en el servicio.
    pub upload: f64,
    pub remote: f64,
    /// NZB subido; se espera a que el servicio lo acepte (sin progreso que mostrar).
    pub waiting: bool,
}

/// Fragmentos de un archivo de `size` bytes (al menos uno, aunque esté vacío).
pub fn chunk_segments(size: u64) -> Vec<Segment> {
    let n = size.div_ceil(CHUNK).max(1);
    (0..n)
        .map(|i| Segment {
            bytes: (size - (i * CHUNK).min(size)).min(CHUNK),
            message_id: String::new(),
            state: SegState::Pending,
            tried: 0,
            attempts: 0,
        })
        .collect()
}

/// Archivo de la cola para un archivo remoto. `name` es la ruta relativa con `/`.
pub fn job_file(name: String, size: u64, remote: String) -> JobFile {
    let segments = chunk_segments(size);
    let lower = name.to_ascii_lowercase();
    JobFile {
        is_par2: lower.ends_with(".par2"),
        is_vol: nzb::vol_blocks_of(&name).is_some(),
        vol_blocks: nzb::vol_blocks_of(&name).unwrap_or(0),
        remaining: segments.len() as u32,
        subject: name.clone(),
        name,
        bytes: size,
        segments,
        done_bytes: 0,
        failed_bytes: 0,
        failed_segs: 0,
        held: false,
        complete: false,
        yenc_name: None,
        handle: None,
        remote: Some(remote),
        synced: String::new(),
    }
}

/// Ruta local (dentro de la carpeta temporal) de un archivo con ruta relativa `a/b/c`.
pub fn local_path(work_dir: &Path, name: &str) -> PathBuf {
    let mut p = work_dir.to_path_buf();
    for c in name.split('/').filter(|c| !c.is_empty()) {
        p.push(c);
    }
    p
}

/// Nombres locales seguros y únicos para los archivos remotos.
fn local_names(files: &[RemoteFile]) -> Vec<String> {
    let mut seen = HashSet::new();
    files
        .iter()
        .map(|f| {
            let clean = f.path.split('/').filter(|c| !c.is_empty()).map(util::sanitize_filename).collect::<Vec<_>>().join("/");
            let clean = if clean.is_empty() { "archivo".to_string() } else { clean };
            let mut name = clean.clone();
            let mut n = 2;
            while !seen.insert(name.to_ascii_lowercase()) {
                name = format!("{} ({})", clean, n);
                n += 1;
            }
            name
        })
        .collect()
}

/// Post-procesado que se pide a TorBox según las opciones del trabajo.
pub fn pp_mode(o: &JobOptions) -> i32 {
    match (o.par2, o.extract, o.delete_archives) {
        (_, true, true) => -1,
        (_, true, false) => 2,
        (true, false, _) => 1,
        (false, false, _) => 0,
    }
}

fn has_nntp(s: &Settings) -> bool {
    s.servers.iter().any(|x| x.enabled && !x.host.trim().is_empty())
}

/// Servicio con el que descargar un NZB nuevo. `via`: "nntp", "debrid", id de un servicio o nada
/// (el método por defecto). Devuelve el servicio y si se eligió automáticamente.
/// Sin servidores NNTP configurados, el método por defecto es el primer servicio debrid.
pub fn resolve(s: &Settings, via: Option<&str>) -> Option<(DebridConfig, bool)> {
    let first = || s.debrid.iter().find(|d| d.usable()).cloned().map(|d| (d, true));
    let default = || if s.download_via == "debrid" || !has_nntp(s) { first() } else { None };
    match via.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) if v == "nntp" || v.starts_with("nntp:") || crate::engine::pinned_server(s, Some(v)).is_some() => None,
        Some("debrid") => first(),
        Some(id) => s.debrid.iter().find(|d| d.id == id && d.usable()).cloned().map(|d| (d, false)).or_else(default),
        None => default(),
    }
}

/// ¿Puede avanzar? Con la cola en pausa, solo lo que se ha forzado.
fn moves(paused: bool, j: &Job) -> bool {
    j.status.is_download() && !j.cancel.is() && (!paused || j.priority >= PRIO_FORCE)
}

/// Otro método para una descarga cuyo servicio no puede con ella.
enum Other {
    Service(DebridConfig),
    Nntp,
}

fn with_label(msg: &str, label: &str) -> String {
    if msg.contains(label) {
        msg.to_string()
    } else {
        format!("{}: {}", label, msg)
    }
}

// ---------------------------------------------------------------------------
// Turnos para enviar
// ---------------------------------------------------------------------------

/// Envíos por hora que admite cada servicio (0: sin tope conocido). TorBox corta a los 60.
fn hourly(kind: &str) -> usize {
    if kind == "torbox" {
        55
    } else {
        0
    }
}

/// Lo que comparten las descargas de un mismo servicio al enviar su NZB: va una subida a la vez, y si el
/// servicio pide esperar, esperan todas en vez de subir cada una el suyo para que lo rechace.
#[derive(Default)]
pub struct Gate(Mutex<GateState>);

#[derive(Default)]
struct GateState {
    busy: bool,
    until: Option<Instant>,
    reason: String,
    /// Veces seguidas que el servicio ha pedido esperar.
    holds: u32,
    /// Envíos de la última hora.
    sent: VecDeque<Instant>,
}

impl Gate {
    /// Ocupa el turno. Si no se puede, dice por qué y cuánto falta (nada si solo es que hay otro enviando).
    fn enter(&self, kind: &str, label: &str) -> Result<(), Option<(String, Duration)>> {
        let mut g = self.0.lock();
        let now = Instant::now();
        if let Some(t) = g.until.filter(|t| *t > now) {
            return Err(Some((g.reason.clone(), t - now)));
        }
        while g.sent.front().is_some_and(|t| now.duration_since(*t) >= HOUR) {
            g.sent.pop_front();
        }
        let max = hourly(kind);
        if max > 0 && g.sent.len() >= max {
            let left = HOUR.saturating_sub(now.duration_since(g.sent[0]));
            return Err(Some((t!("dj.hourly", name = label, n = max), left)));
        }
        if g.busy {
            return Err(None);
        }
        g.busy = true;
        Ok(())
    }

    /// Apunta cómo ha ido un envío.
    fn sent(&self, res: &Result<Submitted, DebridError>) {
        let mut g = self.0.lock();
        match res {
            Err(e) if e.offline() => return,
            Err(e) if e.kind == ErrKind::Busy => {
                // 1, 2, 4, 8 y 15 minutos, si el servicio no dice cuánto.
                let wait = e.after.unwrap_or(Duration::from_secs((60u64 << g.holds.min(4)).min(900)));
                g.holds += 1;
                g.until = Some(Instant::now() + wait);
                g.reason = e.msg.clone();
            }
            _ => g.holds = 0,
        }
        g.sent.push_back(Instant::now());
    }
}

/// El turno para enviar: se deja al soltarlo.
struct Turn(Arc<Gate>);

impl Drop for Turn {
    fn drop(&mut self) {
        self.0 .0.lock().busy = false;
    }
}

// ---------------------------------------------------------------------------
// Gestor de cada trabajo
// ---------------------------------------------------------------------------

/// Datos del trabajo que necesita el gestor en cada paso.
struct Snap {
    phase: DebridPhase,
    provider: String,
    label: String,
    remote: Remote,
    name: String,
    password: Option<String>,
    options: JobOptions,
    nzb_path: PathBuf,
    cancel: Arc<Cancel>,
    /// Bytes ya bajados.
    done: u64,
}

enum Next {
    Now,
    After(Duration),
    Stop,
}

/// Marca el gestor como terminado al salir (por cualquier camino).
struct Running {
    e: Arc<Engine>,
    id: String,
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut st = self.e.st.lock();
        if let Some(d) = st.jobs.iter_mut().find(|j| j.id == self.id).and_then(|j| j.debrid.as_mut()) {
            d.running = false;
            d.remote_speed = 0;
        }
    }
}

async fn sleep_or_cancel(cancel: &Cancel, d: Duration) {
    tokio::select! {
        _ = tokio::time::sleep(d) => {}
        _ = cancel.wait() => {}
    }
}

async fn drive(e: Arc<Engine>, id: String) {
    let _running = Running { e: e.clone(), id: id.clone() };
    // Desde cuándo falla sin avanzar nada, cuántas veces seguidas y cuánto se llevaba bajado.
    let mut trouble: Option<(Instant, u32, u64)> = None;
    loop {
        let Some(s) = e.debrid_snap(&id) else { return };
        let cfg = e.settings.read().debrid.iter().find(|d| d.id == s.provider).cloned();
        let Some(cfg) = cfg.filter(|c| c.usable()) else {
            e.debrid_failed(&id, t!("dj.notConfigured", name = s.label)).await;
            return;
        };
        let res = match s.phase {
            DebridPhase::Submit => submit(&e, &id, &cfg, &s).await,
            DebridPhase::Remote => poll(&e, &id, &cfg, &s).await,
            DebridPhase::Fetch => fetch(&e, &id, &cfg, &s).await,
        };
        let err = match res {
            Ok(Next::Now) => {
                trouble = None;
                continue;
            }
            Ok(Next::After(d)) => {
                trouble = None;
                sleep_or_cancel(&s.cancel, d).await;
                continue;
            }
            Ok(Next::Stop) => return,
            Err(err) => err,
        };
        match err.kind {
            ErrKind::Transient | ErrKind::Busy => {
                let (since, n) = match trouble {
                    Some((since, n, done)) if done >= s.done => (since, n + 1),
                    _ => (Instant::now(), 1),
                };
                trouble = Some((since, n, s.done));
                if err.kind == ErrKind::Transient && e.debrid_gives_up(&id, &err, since.elapsed()).await {
                    e.debrid_failed(&id, err.msg).await;
                    return;
                }
                let wait = err.after.map_or(if err.kind == ErrKind::Busy { 60 } else { (5u64 << n.min(5)).min(120) }, |d| d.as_secs().min(900));
                if n == 1 || n % 10 == 0 {
                    lwarn!("«{}»: {}", s.name, with_label(&err.msg, &s.label));
                }
                let notice = format!("{} {}", with_label(&err.msg, &s.label), t!("dj.retryIn", secs = wait));
                e.debrid_mut(&id, |_, d| {
                    d.notice = Some(notice);
                    d.resting = true;
                });
                sleep_or_cancel(&s.cancel, Duration::from_secs(wait)).await;
                e.debrid_mut(&id, |_, d| d.resting = false);
            }
            // Con una clave mala no fallan todas las de la cola: se quedan en pausa hasta que se arregle.
            ErrKind::Auth if e.debrid_other(&id).is_none() => {
                e.debrid_hold(&id, err.msg);
                return;
            }
            ErrKind::Auth | ErrKind::Fatal => {
                e.debrid_failed(&id, err.msg).await;
                return;
            }
        }
    }
}

async fn submit(e: &Arc<Engine>, id: &str, cfg: &DebridConfig, s: &Snap) -> Result<Next, DebridError> {
    let Some(turn) = e.debrid_turn(id, cfg, s).await else { return Ok(Next::Stop) };
    let raw = tokio::fs::read(&s.nzb_path)
        .await
        .map_err(|err| DebridError::new(ErrKind::Fatal, t!("dj.readNzb", error = err)))?;
    let data = nzb::maybe_gunzip(&raw).map_err(|m| DebridError::new(ErrKind::Fatal, m))?;
    let total = data.len() as u64;
    let mut folder = s.remote.folder.clone();
    if folder.is_empty() {
        folder = debrid::prepare(cfg, &s.name).await?;
        if e.debrid_mut(id, |_, d| d.remote_folder = folder.clone()).is_none() {
            // Se quitó de la cola mientras se creaba.
            let _ = debrid::remove(cfg, &Remote { folder, ..Default::default() }).await;
            return Ok(Next::Stop);
        }
    }
    let Some(sent) = e.debrid_mut(id, |_, d| {
        d.upload_sent.store(0, Ordering::Relaxed);
        d.upload_total = total;
        d.upload_speed = 0;
        d.wait_since = None;
        d.notice = None;
        d.remote_state = t!("dj.uploading", name = s.label, done = util::fmt_bytes(0), total = util::fmt_bytes(total));
        d.upload_sent.clone()
    }) else {
        return Ok(Next::Stop);
    };
    let up = Upload {
        nzb: &data,
        name: &s.name,
        password: s.password.as_deref(),
        folder: &folder,
        post_processing: pp_mode(&s.options),
        sent: sent.clone(),
    };
    let sent_as = Remote { hash: debrid::nzb_hash(&data), folder: folder.clone(), ..Default::default() };
    let send = debrid::submit(cfg, &up);
    tokio::pin!(send);
    // Mientras se sube se actualizan el progreso, la velocidad y el estado una vez por segundo.
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut speed = util::Speedo::new(5000);
    let mut uploaded: Option<Instant> = None;
    let mut next_lookup = Instant::now();
    let res = loop {
        tokio::select! {
            r = &mut send => break r,
            _ = s.cancel.wait() => {
                // Puede que lo haya recibido entero y lo añada aunque ya nadie lo espere.
                if sent.load(Ordering::Relaxed) >= total {
                    e.debrid_discard(&s.name, &cfg.id, sent_as);
                }
                return Ok(Next::Stop);
            }
            _ = tick.tick() => {
                let now = sent.load(Ordering::Relaxed);
                speed.push(now);
                let rate = speed.rate();
                if now >= total && uploaded.is_none() {
                    let at = Instant::now();
                    uploaded = Some(at);
                    next_lookup = at + LOOKUP_EVERY;
                    e.debrid_mut(id, |_, d| d.wait_since = Some(at));
                }
                e.debrid_mut(id, |_, d| {
                    if let Some(at) = uploaded {
                        d.upload_speed = 0;
                        d.remote_state = t!("dj.processing", name = s.label, time = fmt_wait(at.elapsed()));
                    } else {
                        d.upload_speed = rate;
                        d.remote_state = t!("dj.uploading", name = s.label, done = util::fmt_bytes(now), total = util::fmt_bytes(total));
                    }
                });
                // TorBox analiza el NZB antes de contestar y con NZB grandes tarda (o su pasarela corta con 504),
                // pero lo añade a la cuenta en cuanto termina: se busca por su hash para seguir sin esperar a la respuesta.
                if uploaded.is_some() && Instant::now() >= next_lookup && debrid::finds_by_hash(cfg) {
                    next_lookup = Instant::now() + LOOKUP_EVERY;
                    if let Ok(st) = debrid::status(cfg, &sent_as).await {
                        if st.state != RemoteState::Missing {
                            break Ok(Submitted { id: st.id.unwrap_or_default(), hash: sent_as.hash.clone(), ..Default::default() });
                        }
                    }
                }
            }
        }
    };
    turn.0.sent(&res);
    drop(turn);
    e.debrid_mut(id, |_, d| {
        d.upload_speed = 0;
        d.wait_since = None;
    });
    let r = res?;
    if r.unconfirmed {
        lwarn!("{}", t!("log.dj.unconfirmed", name = s.name, provider = s.label));
    }
    let updated = e.debrid_mut(id, |_, d| {
        d.remote_id = r.id.clone();
        d.remote_hash = r.hash.clone();
        d.existing = r.existing;
        d.phase = DebridPhase::Remote;
        d.remote_state = if r.unconfirmed {
            t!("dj.confirming", name = s.label, time = fmt_wait(Duration::ZERO))
        } else {
            t!("dj.queuedAt", name = s.label)
        };
        d.remote_percent = 0.0;
        d.limbo_since = None;
        d.notice = None;
        if r.unconfirmed {
            d.confirm_until = Some(Instant::now() + CONFIRM_WAIT);
            d.unconfirmed += 1;
            d.wait_since = Some(Instant::now());
        } else {
            d.confirm_until = None;
            d.unconfirmed = 0;
        }
    });
    if updated.is_none() {
        // Se quitó de la cola mientras se enviaba.
        e.debrid_discard(&s.name, &cfg.id, Remote { id: r.id, hash: r.hash, folder: folder.clone(), loose: Vec::new() });
        return Ok(Next::Stop);
    }
    linfo!("{}", t!("log.dj.sent", name = s.name, provider = s.label));
    e.save_queue();
    Ok(Next::Now)
}

/// Tiempo de espera como m:ss.
fn fmt_wait(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}

async fn poll(e: &Arc<Engine>, id: &str, cfg: &DebridConfig, s: &Snap) -> Result<Next, DebridError> {
    let st = debrid::status(cfg, &s.remote).await?;
    let missing = st.state == RemoteState::Missing;
    let limbo = match st.state {
        RemoteState::Missing => Some(t!("debrid.gone", name = s.label)),
        RemoteState::Empty => Some(t!("debrid.empty", name = s.label)),
        _ => None,
    };
    let Some((confirm, waited, again)) = e.debrid_mut(id, |j, d| {
        if let Some(i) = &st.id {
            d.remote_id = i.clone();
        }
        if !missing {
            d.confirm_until = None;
            d.wait_since = None;
        }
        if limbo.is_none() {
            d.limbo_since = None;
        }
        let confirm = d.confirm_until.map(|t| (t, d.unconfirmed));
        let waited = if limbo.is_some() && confirm.is_none() { d.limbo_since.get_or_insert_with(Instant::now).elapsed() } else { Duration::ZERO };
        // Volver a enviarlo tiene sentido si lo que hay es un intento anterior, o si ya se estaba bajando.
        (confirm, waited, d.resent == 0 && (d.existing || !j.files.is_empty()))
    }) else {
        return Ok(Next::Stop);
    };
    // Subida sin confirmar: mientras no aparezca se sigue buscando y, pasado el plazo, se vuelve a subir.
    if let Some((until, rounds)) = confirm {
        if Instant::now() < until {
            e.debrid_mut(id, |_, d| {
                let waited = d.wait_since.map(|t| t.elapsed()).unwrap_or_default();
                d.remote_state = t!("dj.confirming", name = s.label, time = fmt_wait(waited));
                d.notice = None;
            });
            return Ok(Next::After(LOOKUP_EVERY));
        }
        if rounds >= MAX_UNCONFIRMED {
            return Err(DebridError::new(ErrKind::Fatal, t!("dj.neverConfirmed", name = s.label)));
        }
        lwarn!("{}", t!("dj.notConfirmed", name = s.label));
        e.debrid_mut(id, |_, d| {
            d.confirm_until = None;
            d.wait_since = None;
            d.phase = DebridPhase::Submit;
            d.remote_hash.clear();
            d.notice = Some(t!("dj.notConfirmed", name = s.label));
        });
        e.save_queue();
        return Ok(Next::Now);
    }
    let every = e.debrid_every(&cfg.id);
    let failed = match st.state {
        RemoteState::Working { percent, speed, eta, state } => {
            e.debrid_mut(id, |_, d| {
                d.remote_percent = percent;
                d.remote_speed = speed;
                d.remote_eta = eta;
                d.remote_state = t!("dj.stateAt", state = state, name = s.label);
                d.notice = None;
            });
            return Ok(Next::After(every));
        }
        RemoteState::Ready { files, loose } => {
            let n = files.len();
            let total: u64 = files.iter().map(|f| f.size).sum();
            let old = e.debrid_ready(id, files, loose);
            // Lo que se bajó antes y ya no es lo mismo.
            let _ = tokio::task::spawn_blocking(move || old.iter().for_each(|p| drop(std::fs::remove_file(p)))).await;
            linfo!("{}", t!("log.dj.ready", name = s.name, provider = s.label, n = n, size = util::fmt_bytes(total)));
            e.save_queue();
            return Ok(Next::Now);
        }
        RemoteState::Missing | RemoteState::Empty if waited < LIMBO => return Ok(Next::After(every)),
        RemoteState::Missing | RemoteState::Empty => limbo.unwrap_or_default(),
        RemoteState::Failed(msg) => msg,
    };
    if !again {
        return Err(DebridError::new(ErrKind::Fatal, failed));
    }
    lwarn!("{}", t!("log.dj.resend", name = s.name, error = failed.trim_end_matches('.'), provider = s.label));
    // Si sigue ahí, el servicio volvería a contestar que ya lo tiene.
    if !e.debrid_shared(id, &cfg.id, &s.remote) {
        let _ = debrid::remove(cfg, &s.remote).await;
    }
    e.debrid_mut(id, |_, d| {
        d.resent += 1;
        d.phase = DebridPhase::Submit;
        d.remote_id.clear();
        d.remote_hash.clear();
        d.remote_folder.clear();
        d.loose = false;
        d.existing = false;
        d.limbo_since = None;
        d.links.clear();
        d.remote_state = t!("dj.willSend", name = s.label);
    });
    e.save_queue();
    Ok(Next::Now)
}

async fn fetch(e: &Arc<Engine>, id: &str, cfg: &DebridConfig, s: &Snap) -> Result<Next, DebridError> {
    if e.debrid_done(id) {
        e.debrid_finish(id, s);
        return Ok(Next::Stop);
    }
    let permit = match e.debrid_fetch.try_acquire() {
        Ok(p) => p,
        Err(_) => {
            e.debrid_mut(id, |_, d| d.remote_state = t!("dj.readyWaiting", name = s.label));
            tokio::select! {
                p = e.debrid_fetch.acquire() => match p {
                    Ok(p) => p,
                    Err(_) => return Ok(Next::Stop),
                },
                _ = s.cancel.wait() => return Ok(Next::Stop),
            }
        }
    };
    if !e.debrid_active(id) {
        return Ok(Next::Now);
    }
    e.debrid_mut(id, |_, d| {
        d.remote_state = t!("dj.fetching", name = s.label);
        d.notice = None;
    });
    let conns = e.settings.read().debrid_connections.clamp(1, 32) as usize;
    let run = Arc::new(Cancel::default());
    let failure: Arc<Mutex<Option<ChunkErr>>> = Arc::new(Mutex::new(None));
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..conns {
        set.spawn(worker(e.clone(), id.to_string(), cfg.clone(), s.cancel.clone(), run.clone(), failure.clone()));
    }
    while set.join_next().await.is_some() {}
    drop(permit);
    let failure = failure.lock().take();
    match failure {
        // Lo que hay en el servicio ya no es lo que decía: se le vuelve a preguntar. Lo bajado sigue valiendo.
        Some(ChunkErr::Api(err)) if err.is_gone() || err.code == RECHECK => {
            let n = e.debrid_mut(id, |_, d| {
                d.rechecks += 1;
                d.links.clear();
                if d.rechecks <= RECHECKS {
                    d.phase = DebridPhase::Remote;
                }
                d.rechecks
            });
            let Some(n) = n else { return Ok(Next::Stop) };
            if n > RECHECKS {
                return Err(DebridError { kind: ErrKind::Fatal, ..err });
            }
            lwarn!("«{}»: {}", s.name, with_label(&err.msg, &s.label));
            return Ok(Next::After(backoff(n)));
        }
        Some(ChunkErr::Api(err)) => return Err(err),
        Some(ChunkErr::Disk(err)) => {
            e.debrid_write_error(id, err);
            return Ok(Next::Stop);
        }
        _ => {}
    }
    if e.debrid_done(id) {
        e.debrid_finish(id, s);
        return Ok(Next::Stop);
    }
    Ok(Next::Now)
}

// ---------------------------------------------------------------------------
// Descarga HTTP por fragmentos
// ---------------------------------------------------------------------------

pub struct ChunkTask {
    fi: u32,
    ci: u32,
    offset: u64,
    len: u64,
    /// Tamaño del archivo entero, según el servicio.
    size: u64,
    remote: String,
    name: String,
}

enum ChunkErr {
    /// Pausa, cancelación o fallo de otra conexión.
    Stop,
    /// El archivo ocupa más de lo que decía el servicio: se ha vuelto a trocear.
    Resized,
    Api(DebridError),
    Disk(std::io::Error),
}

async fn worker(
    e: Arc<Engine>,
    id: String,
    cfg: DebridConfig,
    cancel: Arc<Cancel>,
    run: Arc<Cancel>,
    failure: Arc<Mutex<Option<ChunkErr>>>,
) {
    loop {
        if run.is() || cancel.is() {
            return;
        }
        let Some(t) = e.debrid_take(&id) else { return };
        let mut written = 0u64;
        match chunk(&e, &id, &cfg, &t, &cancel, &run, &mut written).await {
            Ok(()) => e.debrid_chunk_done(&id, &t, written),
            Err(ChunkErr::Resized) => {}
            Err(err) => {
                e.debrid_chunk_back(&id, &t, written);
                if matches!(err, ChunkErr::Stop) {
                    return;
                }
                {
                    let mut f = failure.lock();
                    if f.is_none() {
                        *f = Some(err);
                    }
                }
                run.cancel();
                return;
            }
        }
    }
}

fn backoff(tries: u32) -> Duration {
    Duration::from_secs((1u64 << tries.min(5)).min(30))
}

#[derive(Debug, PartialEq)]
enum Body {
    /// Trae lo pedido, tras `skip` bytes de más (un servidor sin rangos manda el archivo desde el principio).
    Good { skip: u64 },
    /// Es otra cosa: otro trozo, o la página de error de un enlace que ya no vale.
    Wrong,
    /// El archivo no ocupa lo que decía el servicio.
    OtherSize(u64),
}

/// Comprueba qué trae una respuesta correcta antes de escribirla. `len` es lo que ocupa el cuerpo.
fn check_body(h: &reqwest::header::HeaderMap, partial: bool, len: Option<u64>, t: &ChunkTask, start: u64) -> Body {
    let text = |name| h.get(name).and_then(|v: &reqwest::header::HeaderValue| v.to_str().ok()).unwrap_or("").trim().to_ascii_lowercase();
    let page = text(reqwest::header::CONTENT_TYPE).starts_with("text/html");
    if page && !t.name.to_ascii_lowercase().contains(".htm") {
        return Body::Wrong;
    }
    if !partial {
        return match len {
            Some(n) if n != t.size => Body::OtherSize(n),
            _ => Body::Good { skip: start },
        };
    }
    // «bytes 0-99/1234», o «bytes 0-99/*» si no sabe el total.
    let range = text(reqwest::header::CONTENT_RANGE);
    let parsed = range.strip_prefix("bytes").and_then(|r| {
        let (span, total) = r.trim().split_once('/')?;
        let from: u64 = span.split_once('-')?.0.trim().parse().ok()?;
        Some((from, total.trim().parse::<u64>().ok()))
    });
    match parsed {
        Some((_, Some(total))) if total != t.size => Body::OtherSize(total),
        Some((from, _)) if from == start => Body::Good { skip: 0 },
        // Sin la cabecera, que al menos ocupe lo pedido.
        None if len == Some(t.offset + t.len - start) => Body::Good { skip: 0 },
        _ => Body::Wrong,
    }
}

/// Baja un fragmento (reanudando dentro de él si se corta la conexión).
async fn chunk(
    e: &Arc<Engine>,
    id: &str,
    cfg: &DebridConfig,
    t: &ChunkTask,
    cancel: &Cancel,
    run: &Cancel,
    written: &mut u64,
) -> Result<(), ChunkErr> {
    let Some(file) = e.debrid_file(id, t.fi) else { return Err(ChunkErr::Stop) };
    let recheck = |msg: String| ChunkErr::Api(DebridError::new(ErrKind::Transient, msg).with_code(RECHECK));
    if t.size == 0 {
        // O está vacío, o el servicio no ha dicho cuánto ocupa.
        let url = e.debrid_link(id, cfg, t, false).await.map_err(ChunkErr::Api)?;
        let resp = tokio::time::timeout(READ_TIMEOUT, debrid::FILES.get(&url).send()).await;
        return match resp {
            Ok(Ok(r)) if r.status().is_success() => match r.content_length() {
                Some(n) if n > 0 => {
                    e.debrid_resize(id, t.fi, n);
                    Err(ChunkErr::Resized)
                }
                // Un archivo vacío también hay que crearlo.
                _ => e.debrid_write(id, t.fi, &file, Vec::new(), 0).await.map(|_| ()).map_err(ChunkErr::Disk),
            },
            Ok(Ok(r)) => Err(recheck(t!("dj.badLink", file = t.name, status = r.status().as_u16()))),
            _ => Err(ChunkErr::Api(DebridError::new(ErrKind::Transient, t!("dj.noResponse", name = cfg.label(), file = t.name)).with_code("NET"))),
        };
    }
    let mut tries = 0u32;
    let mut refresh = false;
    loop {
        if cancel.is() || run.is() || !e.debrid_active(id) {
            return Err(ChunkErr::Stop);
        }
        let url = match e.debrid_link(id, cfg, t, refresh).await {
            Ok(u) => u,
            Err(err) if matches!(err.kind, ErrKind::Transient | ErrKind::Busy) && tries < 5 => {
                tries += 1;
                sleep_or_cancel(cancel, backoff(tries)).await;
                continue;
            }
            Err(err) => return Err(ChunkErr::Api(err)),
        };
        refresh = false;
        let start = t.offset + *written;
        let end = t.offset + t.len - 1;
        let req = debrid::FILES.get(&url).header(reqwest::header::RANGE, format!("bytes={}-{}", start, end)).send();
        let resp = match tokio::time::timeout(READ_TIMEOUT, req).await {
            Ok(Ok(r)) => r,
            Ok(Err(err)) => {
                tries += 1;
                if tries > 6 {
                    return Err(ChunkErr::Api(DebridError::new(
                        ErrKind::Transient,
                        t!("dj.fetchFailed", file = t.name, error = util::error_chain(&err.without_url())),
                    ).with_code("NET")));
                }
                sleep_or_cancel(cancel, backoff(tries)).await;
                continue;
            }
            Err(_) => {
                tries += 1;
                if tries > 6 {
                    return Err(ChunkErr::Api(DebridError::new(ErrKind::Transient, t!("dj.noResponse", name = cfg.label(), file = t.name)).with_code("NET")));
                }
                continue;
            }
        };
        let status = resp.status().as_u16();
        let skip = match status {
            200 | 206 => match check_body(resp.headers(), status == 206, resp.content_length(), t, start) {
                Body::Good { skip } => skip,
                Body::Wrong => {
                    tries += 1;
                    if tries > 4 {
                        return Err(recheck(t!("dj.wrongData", file = t.name, name = cfg.label())));
                    }
                    refresh = true;
                    sleep_or_cancel(cancel, backoff(tries)).await;
                    continue;
                }
                Body::OtherSize(_) => return Err(recheck(t!("dj.sizeMismatch", file = t.name, name = cfg.label()))),
            },
            401 | 403 | 404 | 410 => {
                tries += 1;
                if tries > 4 {
                    return Err(recheck(t!("dj.badLink", file = t.name, status = status)));
                }
                refresh = true;
                continue;
            }
            416 => return Err(recheck(t!("dj.sizeMismatch", file = t.name, name = cfg.label()))),
            429 | 500..=599 => {
                tries += 1;
                if tries > 6 {
                    return Err(ChunkErr::Api(DebridError::new(
                        ErrKind::Transient,
                        t!("dj.httpError", status = status, file = t.name),
                    )));
                }
                sleep_or_cancel(cancel, backoff(tries)).await;
                continue;
            }
            c => return Err(recheck(t!("dj.httpError", status = c, file = t.name))),
        };
        match stream(e, id, t.fi, resp, &file, start, end + 1 - start, skip, cancel, run, written).await {
            Ok(()) => return Ok(()),
            Err(StreamErr::Stop) => return Err(ChunkErr::Stop),
            Err(StreamErr::Disk(err)) => return Err(ChunkErr::Disk(err)),
            Err(StreamErr::Net(msg)) => {
                tries += 1;
                if tries > 6 {
                    return Err(ChunkErr::Api(DebridError::new(ErrKind::Transient, format!("{} ({})", msg, t.name)).with_code("NET")));
                }
                sleep_or_cancel(cancel, backoff(tries)).await;
            }
        }
    }
}

enum StreamErr {
    Stop,
    Net(String),
    Disk(std::io::Error),
}

#[allow(clippy::too_many_arguments)]
async fn stream(
    e: &Arc<Engine>,
    id: &str,
    fi: u32,
    mut resp: reqwest::Response,
    file: &Arc<OutFile>,
    mut off: u64,
    want: u64,
    mut skip: u64,
    cancel: &Cancel,
    run: &Cancel,
    written: &mut u64,
) -> Result<(), StreamErr> {
    let mut remaining = want;
    let mut buf: Vec<u8> = Vec::with_capacity(FLUSH);
    while remaining > 0 {
        let next = tokio::select! {
            r = tokio::time::timeout(READ_TIMEOUT, resp.chunk()) => r,
            _ = run.wait() => return Err(StreamErr::Stop),
            _ = cancel.wait() => return Err(StreamErr::Stop),
        };
        let bytes = match next {
            Err(_) => return Err(StreamErr::Net(t!("dj.stalled"))),
            Ok(Err(err)) => return Err(StreamErr::Net(t!("dj.interrupted", error = util::error_chain(&err.without_url())))),
            Ok(Ok(None)) => return Err(StreamErr::Net(t!("dj.closedEarly"))),
            Ok(Ok(Some(b))) => b,
        };
        let mut data = &bytes[..];
        if skip > 0 {
            let n = (skip as usize).min(data.len());
            data = &data[n..];
            skip -= n as u64;
        }
        if data.len() as u64 > remaining {
            data = &data[..remaining as usize];
        }
        if data.is_empty() {
            continue;
        }
        let n = data.len() as u64;
        e.rx_bytes.fetch_add(n, Ordering::Relaxed);
        e.limiter.acquire(n).await;
        buf.extend_from_slice(data);
        remaining -= n;
        if buf.len() >= FLUSH || remaining == 0 {
            let len = buf.len() as u64;
            let data = std::mem::take(&mut buf);
            buf = e.debrid_write(id, fi, file, data, off).await.map_err(StreamErr::Disk)?;
            buf.clear();
            off += len;
            *written += len;
            e.debrid_live(id, len as i64);
            if remaining > 0 && !e.debrid_active(id) {
                return Err(StreamErr::Stop);
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Estado compartido (motor)
// ---------------------------------------------------------------------------

impl Engine {
    /// Lanza el gestor de cada trabajo debrid que deba avanzar (lo llama el muestreador).
    pub fn debrid_schedule(self: &Arc<Self>) {
        let ids: Vec<String> = {
            let mut st = self.st.lock();
            let paused = st.paused;
            // Enviar va de uno en uno: de los que esperan para eso solo se pone en marcha el primero.
            let mut sending: HashSet<String> = HashSet::new();
            st.jobs
                .iter_mut()
                .filter(|j| moves(paused, j))
                .filter_map(|j| {
                    let d = j.debrid.as_mut()?;
                    let turn = d.phase != DebridPhase::Submit || d.resting || sending.insert(d.provider.clone());
                    if d.running || !turn {
                        return None;
                    }
                    d.running = true;
                    Some(j.id.clone())
                })
                .collect()
        };
        for id in ids {
            let e = self.clone();
            crate::rt::spawn(async move { drive(e, id).await });
        }
    }

    /// ¿Es el primero de la cola de los que esperan para enviar su NZB a este servicio?
    fn debrid_first(&self, id: &str, provider: &str) -> bool {
        let st = self.st.lock();
        let waits = |j: &&Job| moves(st.paused, j) && j.debrid.as_ref().is_some_and(|d| d.phase == DebridPhase::Submit && !d.resting && d.provider == provider);
        st.jobs.iter().find(waits).is_some_and(|j| j.id == id)
    }

    /// Espera el turno para enviar un NZB a un servicio. None si entretanto deja de tocarle: en pausa,
    /// quitado de la cola u otro por delante.
    async fn debrid_turn(&self, id: &str, cfg: &DebridConfig, s: &Snap) -> Option<Turn> {
        let gate = self.debrid_gates.lock().entry(cfg.id.clone()).or_default().clone();
        loop {
            if s.cancel.is() || !self.debrid_first(id, &cfg.id) {
                return None;
            }
            match gate.enter(&cfg.kind, &s.label) {
                Ok(()) => return Some(Turn(gate)),
                Err(Some((reason, left))) => {
                    let notice = format!("{} {}", reason, t!("dj.retryIn", secs = left.as_secs().max(1)));
                    self.debrid_mut(id, |_, d| {
                        d.remote_state = t!("dj.willSend", name = s.label);
                        d.notice = Some(notice);
                    });
                }
                Err(None) => {}
            }
            sleep_or_cancel(&s.cancel, Duration::from_millis(500)).await;
        }
    }

    /// Cada cuánto se pregunta por una descarga: con muchas a la vez, menos a menudo, para no pasarse de
    /// las peticiones que admite el servicio.
    fn debrid_every(&self, provider: &str) -> Duration {
        let st = self.st.lock();
        let n = st.jobs.iter().filter(|j| j.debrid.as_ref().is_some_and(|d| d.provider == provider && d.phase == DebridPhase::Remote)).count();
        POLL * (n as u32).div_ceil(10).max(1)
    }

    /// Modifica el estado debrid de un trabajo. None si ya no existe.
    fn debrid_mut<R>(&self, id: &str, f: impl FnOnce(&mut Job, &mut DebridJob) -> R) -> Option<R> {
        let mut st = self.st.lock();
        let j = st.jobs.iter_mut().find(|j| j.id == id)?;
        let mut d = j.debrid.take()?;
        let r = f(j, &mut d);
        j.debrid = Some(d);
        Some(r)
    }

    fn debrid_snap(&self, id: &str) -> Option<Snap> {
        let mut st = self.st.lock();
        let paused = st.paused;
        let j = st.jobs.iter_mut().find(|j| j.id == id)?;
        if !moves(paused, j) {
            return None;
        }
        if j.status == JobStatus::Queued {
            j.status = JobStatus::Downloading;
            if j.started_at.is_none() {
                j.started_at = Some(util::now_secs());
            }
        }
        let d = j.debrid.as_ref()?;
        Some(Snap {
            phase: d.phase,
            provider: d.provider.clone(),
            label: d.label.clone(),
            remote: d.remote(&j.files),
            name: j.name.clone(),
            password: j.password.clone(),
            options: j.options.clone(),
            nzb_path: j.nzb_path.clone(),
            cancel: j.cancel.clone(),
            done: j.done_bytes,
        })
    }

    /// ¿Debe seguir descargándose? (no pausado, no eliminado)
    fn debrid_active(&self, id: &str) -> bool {
        let st = self.st.lock();
        st.jobs.iter().any(|j| j.id == id && j.debrid.is_some() && moves(st.paused, j))
    }

    fn debrid_done(&self, id: &str) -> bool {
        let st = self.st.lock();
        st.jobs.iter().any(|j| j.id == id && j.debrid.is_some() && j.download_done())
    }

    /// El servicio ha terminado: estos son los archivos que hay que bajar. Lo que ya se hubiera bajado de
    /// ellos (si se ha vuelto a enviar a mitad) sigue valiendo. Devuelve lo que sobra en la carpeta temporal.
    fn debrid_ready(&self, id: &str, files: Vec<RemoteFile>, loose: bool) -> Vec<PathBuf> {
        let names = local_names(&files);
        let left = self.debrid_mut(id, |j, d| {
            d.loose = loose;
            d.phase = DebridPhase::Fetch;
            d.remote_percent = 100.0;
            d.remote_speed = 0;
            d.remote_eta = 0;
            d.limbo_since = None;
            d.notice = None;
            d.links.clear();
            let mut old: HashMap<(String, u64), JobFile> = std::mem::take(&mut j.files).into_iter().map(|f| ((f.name.clone(), f.bytes), f)).collect();
            j.files = files
                .into_iter()
                .zip(names)
                .map(|(f, name)| match old.remove(&(name.clone(), f.size)) {
                    Some(mut kept) => {
                        kept.remote = Some(f.id);
                        kept
                    }
                    None => job_file(name, f.size, f.id),
                })
                .collect();
            j.recount();
            j.x.unsynced = (0..j.files.len()).filter(|&i| j.files[i].done_bytes > 0).collect();
            old.into_values()
                .filter(|f| f.handle.is_some() || f.done_bytes > 0)
                .map(|f| {
                    if let Some(h) = &f.handle {
                        h.close();
                    }
                    local_path(&j.work_dir, &f.name)
                })
                .collect()
        });
        self.dirty.store(true, Ordering::Relaxed);
        left.unwrap_or_default()
    }

    /// Vuelve a trocear un archivo del que el servicio no había dicho el tamaño.
    fn debrid_resize(&self, id: &str, fi: u32, size: u64) {
        let mut st = self.st.lock();
        let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) else { return };
        let Some(f) = j.files.get_mut(fi as usize).filter(|f| f.bytes == 0) else { return };
        f.bytes = size;
        f.handle = None;
        f.segments = chunk_segments(size);
        let n = f.segments.len() as u32;
        // El único trozo que tenía sigue contando como pendiente.
        f.remaining = n;
        j.remaining += n - 1;
        j.total_bytes += size;
        j.fresh.extend((0..n).map(|i| (fi, i)));
    }

    fn debrid_take(&self, id: &str) -> Option<ChunkTask> {
        let mut guard = self.st.lock();
        let st = &mut *guard;
        let paused = st.paused;
        let j = st.jobs.iter_mut().find(|j| j.id == id)?;
        if !moves(paused, j) || j.debrid.as_ref()?.phase != DebridPhase::Fetch {
            return None;
        }
        loop {
            let (fi, si) = match j.retry.pop() {
                Some(x) => x,
                None => j.fresh.pop_front()?,
            };
            let f = &mut j.files[fi as usize];
            let Some(remote) = f.remote.clone() else { continue };
            let seg = &mut f.segments[si as usize];
            if seg.state != SegState::Pending || f.held {
                continue;
            }
            seg.state = SegState::Active;
            return Some(ChunkTask {
                fi,
                ci: si,
                offset: si as u64 * CHUNK,
                len: seg.bytes,
                size: f.bytes,
                remote,
                name: f.name.clone(),
            });
        }
    }

    fn debrid_live(&self, id: &str, delta: i64) {
        let mut st = self.st.lock();
        if let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) {
            j.live_bytes = j.live_bytes.saturating_add_signed(delta);
        }
    }

    fn debrid_chunk_done(&self, id: &str, t: &ChunkTask, written: u64) {
        let mut st = self.st.lock();
        let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) else { return };
        j.live_bytes = j.live_bytes.saturating_sub(written);
        let Some(seg) = j.files.get_mut(t.fi as usize).and_then(|f| f.segments.get_mut(t.ci as usize)) else { return };
        if seg.state != SegState::Active {
            return;
        }
        seg.state = SegState::Done;
        let bytes = seg.bytes;
        j.seg_done(t.fi as usize, bytes);
        if let Some(d) = &mut j.debrid {
            d.rechecks = 0;
        }
        drop(st);
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn debrid_chunk_back(&self, id: &str, t: &ChunkTask, written: u64) {
        let mut st = self.st.lock();
        let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) else { return };
        j.live_bytes = j.live_bytes.saturating_sub(written);
        let Some(seg) = j.files.get_mut(t.fi as usize).and_then(|f| f.segments.get_mut(t.ci as usize)) else { return };
        if seg.state == SegState::Active {
            seg.state = SegState::Pending;
            j.retry.push((t.fi, t.ci));
        }
    }

    /// Archivo local en el que escribir (se abre en la primera escritura). None si el trabajo ya no existe.
    fn debrid_file(&self, id: &str, fi: u32) -> Option<Arc<OutFile>> {
        let mut st = self.st.lock();
        let j = st.jobs.iter_mut().find(|j| j.id == id)?;
        let f = j.files.get_mut(fi as usize)?;
        let path = local_path(&j.work_dir, &f.name);
        Some(f.handle.get_or_insert_with(|| OutFile::new(path, None, f.bytes, f.done_bytes > 0)).clone())
    }

    /// Escribe en el disco sin bloquear las demás tareas. Devuelve el búfer.
    async fn debrid_write(&self, id: &str, fi: u32, file: &Arc<OutFile>, data: Vec<u8>, at: u64) -> std::io::Result<Vec<u8>> {
        let f = file.clone();
        let back = tokio::task::spawn_blocking(move || f.write(&data, at).map(|_| data)).await;
        // Lo que constaba como descargado de este archivo ya no estaba: hay que pedirlo otra vez.
        if file.was_lost() {
            self.file_lost(id, fi as usize);
        }
        back.map_err(|_| std::io::Error::other(t!("dj.writeInterrupted")))?
    }

    /// Enlace de descarga de un archivo (se reutiliza mientras no caduque).
    async fn debrid_link(&self, id: &str, cfg: &DebridConfig, t: &ChunkTask, force: bool) -> Result<String, DebridError> {
        let cached = |e: &Engine| -> Result<Option<String>, String> {
            let st = e.st.lock();
            let d = st.jobs.iter().find(|j| j.id == id).and_then(|j| j.debrid.as_ref()).ok_or_else(String::new)?;
            if force {
                return Ok(None);
            }
            Ok(d.links.get(&t.fi).filter(|(_, at)| at.elapsed() < LINK_TTL).map(|(u, _)| u.clone()))
        };
        let stopped = || DebridError::new(ErrKind::Transient, t!("dj.notQueued"));
        // Varias conexiones empiezan a la vez con el mismo archivo: una sola petición de enlace.
        let _lock = self.debrid_links.lock().await;
        if let Some(u) = cached(self).map_err(|_| stopped())? {
            return Ok(u);
        }
        let remote_id = {
            let st = self.st.lock();
            st.jobs.iter().find(|j| j.id == id).and_then(|j| j.debrid.as_ref()).map(|d| d.remote_id.clone()).ok_or_else(stopped)?
        };
        let url = debrid::file_link(cfg, &remote_id, &t.remote).await?;
        self.debrid_mut(id, |_, d| {
            d.links.insert(t.fi, (url.clone(), Instant::now()));
        });
        Ok(url)
    }

    /// Todos los archivos están en el PC: se post-procesa. Del servicio se borra cuando esté entregado.
    fn debrid_finish(self: &Arc<Self>, id: &str, s: &Snap) {
        let ok = self.debrid_mut(id, |j, d| {
            j.status = JobStatus::Verifying;
            j.post = Some(PostInfo { stage: "waiting".into(), ..Default::default() });
            d.remote_state = t!("dj.downloadedFrom", name = s.label);
            d.notice = None;
            for f in j.files.iter_mut() {
                f.handle = None;
            }
        });
        if ok.is_none() {
            return;
        }
        linfo!("{}", t!("log.dj.downloaded", name = s.name, provider = s.label));
        self.save_queue();
        self.start_pp(id.to_string());
    }

    fn debrid_write_error(&self, id: &str, err: std::io::Error) {
        if crate::disk::is_full(&err) {
            return self.disk_full();
        }
        self.debrid_hold(id, t!("err.diskWrite", error = err));
    }

    /// Deja el trabajo en pausa con un error que tiene que arreglar el usuario.
    fn debrid_hold(&self, id: &str, msg: String) {
        lerror!("{}", msg);
        {
            let mut st = self.st.lock();
            if let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) {
                if j.status.is_download() {
                    j.status = JobStatus::Paused;
                    j.error = Some(msg.clone());
                }
            }
        }
        self.dirty.store(true, Ordering::Relaxed);
        self.toast("error", msg);
    }

    /// Quita del servicio la descarga de un trabajo que ya no está en la cola, si se ha elegido así.
    pub fn debrid_forget(&self, job: &Job) {
        let Some(d) = &job.debrid else { return };
        let r = d.remote(&job.files);
        if d.phase == DebridPhase::Submit && !r.folder.is_empty() && !self.settings.read().debrid_delete_after {
            // No se llegó a enviar: la carpeta que se había creado está vacía.
            return self.debrid_remove(&job.name, &d.provider, r);
        }
        self.debrid_discard(&job.name, &d.provider, r);
    }

    fn debrid_discard(&self, name: &str, provider: &str, r: Remote) {
        if self.settings.read().debrid_delete_after && r != Remote::default() && !self.debrid_shared("", provider, &r) {
            self.debrid_remove(name, provider, r);
        }
    }

    fn debrid_remove(&self, name: &str, provider: &str, r: Remote) {
        let Some(cfg) = self.settings.read().debrid.iter().find(|c| c.id == provider).cloned() else { return };
        let name = name.to_string();
        crate::rt::spawn(async move {
            if let Err(err) = debrid::remove(&cfg, &r).await {
                lwarn!("{}", t!("log.dj.removeFailed", name = name, provider = cfg.label(), error = err));
            }
        });
    }

    /// ¿Hay en la cola otro trabajo (que no sea `id`) con esta misma descarga? El mismo NZB añadido dos
    /// veces es una sola descarga en el servicio.
    fn debrid_shared(&self, id: &str, provider: &str, r: &Remote) -> bool {
        let same = |a: &str, b: &str| !a.is_empty() && a == b;
        self.st.lock().jobs.iter().any(|j| {
            j.id != id && j.debrid.as_ref().is_some_and(|d| d.provider == provider && (same(&d.remote_id, &r.id) || same(&d.remote_hash, &r.hash)))
        })
    }

    /// Otro método con el que seguir si el servicio de este trabajo no puede con él.
    fn debrid_other(&self, id: &str) -> Option<Other> {
        let s = self.settings.read().clone();
        let st = self.st.lock();
        let d = st.jobs.iter().find(|j| j.id == id)?.debrid.as_ref()?;
        let next = || s.debrid.iter().find(|p| p.usable() && p.id != d.provider && !d.tried.contains(&p.id)).cloned();
        match if d.auto { next() } else { None } {
            Some(p) => Some(Other::Service(p)),
            None if s.debrid_fallback_nntp && has_nntp(&s) => Some(Other::Nntp),
            None => None,
        }
    }

    /// ¿Se deja este servicio, que lleva `down` fallando? Sin otro método se le da mucho más tiempo, y sin
    /// conexión, todo el que haga falta: si tampoco se llega al otro, no es culpa del servicio.
    async fn debrid_gives_up(&self, id: &str, err: &DebridError, down: Duration) -> bool {
        if down < PATIENCE {
            return false;
        }
        match self.debrid_other(id) {
            Some(o) if err.offline() => self.debrid_reachable(&o).await,
            Some(_) => true,
            None => !err.offline() && down >= LAST_RESORT,
        }
    }

    async fn debrid_reachable(&self, other: &Other) -> bool {
        let hosts: Vec<(String, u16)> = match other {
            Other::Service(cfg) => return debrid::reachable(cfg).await,
            Other::Nntp => self.settings.read().servers.iter().filter(|s| s.enabled).map(|s| (s.host.trim().to_string(), s.port)).collect(),
        };
        for (host, port) in hosts {
            let conn = tokio::net::TcpStream::connect((host.as_str(), port));
            if matches!(tokio::time::timeout(Duration::from_secs(10), conn).await, Ok(Ok(_))) {
                return true;
            }
        }
        false
    }

    /// Vacía la carpeta temporal antes de volver a empezar con otro método.
    async fn debrid_clear_work(&self, id: &str) {
        let dir = {
            let mut st = self.st.lock();
            let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) else { return };
            for f in j.files.iter_mut() {
                f.handle = None;
            }
            j.work_dir.clone()
        };
        let _ = tokio::task::spawn_blocking(move || util::remove_dir_retry(&dir)).await;
    }

    /// El servicio no puede con este NZB: se prueba el siguiente servicio, NNTP o se da por fallido.
    pub async fn debrid_failed(self: &Arc<Self>, id: &str, msg: String) {
        let then = self.debrid_other(id);
        let found = self.debrid_mut(id, |j, d| {
            if !d.tried.contains(&d.provider) {
                d.tried.push(d.provider.clone());
            }
            (d.label.clone(), d.provider.clone(), d.remote(&j.files), d.tried.clone(), d.estimate, j.name.clone())
        });
        let Some((label, provider, remote, tried, estimate, name)) = found else { return };
        let msg = with_label(&msg, &label);
        // Lo que quede en el servicio ya no sirve (si falla del todo, se quita al sacarlo de la cola).
        if then.is_some() && self.settings.read().debrid_delete_after && remote != Remote::default() && !self.debrid_shared(id, &provider, &remote) {
            self.debrid_remove(&name, &provider, remote);
        }
        match then {
            None => self.fail_job(id, Failure::new("download", msg)),
            Some(Other::Service(p)) => {
                lwarn!("{}", t!("log.dj.tryNext", name = name, error = msg.trim_end_matches('.'), provider = p.label()));
                self.debrid_clear_work(id).await;
                let notice = format!("{}. {}", msg.trim_end_matches('.'), t!("dj.tryingNext", name = p.label()));
                self.debrid_mut(id, |j, d| {
                    // `running` lo libera el gestor actual al salir (evita dos gestores a la vez).
                    let running = d.running;
                    *d = DebridJob::new(&p, true, estimate);
                    d.running = running;
                    d.tried = tried;
                    j.files.clear();
                    j.warning = Some(notice);
                    j.status = JobStatus::Queued;
                });
                if let Some(j) = self.st.lock().jobs.iter_mut().find(|j| j.id == id) {
                    j.recount();
                }
                self.save_queue();
            }
            Some(Other::Nntp) => {
                lwarn!("{}", t!("log.dj.fallbackNntp", name = name, error = msg.trim_end_matches('.')));
                self.debrid_to_nntp(id, msg).await
            }
        }
    }

    /// Convierte el trabajo en una descarga NNTP normal a partir del NZB guardado.
    async fn debrid_to_nntp(self: &Arc<Self>, id: &str, msg: String) {
        let nzb_path = {
            let st = self.st.lock();
            let Some(j) = st.jobs.iter().find(|j| j.id == id) else { return };
            j.nzb_path.clone()
        };
        let parsed = tokio::fs::read(&nzb_path).await.map_err(|e| e.to_string()).and_then(|raw| nzb::parse(&raw));
        let nzb = match parsed {
            Ok(n) => n,
            Err(err) => {
                self.fail_job(id, Failure::new("download", format!("{} {}", msg, t!("dj.nntpAlsoFailed", error = err))));
                return;
            }
        };
        self.debrid_clear_work(id).await;
        let empty = {
            let mut st = self.st.lock();
            let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) else { return };
            let fresh = Job::build(
                j.id.clone(),
                j.name.clone(),
                j.nzb_path.clone(),
                j.dest_dir.clone(),
                j.work_dir.clone(),
                j.password.clone(),
                j.options.clone(),
                &nzb,
            );
            j.files = fresh.files;
            j.debrid = None;
            j.warning = Some(format!("{}. {}", msg.trim_end_matches('.'), t!("dj.viaNntp")));
            if j.status.is_download() {
                j.status = JobStatus::Queued;
            }
            j.recount();
            j.download_done() && j.status.is_download()
        };
        self.save_queue();
        self.work.notify_waiters();
        if empty {
            self.start_pp(id.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks() {
        assert_eq!(chunk_segments(0).len(), 1);
        assert_eq!(chunk_segments(0)[0].bytes, 0);
        assert_eq!(chunk_segments(CHUNK).len(), 1);
        let s = chunk_segments(CHUNK * 2 + 5);
        assert_eq!(s.iter().map(|x| x.bytes).collect::<Vec<_>>(), vec![CHUNK, CHUNK, 5]);
    }

    #[test]
    fn names() {
        let f = |p: &str| RemoteFile { id: "1".into(), path: p.into(), size: 1 };
        let n = local_names(&[f("a.mkv"), f("A.mkv"), f("Subs/b:c.srt")]);
        assert_eq!(n, vec!["a.mkv", "A.mkv (2)", "Subs/b_c.srt"]);
        assert_eq!(local_path(Path::new("w"), "Subs/b.srt"), Path::new("w").join("Subs").join("b.srt"));
    }

    #[test]
    fn routes() {
        let tb = DebridConfig { id: "tb".into(), kind: "torbox".into(), api_key: "k".into(), ..Default::default() };
        let pm = DebridConfig { id: "pm".into(), kind: "premiumize".into(), api_key: "k".into(), ..Default::default() };
        let mut s = Settings { debrid: vec![tb, pm], ..Default::default() };
        // Sin servidores NNTP se usa el servicio debrid aunque el método por defecto sea NNTP.
        assert_eq!(resolve(&s, None).map(|(c, _)| c.id), Some("tb".into()));
        s.servers.push(crate::config::ServerConfig { host: "news.example".into(), ..Default::default() });
        assert!(resolve(&s, None).is_none());
        assert_eq!(resolve(&s, Some("pm")).map(|(c, a)| (c.id, a)), Some(("pm".into(), false)));
        assert_eq!(resolve(&s, Some("debrid")).map(|(c, a)| (c.id, a)), Some(("tb".into(), true)));
        s.download_via = "debrid".into();
        assert_eq!(resolve(&s, None).map(|(c, _)| c.id), Some("tb".into()));
        assert!(resolve(&s, Some("nntp")).is_none());
        // Un servidor NNTP concreto nunca pasa a debrid, aunque ese sea el método por defecto.
        assert!(resolve(&s, Some("nntp:s1")).is_none());
        s.servers[0].id = "s1".into();
        s.servers[0].name = "Principal".into();
        assert_eq!(crate::engine::pinned_server(&s, Some("nntp:s1")), Some(("s1".into(), "Principal".into())));
        assert_eq!(crate::engine::pinned_server(&s, Some("nntp:otro")), None);
        assert_eq!(crate::engine::pinned_server(&s, Some("s1")).map(|x| x.0).as_deref(), Some("s1"));
        assert_eq!(crate::engine::pinned_server(&s, Some("nntp")), None);
        s.servers[0].enabled = false;
        assert_eq!(crate::engine::pinned_server(&s, Some("nntp:s1")), None);
        s.servers[0].enabled = true;
        s.debrid[0].enabled = false;
        assert_eq!(resolve(&s, None).map(|(c, _)| c.id), Some("pm".into()));
        assert_eq!(resolve(&s, Some("tb")).map(|(c, _)| c.id), Some("pm".into()));
        s.debrid[1].api_key.clear();
        assert!(resolve(&s, None).is_none());
    }

    #[test]
    fn only_what_was_asked_for_is_written() {
        use reqwest::header::{HeaderMap, HeaderValue, CONTENT_RANGE, CONTENT_TYPE};
        let t = ChunkTask { fi: 0, ci: 1, offset: 100, len: 50, size: 1000, remote: String::new(), name: "a.mkv".into() };
        let range = |v: &'static str| {
            let mut h = HeaderMap::new();
            h.insert(CONTENT_RANGE, HeaderValue::from_static(v));
            h
        };
        assert_eq!(check_body(&range("bytes 100-149/1000"), true, Some(50), &t, 100), Body::Good { skip: 0 });
        assert_eq!(check_body(&range("bytes 100-149/*"), true, Some(50), &t, 100), Body::Good { skip: 0 });
        assert_eq!(check_body(&range("bytes 0-49/1000"), true, Some(50), &t, 100), Body::Wrong);
        assert_eq!(check_body(&range("bytes 100-149/900"), true, Some(50), &t, 100), Body::OtherSize(900));
        // Sin la cabecera solo se fía si ocupa lo pedido.
        assert_eq!(check_body(&HeaderMap::new(), true, Some(50), &t, 100), Body::Good { skip: 0 });
        assert_eq!(check_body(&HeaderMap::new(), true, Some(1000), &t, 100), Body::Wrong);
        // Un servidor sin rangos manda el archivo entero.
        assert_eq!(check_body(&HeaderMap::new(), false, Some(1000), &t, 100), Body::Good { skip: 100 });
        assert_eq!(check_body(&HeaderMap::new(), false, Some(312), &t, 100), Body::OtherSize(312));
        let mut page = HeaderMap::new();
        page.insert(CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
        assert_eq!(check_body(&page, false, Some(1000), &t, 100), Body::Wrong);
    }

    #[test]
    fn everyone_waits_when_the_service_asks_for_it() {
        let g = Gate::default();
        assert_eq!(g.enter("torbox", "TorBox"), Ok(()));
        // Va uno a la vez.
        assert_eq!(g.enter("torbox", "TorBox"), Err(None));
        g.0.lock().busy = false;
        let busy = DebridError { after: Some(Duration::from_secs(90)), ..DebridError::new(ErrKind::Busy, "espera") };
        g.sent(&Err(busy.clone()));
        let Err(Some((why, left))) = g.enter("torbox", "TorBox") else { panic!("debería esperar") };
        assert_eq!(why, "espera");
        assert!(left.as_secs() >= 88 && left.as_secs() <= 90, "{left:?}");
        // Si no dice cuánto, cada vez más.
        for want in [120, 240, 480, 900, 900] {
            g.sent(&Err(DebridError::new(ErrKind::Busy, "espera")));
            let left = g.0.lock().until.unwrap() - Instant::now();
            assert!(left.as_secs() + 2 >= want && left.as_secs() <= want, "{left:?} {want}");
        }
        g.sent(&Ok(Submitted::default()));
        g.0.lock().until = None;
        assert_eq!(g.enter("torbox", "TorBox"), Ok(()));
        g.0.lock().busy = false;
        // Sin conexión no cuenta como envío, y a los 60 en una hora TorBox deja de aceptar.
        let n = g.0.lock().sent.len();
        g.sent(&Err(DebridError::new(ErrKind::Transient, "sin red").with_code("NET")));
        assert_eq!(g.0.lock().sent.len(), n);
        while g.0.lock().sent.len() < 55 {
            g.sent(&Ok(Submitted::default()));
        }
        assert!(matches!(g.enter("torbox", "TorBox"), Err(Some(_))));
        assert_eq!(g.enter("premiumize", "Premiumize"), Ok(()));
    }

    #[test]
    fn pp() {
        let mut o = JobOptions::default();
        assert_eq!(pp_mode(&o), -1);
        o.delete_archives = false;
        assert_eq!(pp_mode(&o), 2);
        o.extract = false;
        assert_eq!(pp_mode(&o), 1);
        o.par2 = false;
        assert_eq!(pp_mode(&o), 0);
    }
}
