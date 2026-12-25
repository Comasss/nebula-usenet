// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

use crate::config::{write_atomic, AppPaths, ServerConfig, Settings};
use crate::debrid_job::{DebridJob, DebridPhase, DebridView, SavedDebrid};
use crate::conns::{unless_stopped, Gate, Rejection};
use crate::disk::OutFile;
use crate::nntp::{NntpConn, NntpError};
use crate::nzb::{self, Nzb};
use crate::par2::SetId;
use crate::postproc::{Damage, Delivered, Failure, Moving};
use crate::stats::{self, IndexerEvent, ServerUse, StatRecord};
use crate::util::{self, Speedo};
use crate::yenc::YencDecoder;
use crate::{lerror, linfo, lwarn};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use crate::bus::{self, Event};
use crate::platform::Platform;
use tokio::sync::{Notify, Semaphore};

// ---------------------------------------------------------------------------
// Modelo
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub enum JobStatus {
    Queued,
    Downloading,
    Paused,
    Verifying,
    Repairing,
    Extracting,
    Moving,
    Completed,
    Failed,
}

impl JobStatus {
    pub fn is_pp(self) -> bool {
        matches!(self, JobStatus::Verifying | JobStatus::Repairing | JobStatus::Extracting | JobStatus::Moving)
    }
    pub fn is_download(self) -> bool {
        matches!(self, JobStatus::Queued | JobStatus::Downloading)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SegState {
    Pending,
    Active,
    Done,
    Failed,
}

pub struct Segment {
    pub bytes: u64,
    pub message_id: String,
    pub state: SegState,
    pub tried: u64,
    pub attempts: u32,
}

pub struct JobFile {
    /// Cómo se llama en la carpeta temporal.
    pub name: String,
    /// Cómo lo llama el NZB: es lo que tienen en común los volúmenes de un mismo juego PAR2.
    pub subject: String,
    pub bytes: u64,
    pub segments: Vec<Segment>,
    pub done_bytes: u64,
    pub failed_bytes: u64,
    pub failed_segs: u32,
    pub remaining: u32,
    pub held: bool,
    pub is_par2: bool,
    /// Volumen de recuperación PAR2 (queda en reserva hasta que la reparación lo pida).
    pub is_vol: bool,
    /// Bloques de recuperación según el nombre; 0 si el nombre no lo dice (ofuscado).
    pub vol_blocks: u32,
    pub complete: bool,
    pub yenc_name: Option<String>,
    pub handle: Option<Arc<OutFile>>,
    /// Id del archivo en el servicio debrid (descargas debrid).
    pub remote: Option<String>,
    /// Artículos descargados que se sabe que están en el disco, como se guardan en la cola.
    pub synced: String,
}

impl JobFile {
    fn done_bits(&self) -> String {
        bits_to_hex(self.segments.iter().map(|s| s.state == SegState::Done))
    }
}

#[derive(Clone, Serialize, Deserialize, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct JobOptions {
    pub par2: bool,
    pub extract: bool,
    pub delete_archives: bool,
    pub delete_par2: bool,
    pub create_folder: bool,
}

impl Default for JobOptions {
    fn default() -> Self {
        Self { par2: true, extract: true, delete_archives: true, delete_par2: true, create_folder: true }
    }
}

#[derive(Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PostInfo {
    pub stage: String,
    pub percent: f64,
    pub speed: u64,
    pub detail: String,
}

#[derive(Default)]
pub struct Cancel {
    flag: AtomicBool,
    notify: Notify,
}

impl Cancel {
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
    pub fn is(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
    pub async fn wait(&self) {
        let fut = self.notify.notified();
        if self.is() {
            return;
        }
        fut.await;
    }
}

pub struct Job {
    pub id: String,
    pub name: String,
    pub nzb_path: PathBuf,
    pub dest_dir: PathBuf,
    pub work_dir: PathBuf,
    pub password: Option<String>,
    pub options: JobOptions,
    pub files: Vec<JobFile>,
    pub status: JobStatus,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub failed_bytes: u64,
    pub failed_segs: u32,
    pub remaining: u32,
    pub fresh: VecDeque<(u32, u32)>,
    pub retry: Vec<(u32, u32)>,
    pub added_at: u64,
    pub started_at: Option<u64>,
    pub error: Option<String>,
    pub warning: Option<String>,
    pub post: Option<PostInfo>,
    pub speed: u64,
    pub speedo: Speedo,
    pub cancel: Arc<Cancel>,
    pub pp_only: bool,
    /// Descarga a través de un servicio debrid en lugar de NNTP.
    pub debrid: Option<DebridJob>,
    /// Bytes recibidos de fragmentos debrid aún incompletos.
    pub live_bytes: u64,
    /// Registro de estadísticas al que cuenta (el del primer intento si es un reintento).
    pub stats_id: String,
    /// Artículos servidos por cada servidor NNTP en este trabajo.
    pub server_use: Vec<ServerUse>,
    /// Indexador del que se obtuvo el NZB.
    pub indexer: Option<String>,
    /// Servidor NNTP elegido para este trabajo (id); sin él se usan todos por prioridad.
    pub server: Option<String>,
    /// Nombre de ese servidor (para el historial).
    pub server_name: Option<String>,
    /// Categoría (`*` = Default).
    pub category: String,
    /// Prioridad: -1 baja, 0 normal, 1 alta, 2 forzar (descarga aunque la cola esté en pausa).
    pub priority: i32,
    /// Precomprobación, huella y extracción directa.
    pub x: JobExt,
}

#[derive(Default)]
pub struct JobExt {
    /// Precomprobación STAT en curso: aún no se descarga nada de este trabajo.
    pub checking: bool,
    pub check: VecDeque<(u32, u32)>,
    pub check_retry: Vec<(u32, u32)>,
    pub check_total: u32,
    pub check_done: u32,
    /// Huella del NZB para reconocer descargas repetidas.
    pub fingerprint: String,
    /// Archivos comprimidos ya extraídos mientras se descargaba (su primer volumen).
    pub unpacked: Vec<String>,
    /// Hay una extracción directa en marcha.
    pub unpacking: bool,
    /// Archivos comprimidos ya intentados, bien o mal.
    pub unpack_tried: Vec<String>,
    /// Juegos PAR2 ya verificados o reparados.
    pub verified: Vec<SetId>,
    /// Juegos ya verificados para los que se han bajado los bloques que faltaban: al volver se reparan
    /// directamente (`par2 r` verifica de todas formas) en vez de leerlo todo una vez más con `par2 v`.
    pub repair_next: Vec<SetId>,
    /// par2 ya ha podido cambiar nombres en la carpeta temporal.
    pub touched: bool,
    /// Ya se han vuelto a bajar una vez los archivos que habían desaparecido de la carpeta temporal.
    pub redone: bool,
    /// Archivos que se están cerrando (y quizá cambiando de nombre). Hasta que no acaban, no se empieza
    /// con el post-procesado.
    pub closing: u32,
    /// Archivos escritos desde la última vez que se guardó la cola.
    pub unsynced: HashSet<usize>,
    /// La entrega al destino ya ha empezado.
    pub moving: Option<Moving>,
    /// Entregar lo que se pueda de una descarga dañada.
    pub salvage: bool,
}

/// Lo que queda por hacer con un archivo cuyo último artículo acaba de llegar.
struct Closing {
    fi: usize,
    out: Option<Arc<OutFile>>,
    /// Cambio de nombre pendiente (de, a).
    rename: Option<(PathBuf, String)>,
}

impl Job {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build(
        id: String,
        name: String,
        nzb_path: PathBuf,
        dest_dir: PathBuf,
        work_dir: PathBuf,
        password: Option<String>,
        options: JobOptions,
        nzb: &Nzb,
    ) -> Job {
        let has_main_par2 = nzb.files.iter().any(|f| f.is_par2() && !f.is_recovery_vol());
        // Sin verificación PAR2 no se descarga ningún .par2; con ella, solo el índice y
        // los volúmenes de recuperación quedan en reserva hasta que hagan falta.
        let use_par2 = options.par2;
        let mut files: Vec<JobFile> = nzb
            .files
            .iter()
            .map(|f| {
                let vb = f.vol_blocks().unwrap_or(0);
                let is_vol = f.is_recovery_vol();
                let held = is_vol || (!use_par2 && f.is_par2());
                JobFile {
                    name: f.filename.clone(),
                    subject: f.filename.clone(),
                    bytes: f.bytes,
                    segments: f
                        .segments
                        .iter()
                        .map(|s| Segment {
                            bytes: s.bytes,
                            message_id: s.message_id.clone(),
                            state: SegState::Pending,
                            tried: 0,
                            attempts: 0,
                        })
                        .collect(),
                    done_bytes: 0,
                    failed_bytes: 0,
                    failed_segs: 0,
                    remaining: f.segments.len() as u32,
                    held,
                    is_par2: f.is_par2(),
                    is_vol,
                    vol_blocks: vb,
                    complete: false,
                    yenc_name: None,
                    handle: None,
                    remote: None,
                    synced: String::new(),
                }
            })
            .collect();
        // Sin par2 principal: se usa el volumen más pequeño como índice. Con varios juegos, el de cada uno.
        if use_par2 {
            let with_index: HashSet<String> = files.iter().filter(|f| f.is_par2 && !f.is_vol).map(|f| nzb::par2_base(&f.subject)).collect();
            for i in smallest_vols(&files, |f| !with_index.contains(&nzb::par2_base(&f.subject)), !has_main_par2) {
                files[i].held = false;
            }
        }
        let mut job = Job {
            stats_id: id.clone(),
            server_use: Vec::new(),
            indexer: None,
            server: None,
            server_name: None,
            category: crate::categories::default_name(),
            priority: crate::categories::PRIO_NORMAL,
            id,
            name,
            nzb_path,
            dest_dir,
            work_dir,
            password,
            options,
            files,
            status: JobStatus::Queued,
            total_bytes: 0,
            done_bytes: 0,
            failed_bytes: 0,
            failed_segs: 0,
            remaining: 0,
            fresh: VecDeque::new(),
            retry: Vec::new(),
            added_at: util::now_secs(),
            started_at: None,
            error: None,
            warning: None,
            post: None,
            speed: 0,
            speedo: Speedo::default(),
            cancel: Arc::new(Cancel::default()),
            pp_only: false,
            debrid: None,
            live_bytes: 0,
            x: JobExt::default(),
        };
        job.recount();
        job
    }

    /// Trabajo que descargará un servicio debrid. Los archivos se conocen cuando el servicio termina.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_debrid(
        id: String,
        name: String,
        nzb_path: PathBuf,
        dest_dir: PathBuf,
        work_dir: PathBuf,
        password: Option<String>,
        options: JobOptions,
        debrid: DebridJob,
    ) -> Job {
        let mut job = Job {
            stats_id: id.clone(),
            server_use: Vec::new(),
            indexer: None,
            server: None,
            server_name: None,
            category: crate::categories::default_name(),
            priority: crate::categories::PRIO_NORMAL,
            id,
            name,
            nzb_path,
            dest_dir,
            work_dir,
            password,
            options,
            files: Vec::new(),
            status: JobStatus::Queued,
            total_bytes: 0,
            done_bytes: 0,
            failed_bytes: 0,
            failed_segs: 0,
            remaining: 0,
            fresh: VecDeque::new(),
            retry: Vec::new(),
            added_at: util::now_secs(),
            started_at: None,
            error: None,
            warning: None,
            post: None,
            speed: 0,
            speedo: Speedo::default(),
            cancel: Arc::new(Cancel::default()),
            pp_only: false,
            debrid: Some(debrid),
            live_bytes: 0,
            x: JobExt::default(),
        };
        job.recount();
        job
    }

    fn pp_only_job(e: &HistoryEntry, password: Option<String>) -> Job {
        Job {
            id: util::new_id(),
            name: e.name.clone(),
            nzb_path: PathBuf::from(&e.nzb_path),
            dest_dir: PathBuf::from(&e.dest_dir),
            work_dir: PathBuf::from(&e.work_dir),
            password,
            options: e.options.clone(),
            files: Vec::new(),
            status: JobStatus::Extracting,
            total_bytes: e.size,
            done_bytes: e.size,
            failed_bytes: 0,
            failed_segs: 0,
            remaining: 0,
            fresh: VecDeque::new(),
            retry: Vec::new(),
            added_at: e.added_at,
            started_at: Some(util::now_secs()),
            error: None,
            warning: None,
            post: Some(PostInfo { stage: "waiting".into(), ..Default::default() }),
            speed: 0,
            speedo: Speedo::default(),
            cancel: Arc::new(Cancel::default()),
            pp_only: true,
            debrid: None,
            live_bytes: 0,
            x: JobExt::default(),
            stats_id: e.stats_id.clone().unwrap_or_else(|| e.id.clone()),
            server_use: Vec::new(),
            indexer: e.indexer.clone(),
            server: None,
            server_name: None,
            category: e.category.clone(),
            priority: crate::categories::PRIO_NORMAL,
        }
    }

    /// Vuelve a intentar los artículos que se daban por perdidos.
    fn revive_failed(&mut self) {
        for (fi, f) in self.files.iter_mut().enumerate().filter(|(_, f)| f.failed_segs > 0) {
            for (si, s) in f.segments.iter_mut().enumerate().filter(|(_, s)| s.state == SegState::Failed) {
                s.state = SegState::Pending;
                s.attempts = 0;
                f.failed_bytes -= s.bytes;
                f.failed_segs -= 1;
                f.remaining += 1;
                f.complete = false;
                if !f.held {
                    self.failed_bytes -= s.bytes;
                    self.failed_segs -= 1;
                    self.remaining += 1;
                    self.retry.push((fi as u32, si as u32));
                }
            }
        }
    }

    /// Pone en la cola un archivo que estaba en reserva.
    fn release(&mut self, fi: usize) {
        let f = &mut self.files[fi];
        f.held = false;
        self.total_bytes += f.bytes;
        self.remaining += f.remaining;
        for (si, s) in f.segments.iter().enumerate() {
            if s.state == SegState::Pending {
                self.fresh.push_back((fi as u32, si as u32));
            }
        }
    }

    /// Vuelve a pedir lo que ya constaba como descargado de un archivo, porque ya no está en el disco.
    fn redo_file(&mut self, fi: usize) {
        let f = &mut self.files[fi];
        f.synced.clear();
        for s in f.segments.iter_mut().filter(|s| matches!(s.state, SegState::Done | SegState::Failed)) {
            s.state = SegState::Pending;
            s.tried = 0;
            s.attempts = 0;
        }
    }

    /// Recalcula contadores y la cola de segmentos a partir del estado de cada segmento.
    pub(crate) fn recount(&mut self) {
        self.live_bytes = 0;
        self.total_bytes = 0;
        self.done_bytes = 0;
        self.failed_bytes = 0;
        self.failed_segs = 0;
        self.remaining = 0;
        self.fresh.clear();
        self.retry.clear();
        for (fi, f) in self.files.iter_mut().enumerate() {
            f.done_bytes = 0;
            f.failed_bytes = 0;
            f.failed_segs = 0;
            f.remaining = 0;
            for (si, s) in f.segments.iter_mut().enumerate() {
                match s.state {
                    SegState::Done => f.done_bytes += s.bytes,
                    SegState::Failed => {
                        f.failed_bytes += s.bytes;
                        f.failed_segs += 1;
                    }
                    SegState::Pending | SegState::Active => {
                        s.state = SegState::Pending;
                        f.remaining += 1;
                        if !f.held {
                            self.fresh.push_back((fi as u32, si as u32));
                        }
                    }
                }
            }
            f.complete = f.remaining == 0;
            if !f.held {
                self.total_bytes += f.bytes;
                self.done_bytes += f.done_bytes;
                self.failed_bytes += f.failed_bytes;
                self.failed_segs += f.failed_segs;
                self.remaining += f.remaining;
            }
        }
        if self.files.is_empty() {
            if let Some(d) = &self.debrid {
                self.total_bytes = d.estimate;
            }
        }
    }

    /// Ya no queda nada por descargar (en debrid, solo cuando los archivos del servicio están en el PC).
    pub(crate) fn download_done(&self) -> bool {
        self.remaining == 0 && self.x.closing == 0 && self.debrid.as_ref().map_or(true, |d| d.phase == DebridPhase::Fetch && !self.files.is_empty())
    }

    fn take(&mut self, fi: u32, si: u32) -> Task {
        let seg = &mut self.files[fi as usize].segments[si as usize];
        seg.state = SegState::Active;
        if self.status == JobStatus::Queued {
            self.status = JobStatus::Downloading;
            if self.started_at.is_none() {
                self.started_at = Some(util::now_secs());
            }
        }
        Task {
            job_id: self.id.clone(),
            file: fi,
            seg: si,
            message_id: seg.message_id.clone(),
            bytes: seg.bytes,
            stat: false,
        }
    }

    fn take_check(&mut self, fi: u32, si: u32) -> Task {
        let mut t = self.take(fi, si);
        // Solo se pregunta si existe: el segmento sigue pendiente de descargar.
        self.files[fi as usize].segments[si as usize].state = SegState::Pending;
        t.stat = true;
        t
    }

    /// Deja sin descargar los archivos con una extensión no deseada.
    fn hold(&mut self, unwanted: &[String]) {
        for f in self.files.iter_mut().filter(|f| util::has_extension(&f.name, unwanted)) {
            f.held = true;
        }
        self.recount();
    }

    /// Prepara la precomprobación de todos los artículos que faltan por descargar.
    pub(crate) fn start_check(&mut self) {
        self.x.check.clear();
        self.x.check_retry.clear();
        for (fi, f) in self.files.iter().enumerate() {
            if f.held {
                continue;
            }
            for (si, s) in f.segments.iter().enumerate() {
                if s.state == SegState::Pending {
                    self.x.check.push_back((fi as u32, si as u32));
                }
            }
        }
        self.x.check_total = self.x.check.len() as u32;
        self.x.check_done = 0;
        self.x.checking = self.x.check_total > 0;
    }

    /// ¿Toca empezar a extraer mientras se descarga el resto?
    fn wants_unpack(&self) -> bool {
        !self.x.unpacking && self.remaining > 0 && self.x.closing == 0 && self.options.extract && self.status.is_download() && self.ready_archive().is_some()
    }

    /// Un archivo comprimido con todos sus volúmenes descargados sin errores y aún sin extraer.
    fn ready_archive(&self) -> Option<crate::postproc::ArchiveSet> {
        let files: Vec<(PathBuf, u64)> = self.files.iter().filter(|f| !f.is_par2).map(|f| (self.work_dir.join(&f.name), f.bytes)).collect();
        let ok = |p: &PathBuf| {
            let n = util::file_name(p);
            self.files.iter().any(|f| f.name == n && f.complete && f.failed_segs == 0 && !f.held)
        };
        crate::postproc::group_archives(files)
            .into_iter()
            .find(|s| !self.x.unpack_tried.contains(&util::file_name(&s.first)) && s.members.iter().all(ok))
    }

    /// La precomprobación ya sabe que el trabajo no se podrá completar.
    fn check_hopeless(&self) -> bool {
        if self.failed_bytes == 0 {
            return false;
        }
        if self.options.par2 && self.files.iter().any(|f| f.is_par2) {
            return self.is_hopeless();
        }
        // Sin PAR2 cualquier hueco se queda, pero que falte un .nfo no importa.
        let files: Vec<(PathBuf, u64)> = self.files.iter().filter(|f| !f.is_par2 && !f.held).map(|f| (PathBuf::from(&f.name), f.bytes)).collect();
        let data: u64 = files.iter().map(|(_, b)| b).sum();
        let sets = crate::postproc::group_archives(files);
        self.damaged().iter().any(|d| !crate::postproc::accessory(&d.name, crate::postproc::at_stake(&sets, Path::new(&d.name), d.bytes), data, 100))
    }

    pub(crate) fn seg_done(&mut self, fi: usize, bytes: u64) {
        let f = &mut self.files[fi];
        f.done_bytes += bytes;
        f.remaining = f.remaining.saturating_sub(1);
        self.done_bytes += bytes;
        self.remaining = self.remaining.saturating_sub(1);
        self.x.unsynced.insert(fi);
    }

    fn seg_failed(&mut self, fi: usize, bytes: u64) {
        let f = &mut self.files[fi];
        f.failed_bytes += bytes;
        f.failed_segs += 1;
        f.remaining = f.remaining.saturating_sub(1);
        self.failed_bytes += bytes;
        self.failed_segs += 1;
        self.remaining = self.remaining.saturating_sub(1);
    }

    /// Si al archivo ya no le falta ningún artículo, lo que hay que hacer con él fuera del cerrojo
    /// (ver `Engine::close_file`).
    fn finish_file(&mut self, fi: usize) -> Option<Closing> {
        let f = &mut self.files[fi];
        if f.remaining > 0 || f.complete {
            return None;
        }
        f.complete = true;
        let out = f.handle.take();
        let mut rename = None;
        if let Some(yn) = f.yenc_name.as_deref().filter(|n| !n.trim().is_empty()) {
            let yn = util::sanitize_filename(yn);
            // Si yEnc trae un nombre ofuscado y el NZB uno bueno, se queda el del NZB.
            let worse = util::looks_obfuscated(&yn) && !util::looks_obfuscated(&f.name);
            if yn != f.name && !worse {
                rename = Some((self.work_dir.join(&f.name), yn));
            }
        }
        if out.is_none() && rename.is_none() {
            return None;
        }
        self.x.closing += 1;
        Some(Closing { fi, out, rename })
    }

    /// Estimación rápida: ¿faltan más datos de los que el PAR2 disponible puede reparar?
    fn is_hopeless(&self) -> bool {
        if self.failed_bytes == 0 || !self.options.par2 || !self.files.iter().any(|f| f.is_par2) {
            return false;
        }
        let capacity: u64 = self
            .files
            .iter()
            .filter(|f| f.is_vol)
            .map(|f| f.bytes.saturating_sub(f.failed_bytes))
            .sum();
        self.data_failed() > capacity
    }

    fn data_failed(&self) -> u64 {
        self.files.iter().filter(|f| !f.is_par2).map(|f| f.failed_bytes).sum()
    }

    /// Sin PAR2 no hay reparación, pero un vídeo con algún hueco aún se puede ver: solo se deja a medias
    /// si falta más de una vigésima parte.
    fn too_much_lost(&self) -> bool {
        let data: u64 = self.files.iter().filter(|f| !f.is_par2 && !f.held).map(|f| f.bytes).sum();
        let repairable = self.options.par2 && self.files.iter().any(|f| f.is_par2);
        !repairable && self.data_failed() * 20 > data
    }

    /// Archivos con artículos que faltan o que han llegado mal.
    fn damaged(&self) -> Vec<Damage> {
        self.files
            .iter()
            .filter(|f| !f.held && !f.is_par2 && f.failed_segs > 0)
            .map(|f| Damage { name: f.name.clone(), bytes: f.bytes, articles: f.failed_segs })
            .collect()
    }

    fn view(&self) -> JobView {
        let processed = self.done_bytes + self.failed_bytes + self.live_bytes;
        let downloading = self.status == JobStatus::Downloading;
        let mut percent = if self.total_bytes > 0 {
            (processed as f64 / self.total_bytes as f64 * 100.0).min(100.0)
        } else {
            100.0
        };
        let left = self.total_bytes.saturating_sub(processed);
        let mut done = self.done_bytes + self.live_bytes;
        let mut speed = if downloading { self.speed } else { 0 };
        let mut eta = if self.speed > 0 && downloading { left / self.speed } else { 0 };
        let mut warning = self.warning.clone();
        let debrid = self.debrid.as_ref().map(|d| {
            // Mientras el servicio lo descarga, se muestra su progreso y su velocidad.
            // Mientras se sube el NZB, el progreso y la velocidad de la subida.
            if d.phase == DebridPhase::Submit {
                percent = d.upload_percent();
                done = 0;
                speed = if downloading { d.upload_speed } else { 0 };
                let left = d.upload_total.saturating_sub(d.upload_sent.load(Ordering::Relaxed));
                eta = if speed > 0 { left / speed } else { 0 };
            } else if d.phase != DebridPhase::Fetch {
                percent = d.remote_percent;
                done = (self.total_bytes as f64 * percent / 100.0) as u64;
                speed = if downloading { d.remote_speed } else { 0 };
                eta = if downloading { d.remote_eta } else { 0 };
            }
            if let Some(n) = &d.notice {
                warning = Some(match &warning {
                    Some(w) => format!("{} {}", w, n),
                    None => n.clone(),
                });
            }
            d.view()
        });
        JobView {
            id: self.id.clone(),
            name: self.name.clone(),
            status: self.status,
            total: self.total_bytes,
            done,
            failed: self.failed_bytes,
            failed_articles: self.failed_segs,
            percent,
            speed,
            eta,
            files: self.files.iter().filter(|f| !f.held).count(),
            files_done: self.files.iter().filter(|f| !f.held && f.complete).count(),
            held_par2: self.files.iter().filter(|f| f.held && f.is_par2).count(),
            dest: self.dest_dir.to_string_lossy().to_string(),
            error: self.error.clone(),
            warning,
            post: self.post.clone(),
            added_at: self.added_at,
            debrid,
            server: self.server_name.clone(),
            category: self.category.clone(),
            priority: self.priority,
            checking: self.x.checking.then(|| self.x.check_done as f64 / self.x.check_total.max(1) as f64 * 100.0),
        }
    }

    /// Dónde quedará, mientras no se ha entregado.
    fn final_dir(&self) -> PathBuf {
        match &self.x.moving {
            Some(m) => m.to.clone(),
            None if self.options.create_folder => self.dest_dir.join(util::sanitize_filename(&self.name)),
            None => self.dest_dir.clone(),
        }
    }

    /// Aplica lo que ya estaba descargado cuando se guardó.
    fn restore_files(&mut self, saved: &[SavedFile]) {
        if saved.len() != self.files.len() {
            return;
        }
        for (f, sf) in self.files.iter_mut().zip(saved) {
            let n = f.segments.len();
            let (done, failed) = (hex_to_bits(&sf.done, n), hex_to_bits(&sf.failed, n));
            for (i, s) in f.segments.iter_mut().enumerate() {
                if done[i] {
                    s.state = SegState::Done;
                } else if failed[i] {
                    s.state = SegState::Failed;
                }
            }
            f.name = sf.name.clone();
            f.held = sf.held;
            f.synced = sf.done.clone();
        }
        self.recount();
    }

    /// Con `trust` a falso, de lo escrito hace un momento solo consta lo que ya está seguro en el disco.
    fn saved_files(&self, trust: bool) -> Vec<SavedFile> {
        self.files
            .iter()
            .enumerate()
            .map(|(fi, f)| SavedFile {
                name: f.name.clone(),
                held: f.held,
                done: if trust || !self.x.unsynced.contains(&fi) { f.done_bits() } else { f.synced.clone() },
                failed: bits_to_hex(f.segments.iter().map(|s| s.state == SegState::Failed)),
                remote: f.remote.clone(),
                bytes: f.bytes,
            })
            .collect()
    }
}

/// El volumen PAR2 más pequeño, de los que están en reserva, de cada juego que cumpla `want`. Los que
/// tienen un nombre aleatorio no dicen de qué juego son: con `unnamed` se elige uno de todos ellos.
fn smallest_vols(files: &[JobFile], want: impl Fn(&JobFile) -> bool, unnamed: bool) -> Vec<usize> {
    let mut best: HashMap<String, usize> = HashMap::new();
    for (i, f) in files.iter().enumerate().filter(|(_, f)| f.held && f.is_vol) {
        let set = match f.vol_blocks {
            0 if unnamed => String::new(),
            0 => continue,
            _ if want(f) => nzb::par2_base(&f.subject),
            _ => continue,
        };
        let b = best.entry(set).or_insert(i);
        if f.bytes < files[*b].bytes {
            *b = i;
        }
    }
    best.into_values().collect()
}

pub struct Task {
    pub job_id: String,
    pub file: u32,
    pub seg: u32,
    pub message_id: String,
    pub bytes: u64,
    /// Solo comprobar que existe (STAT), sin descargarlo.
    pub stat: bool,
}

/// Dónde va lo que ha llegado.
enum Slot {
    File(Arc<OutFile>),
    /// El trabajo ya no está en la cola.
    Gone,
    /// El artículo dice que va en un sitio imposible.
    Bad,
}

/// Lo que puede traer un artículo. Los normales no llegan a 1 MB.
const MAX_ARTICLE: u64 = 16 * 1024 * 1024;

pub enum Outcome {
    Ok { crc_ok: bool },
    Missing,
    Retry,
    Returned,
}

#[derive(Default)]
pub struct ConnCounters {
    pub connected: AtomicU32,
    pub active: AtomicU32,
}

pub struct ServerRt {
    pub id: String,
    pub name: String,
    /// Servidor y usuario: el límite de conexiones es de la cuenta.
    account: String,
    pub priority: u32,
    pub max_conns: u32,
    pub counters: Arc<ConnCounters>,
    pub gate: Arc<Gate>,
    pub fails: u32,
    pub down_until: Option<Instant>,
    /// Desde cuándo no se consigue entrar.
    pub down_since: Option<Instant>,
    /// Última vez que ha contestado a algo.
    last_answer: Option<Instant>,
    /// Si se cae, no se le espera.
    optional: bool,
    /// El último intento de entrar fue rechazado (se vuelve a probar en `down_until`).
    pub auth_failed: bool,
    auth_tries: u32,
    pub last_error: Option<String>,
    pub articles_ok: u64,
    pub articles_missing: u64,
    pub bytes: u64,
    /// Cuota en bytes (0 = sin cuota) y si ya se ha agotado en este periodo.
    pub quota: u64,
    pub quota_hit: bool,
}

/// Cuánto se espera a un servidor caído antes de dar por perdido lo que solo le falta por contestar a él.
const GIVE_UP: Duration = Duration::from_secs(10 * 60);

impl ServerRt {
    fn available(&self, now: Instant) -> bool {
        !self.quota_hit && self.down_until.map_or(true, |t| now >= t)
    }

    /// ¿Hay que preguntarle antes de dar un artículo por perdido? No a los que se han quedado sin cuota,
    /// ni a los que llevan demasiado caídos (o caídos sin más, si son opcionales).
    fn counts(&self, now: Instant) -> bool {
        !self.quota_hit && self.down_since.is_none_or(|t| !self.optional && now.duration_since(t) < GIVE_UP)
    }

    fn down(&mut self, now: Instant, wait: Duration) {
        self.down_until = Some(now + wait);
        self.down_since.get_or_insert(now);
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HistoryEntry {
    pub id: String,
    pub name: String,
    pub status: String,
    pub size: u64,
    pub dest: String,
    pub dest_dir: String,
    pub work_dir: String,
    pub nzb_path: String,
    pub error: Option<String>,
    pub warning: Option<String>,
    pub failed_stage: Option<String>,
    pub can_retry_extract: bool,
    pub password: Option<String>,
    pub options: JobOptions,
    pub added_at: u64,
    pub completed_at: u64,
    pub download_secs: u64,
    pub avg_speed: u64,
    /// Método usado: "nntp" o el id del servicio debrid.
    pub via: Option<String>,
    /// Nombre del servicio debrid, si se usó.
    pub via_name: Option<String>,
    /// Registro de estadísticas de este NZB.
    pub stats_id: Option<String>,
    /// Indexador del que se obtuvo el NZB.
    pub indexer: Option<String>,
    /// Categoría (`*` = Default; las entradas de versiones anteriores cargan así).
    pub category: String,
    /// Huella del NZB (para reconocer descargas repetidas).
    pub fingerprint: String,
    /// Lo que hay en el destino que es solo de esta descarga: su carpeta o su archivo principal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// Falló porque no cabía en el disco: la descarga está bien.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub disk_full: bool,
    /// Lo descargado no sirve: al reintentar se baja todo otra vez.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub bad_data: bool,
    /// Artículos que no tenía ningún servidor (si había PAR2, puede que se haya reparado).
    #[serde(skip_serializing_if = "none_missing")]
    pub missing: u32,
    /// La entrega al destino que se quedó a medias.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moving: Option<Moving>,
}

fn none_missing(n: &u32) -> bool {
    *n == 0
}

impl HistoryEntry {
    /// Carpeta provisional en la que se estaba preparando la entrega.
    fn staging(&self) -> PathBuf {
        crate::postproc::staging_dir(Path::new(&self.dest_dir), Path::new(&self.work_dir))
    }
}

impl Default for HistoryEntry {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            status: "completed".into(),
            size: 0,
            dest: String::new(),
            dest_dir: String::new(),
            work_dir: String::new(),
            nzb_path: String::new(),
            error: None,
            warning: None,
            failed_stage: None,
            can_retry_extract: false,
            password: None,
            options: JobOptions::default(),
            added_at: 0,
            completed_at: 0,
            download_secs: 0,
            avg_speed: 0,
            via: None,
            via_name: None,
            stats_id: None,
            indexer: None,
            category: crate::categories::default_name(),
            fingerprint: String::new(),
            output: None,
            disk_full: false,
            bad_data: false,
            missing: 0,
            moving: None,
        }
    }
}

pub struct PendingNzb {
    pub nzb: Nzb,
    pub raw: Vec<u8>,
    pub name: String,
    pub created: Instant,
    pub indexer: Option<String>,
}

// ---- Vistas para la interfaz ----

#[derive(Serialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct JobView {
    pub id: String,
    pub name: String,
    pub status: JobStatus,
    pub total: u64,
    pub done: u64,
    pub failed: u64,
    pub failed_articles: u32,
    pub percent: f64,
    pub speed: u64,
    pub eta: u64,
    pub files: usize,
    pub files_done: usize,
    pub held_par2: usize,
    pub dest: String,
    pub error: Option<String>,
    pub warning: Option<String>,
    pub post: Option<PostInfo>,
    pub added_at: u64,
    pub debrid: Option<DebridView>,
    /// Servidor NNTP elegido para este trabajo, si se eligió uno.
    pub server: Option<String>,
    pub category: String,
    pub priority: i32,
    /// Porcentaje de la precomprobación, mientras se hace.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checking: Option<f64>,
}

#[derive(Serialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ServerView {
    pub id: String,
    pub name: String,
    pub priority: u32,
    pub connected: u32,
    pub active: u32,
    pub max_conns: u32,
    pub state: String,
    pub last_error: Option<String>,
    pub articles_ok: u64,
    pub articles_missing: u64,
    pub bytes: u64,
    /// Cuota en bytes (0 = sin cuota) y lo usado en el periodo actual.
    pub quota: u64,
    pub quota_used: u64,
}

#[derive(Serialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub paused: bool,
    pub speed: u64,
    pub remaining: u64,
    pub eta: u64,
    pub speed_limit: u64,
    pub active_conns: u32,
    pub jobs: Vec<JobView>,
    pub servers: Vec<ServerView>,
    pub no_servers: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileView {
    pub name: String,
    pub bytes: u64,
    pub done: u64,
    pub failed: u64,
    pub segments: usize,
    pub failed_segs: u32,
    pub held: bool,
    pub par2: bool,
    pub complete: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewFile {
    pub name: String,
    pub bytes: u64,
    pub par2: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NzbPreview {
    pub token: String,
    pub name: String,
    pub source: String,
    pub password: Option<String>,
    pub total_bytes: u64,
    pub data_bytes: u64,
    pub par2_bytes: u64,
    pub par2_blocks: u32,
    pub file_count: usize,
    pub segment_count: usize,
    pub has_archives: bool,
    pub groups: Vec<String>,
    pub oldest_post: u64,
    pub files: Vec<PreviewFile>,
    pub default_dir: String,
    pub retention_warning: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddRequest {
    pub token: String,
    pub name: String,
    pub dest_dir: String,
    pub password: Option<String>,
    pub paused: bool,
    pub top: bool,
    /// Sin opciones se usan las de la categoría (o las globales).
    #[serde(default)]
    pub options: Option<JobOptions>,
    /// "nntp", "debrid", id de un servicio debrid o nada (el de la categoría o el predeterminado).
    #[serde(default)]
    pub via: Option<String>,
    /// Categoría; sin ella se usa el mapeo de categorías Newznab (`newznab`) o Default.
    #[serde(default)]
    pub category: Option<String>,
    /// Prioridad (-1 baja, 0 normal, 1 alta, 2 forzar); sin ella, la de la categoría.
    #[serde(default)]
    pub priority: Option<i32>,
    /// Categorías Newznab del resultado del indexador, para elegir la categoría.
    #[serde(default)]
    pub newznab: Vec<u32>,
    /// Añadir aunque parezca repetido.
    #[serde(default)]
    pub force: bool,
}

/// Por qué no ha entrado un NZB en la cola.
#[derive(Debug, Default, Clone)]
pub struct Refused {
    pub error: String,
    /// Por lo que es (repetido, con archivos no deseados) y no por un problema que se pueda pasar solo.
    pub rejected: bool,
}

impl From<String> for Refused {
    fn from(error: String) -> Self {
        Self { error, rejected: false }
    }
}

impl AddRequest {
    /// Petición con todo por defecto (lo decide la categoría) para un NZB ya en vista previa.
    pub fn with_defaults(preview: &NzbPreview, paused: bool) -> Self {
        AddRequest {
            token: preview.token.clone(),
            name: preview.name.clone(),
            dest_dir: String::new(),
            password: preview.password.clone(),
            paused,
            top: false,
            options: None,
            via: None,
            category: None,
            priority: None,
            newznab: Vec::new(),
            force: false,
        }
    }
}

#[derive(Serialize, Clone)]
pub struct Toast {
    pub kind: &'static str,
    pub message: String,
}

// ---- Persistencia de la cola ----

#[derive(Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct SavedQueue {
    paused: bool,
    jobs: Vec<SavedJob>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedJob {
    id: String,
    name: String,
    nzb_path: String,
    dest_dir: String,
    work_dir: String,
    password: Option<String>,
    options: JobOptions,
    status: JobStatus,
    added_at: u64,
    started_at: Option<u64>,
    #[serde(default)]
    pp_only: bool,
    #[serde(default)]
    total: u64,
    files: Vec<SavedFile>,
    #[serde(default)]
    debrid: Option<SavedDebrid>,
    #[serde(default)]
    warning: Option<String>,
    #[serde(default)]
    stats_id: Option<String>,
    #[serde(default)]
    servers: Vec<ServerUse>,
    #[serde(default)]
    indexer: Option<String>,
    #[serde(default)]
    server: Option<String>,
    #[serde(default)]
    server_name: Option<String>,
    #[serde(default = "crate::categories::default_name")]
    category: String,
    #[serde(default)]
    priority: i32,
    #[serde(default)]
    checking: bool,
    #[serde(default)]
    fingerprint: String,
    #[serde(default)]
    unpacked: Vec<String>,
    #[serde(default)]
    touched: bool,
    #[serde(default)]
    redone: bool,
    #[serde(default)]
    salvage: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    moving: Option<Moving>,
}

#[derive(Serialize, Deserialize)]
struct SavedFile {
    name: String,
    held: bool,
    done: String,
    failed: String,
    #[serde(default)]
    remote: Option<String>,
    #[serde(default)]
    bytes: u64,
}

/// Lo descargado de un trabajo que ha fallado. Va junto a su NZB y no en el historial, que se lee entero
/// cada vez que se enseña.
#[derive(Serialize, Deserialize)]
struct SavedParts {
    files: Vec<SavedFile>,
    #[serde(default)]
    touched: bool,
}

fn parts_file(nzb: &Path) -> PathBuf {
    nzb.with_extension("parts.json")
}

fn bits_to_hex(bits: impl Iterator<Item = bool>) -> String {
    let mut out = String::new();
    let mut byte = 0u8;
    let mut n = 0;
    for b in bits {
        if b {
            byte |= 1 << (n % 8);
        }
        n += 1;
        if n % 8 == 0 {
            out.push_str(&format!("{:02x}", byte));
            byte = 0;
        }
    }
    if n % 8 != 0 {
        out.push_str(&format!("{:02x}", byte));
    }
    out
}

fn hex_to_bits(s: &str, len: usize) -> Vec<bool> {
    let bytes: Vec<u8> = (0..s.len() / 2).filter_map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()).collect();
    (0..len).map(|i| bytes.get(i / 8).map_or(false, |b| b & (1 << (i % 8)) != 0)).collect()
}

// ---------------------------------------------------------------------------
// Limitador de velocidad (token bucket con deuda)
// ---------------------------------------------------------------------------

pub struct RateLimiter {
    limit: AtomicU64,
    /// Bytes de saldo (negativo = se deben), desde cuándo y cuántas veces ha cambiado el límite.
    state: Mutex<(f64, Instant, u64)>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self { limit: AtomicU64::new(0), state: Mutex::new((0.0, Instant::now(), 0)) }
    }
}

impl RateLimiter {
    pub fn set(&self, bytes_per_sec: u64) {
        self.limit.store(bytes_per_sec, Ordering::Relaxed);
        let mut s = self.state.lock();
        *s = (0.0, Instant::now(), s.2 + 1);
    }

    /// Apunta `n` bytes recibidos y espera lo que haga falta para no pasar del límite. Sin tope: con
    /// muchas conexiones y un límite bajo, a cada una le toca esperar minutos. Si mientras tanto cambia
    /// el límite, deja de esperar.
    pub async fn acquire(&self, n: u64) {
        let lim = self.limit.load(Ordering::Relaxed);
        if lim == 0 {
            return;
        }
        let (until, turn) = {
            let mut s = self.state.lock();
            let now = Instant::now();
            s.0 = (s.0 + now.duration_since(s.1).as_secs_f64() * lim as f64).min(lim as f64 * 0.5) - n as f64;
            s.1 = now;
            if s.0 >= 0.0 {
                return;
            }
            (now + Duration::from_secs_f64((-s.0 / lim as f64).min(86_400.0)), s.2)
        };
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || self.state.lock().2 != turn {
                return;
            }
            tokio::time::sleep(left.min(Duration::from_millis(500))).await;
        }
    }
}

// ---------------------------------------------------------------------------
// Motor
// ---------------------------------------------------------------------------

pub struct State {
    pub jobs: Vec<Job>,
    pub servers: Vec<ServerRt>,
    pub paused: bool,
    pub history: Vec<HistoryEntry>,
    pub pending: HashMap<String, PendingNzb>,
    speed: u64,
    speedo: Speedo,
    last_snapshot: Option<Snapshot>,
    /// Lo descargado de cada servidor en su periodo de cuota (por id).
    pub quota: HashMap<String, crate::quota::QuotaUse>,
    quota_dirty: bool,
    /// Último minuto (hora local) en que se miró el programador.
    sched_minute: Option<i64>,
}

pub struct Engine {
    /// Notificaciones, bandeja, ventanas… del programa que aloja el motor.
    pub platform: Arc<dyn Platform>,
    /// El propio motor, para las tareas que lanza desde métodos que solo tienen `&self`.
    this: std::sync::Weak<Engine>,
    pub paths: AppPaths,
    pub settings: RwLock<Settings>,
    pub st: Mutex<State>,
    pub work: Notify,
    pub gen: AtomicU64,
    pub rx_bytes: AtomicU64,
    pub limiter: RateLimiter,
    pub pp_sem: Semaphore,
    /// Extracciones durante la descarga (una a la vez).
    pub unpack_sem: Semaphore,
    /// Descargas debrid bajando archivos a la vez (una: se termina antes cada trabajo).
    pub debrid_fetch: Semaphore,
    /// Serializa las peticiones de enlaces de descarga debrid.
    pub debrid_links: tokio::sync::Mutex<()>,
    /// Turnos para enviar NZB a cada servicio debrid (por su id).
    pub debrid_gates: Mutex<HashMap<String, Arc<crate::debrid_job::Gate>>>,
    pub dirty: AtomicBool,
    /// Una escritura de la cola (y del historial) cada vez, en el orden en que se piden.
    queue_io: Mutex<()>,
    history_io: Mutex<()>,
    settings_io: Mutex<()>,
    pub ui_ready: AtomicBool,
    pub pending_open: Mutex<Vec<OpenItem>>,
    pub stats: Mutex<Vec<StatRecord>>,
    pub indexer_stats: Mutex<Vec<IndexerEvent>>,
    pub indexer_dirty: AtomicBool,
    /// Acciones al terminar: recuento de la cola y cuenta atrás de apagado.
    pub finish: crate::finish::Runtime,
    /// Hilo que escribe los artículos en disco.
    pub disk: crate::disk::DiskWriter,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct OpenItem {
    pub kind: String,
    pub value: String,
}

/// Servidor NNTP pedido con `via` = "nntp:<id>" (o solo el id), si existe y está activo: (id, nombre).
pub fn pinned_server(s: &Settings, via: Option<&str>) -> Option<(String, String)> {
    let via = via?.trim();
    let id = via.strip_prefix("nntp:").unwrap_or(via);
    s.servers
        .iter()
        .find(|x| x.id == id && x.enabled && !x.host.trim().is_empty())
        .map(|x| (x.id.clone(), if x.name.trim().is_empty() { x.host.clone() } else { x.name.clone() }))
}

/// Índice (en `servers`) del servidor al que está limitado un trabajo, si sigue disponible en la lista.
fn pin_index(servers: &[ServerRt], job: &Job) -> Option<usize> {
    let id = job.server.as_deref()?;
    servers.iter().position(|r| r.id == id).filter(|i| *i < 64)
}

fn mask(servers: &[ServerRt], which: impl Fn(&ServerRt) -> bool) -> u64 {
    servers.iter().enumerate().filter(|(_, r)| which(r)).fold(0u64, |m, (i, _)| m | (1 << i))
}

fn avail_mask(servers: &[ServerRt]) -> u64 {
    let now = Instant::now();
    mask(servers, |r| r.available(now))
}

/// Servidores que tienen que decir que no tienen un artículo para darlo por perdido. Que uno no conteste
/// durante un rato no es que no lo tenga. 0 = ahora mismo no se puede decidir nada.
fn needed_mask(servers: &[ServerRt], job: &Job) -> u64 {
    // Un trabajo limitado a un servidor solo depende de él.
    if let Some(p) = pin_index(servers, job) {
        return 1u64 << p;
    }
    let now = Instant::now();
    mask(servers, |r| r.counts(now))
}

/// (máscara disponibles, máscara de servidores con más prioridad, ¿es del nivel principal?)
fn eligibility(servers: &[ServerRt], s: usize) -> Option<(u64, u64, bool)> {
    let now = Instant::now();
    let me = servers.get(s)?;
    if !me.available(now) {
        return None;
    }
    let mut avail = 0u64;
    let mut higher = 0u64;
    let mut min_prio = u32::MAX;
    for (i, r) in servers.iter().enumerate() {
        if r.available(now) {
            avail |= 1 << i;
            if r.priority < me.priority {
                higher |= 1 << i;
            }
            min_prio = min_prio.min(r.priority);
        }
    }
    Some((avail, higher, me.priority == min_prio))
}

#[cfg(unix)]
pub(crate) fn write_all_at(f: &File, buf: &[u8], off: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(f, buf, off)
}

#[cfg(windows)]
pub(crate) fn write_all_at(f: &File, mut buf: &[u8], mut off: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_write(buf, off)?;
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::WriteZero, t!("err.emptyWrite")));
        }
        buf = &buf[n..];
        off += n as u64;
    }
    Ok(())
}

/// Dónde entra en la cola un trabajo de prioridad `priority`: detrás de los que tienen la misma
/// o más prioridad, delante de los de menos. Con `top`, delante de todos los de su prioridad.
/// Los trabajos en post-procesado no se adelantan.
pub(crate) fn queue_position(jobs: &[Job], priority: i32, top: bool) -> usize {
    jobs.iter()
        .position(|j| !j.status.is_pp() && if top { j.priority <= priority } else { j.priority < priority })
        .unwrap_or(jobs.len())
}

impl Engine {
    pub fn new(platform: Arc<dyn Platform>, paths: AppPaths, settings: Settings) -> Arc<Self> {
        let limiter = RateLimiter::default();
        limiter.set(settings.speed_limit_kbps * 1024);
        Arc::new_cyclic(|this| Engine {
            this: this.clone(),
            platform,
            paths,
            settings: RwLock::new(settings),
            st: Mutex::new(State {
                jobs: Vec::new(),
                servers: Vec::new(),
                paused: false,
                history: Vec::new(),
                pending: HashMap::new(),
                speed: 0,
                speedo: Speedo::default(),
                last_snapshot: None,
                quota: HashMap::new(),
                quota_dirty: false,
                sched_minute: None,
            }),
            work: Notify::new(),
            gen: AtomicU64::new(0),
            rx_bytes: AtomicU64::new(0),
            limiter,
            pp_sem: Semaphore::new(1),
            unpack_sem: Semaphore::new(1),
            debrid_fetch: Semaphore::new(1),
            debrid_links: tokio::sync::Mutex::new(()),
            debrid_gates: Mutex::default(),
            dirty: AtomicBool::new(false),
            queue_io: Mutex::new(()),
            history_io: Mutex::new(()),
            settings_io: Mutex::new(()),
            ui_ready: AtomicBool::new(false),
            pending_open: Mutex::new(Vec::new()),
            stats: Mutex::new(Vec::new()),
            indexer_stats: Mutex::new(Vec::new()),
            indexer_dirty: AtomicBool::new(false),
            finish: Default::default(),
            disk: Default::default(),
        })
    }

    pub fn start(self: &Arc<Self>) {
        self.load_history();
        self.st.lock().quota = crate::quota::load(&self.paths);
        let stats = stats::load(&self.paths, &self.st.lock().history);
        *self.stats.lock() = stats;
        *self.indexer_stats.lock() = stats::load_indexer(&self.paths);
        let pp = self.load_queue();
        self.roll_quotas();
        self.apply_schedule_state();
        self.restart_workers();
        for id in pp {
            self.start_pp(id);
        }
        let e = self.clone();
        crate::rt::spawn(async move { e.sampler().await });
        let e = self.clone();
        crate::rt::handle().spawn_blocking(move || e.sweep_received());
        crate::api::restart(self);
        crate::remote::restart(self);
        linfo!("{}", t!("log.started", version = env!("CARGO_PKG_VERSION")));
    }

    /// El motor como `Arc` (None solo mientras se destruye).
    pub fn arc(&self) -> Option<Arc<Engine>> {
        self.this.upgrade()
    }

    pub fn toast(&self, kind: &'static str, message: impl Into<String>) {
        bus::emit(Event::Toast(Toast { kind, message: message.into() }));
    }

    pub fn notify_os(&self, title: &str, body: &str) {
        self.platform.notify(title, body);
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(self.settings.read().timeout_secs.clamp(5, 300))
    }

    // ---- Workers ----

    pub fn restart_workers(self: &Arc<Self>) {
        let gen = self.gen.fetch_add(1, Ordering::SeqCst) + 1;
        let settings = self.settings.read().clone();
        let servers: Vec<ServerConfig> = settings
            .servers
            .iter()
            .filter(|s| s.enabled && !s.host.trim().is_empty())
            .take(64)
            .cloned()
            .collect();
        {
            let mut st = self.st.lock();
            let old: HashMap<String, (u64, u64, u64)> = st
                .servers
                .iter()
                .map(|r| (r.id.clone(), (r.articles_ok, r.articles_missing, r.bytes)))
                .collect();
            // Las conexiones abiertas se cierran ya; las nuevas esperan a que lo hagan.
            let closing: Vec<(String, String, Arc<Gate>)> =
                st.servers.iter().map(|r| (r.id.clone(), r.account.clone(), r.gate.clone())).collect();
            for (_, _, g) in &closing {
                g.stop();
            }
            st.servers = servers
                .iter()
                .map(|s| {
                    let (ok, miss, bytes) = old.get(&s.id).copied().unwrap_or((0, 0, 0));
                    let account = format!("{}|{}", s.host.trim().to_ascii_lowercase(), s.username.trim());
                    let before = closing.iter().filter(|(id, acc, _)| *id == s.id || *acc == account).map(|(_, _, g)| g.clone()).collect();
                    let max_conns = s.connections.clamp(1, 200);
                    ServerRt {
                        id: s.id.clone(),
                        name: s.label(),
                        account,
                        priority: s.priority,
                        max_conns,
                        counters: Arc::new(ConnCounters::default()),
                        gate: Gate::new(max_conns, s.pipelining.clamp(1, 20), before),
                        fails: 0,
                        down_until: None,
                        down_since: None,
                        last_answer: None,
                        optional: s.optional,
                        auth_failed: false,
                        auth_tries: 0,
                        last_error: None,
                        articles_ok: ok,
                        articles_missing: miss,
                        bytes,
                        quota: s.quota_bytes(),
                        quota_hit: false,
                    }
                })
                .collect();
            let st = &mut *st;
            for r in st.servers.iter_mut() {
                r.quota_hit = r.quota > 0 && st.quota.get(&r.id).is_some_and(|u| u.used >= r.quota);
            }
            // Los índices de servidor han podido cambiar: reiniciar los intentos, también los de lo que
            // está en vuelo, que vuelve a la cola al cerrarse su conexión.
            for job in st.jobs.iter_mut() {
                for s in job.files.iter_mut().flat_map(|f| f.segments.iter_mut()) {
                    s.tried = 0;
                }
            }
            // Un servidor que antes no estaba puede tener lo que ya se daba por perdido.
            if !old.is_empty() && st.servers.iter().any(|r| !old.contains_key(&r.id)) {
                for job in st.jobs.iter_mut().filter(|j| j.status.is_download() && j.debrid.is_none()) {
                    job.revive_failed();
                }
            }
        }
        let shared: Vec<_> = self.st.lock().servers.iter().map(|r| (r.counters.clone(), r.gate.clone())).collect();
        for (idx, (srv, (counters, gate))) in servers.into_iter().zip(shared).enumerate() {
            for _ in 0..srv.connections.clamp(1, 200) {
                let w = Worker { e: self.clone(), cfg: srv.clone(), sidx: idx, gen, counters: counters.clone(), gate: gate.clone() };
                crate::rt::spawn(w.run());
            }
        }
        self.work.notify_waiters();
    }

    pub fn next_task(&self, s: usize) -> Option<Task> {
        let mut guard = self.st.lock();
        let st = &mut *guard;
        // En pausa solo se descargan los trabajos forzados.
        let paused = st.paused;
        if paused && !st.jobs.iter().any(|j| j.priority >= crate::categories::PRIO_FORCE && j.status.is_download()) {
            return None;
        }
        let (_avail, higher, top) = eligibility(&st.servers, s)?;
        let bit = 1u64 << s;
        let servers = &st.servers;
        for job in st.jobs.iter_mut() {
            if !job.status.is_download() || job.debrid.is_some() || (paused && job.priority < crate::categories::PRIO_FORCE) {
                continue;
            }
            // Un trabajo limitado a un servidor solo lo descarga ese servidor, sea cual sea su prioridad.
            let pinned = pin_index(servers, job);
            if pinned.is_some_and(|p| p != s) {
                continue;
            }
            let (higher, top) = if pinned.is_some() { (0, true) } else { (higher, top) };
            if job.x.checking {
                let mut i = 0;
                while i < job.x.check_retry.len() {
                    let (fi, si) = job.x.check_retry[i];
                    let seg = &job.files[fi as usize].segments[si as usize];
                    if seg.state != SegState::Pending {
                        job.x.check_retry.swap_remove(i);
                        continue;
                    }
                    if seg.tried & bit == 0 && seg.tried & higher == higher {
                        job.x.check_retry.swap_remove(i);
                        return Some(job.take_check(fi, si));
                    }
                    i += 1;
                }
                if top {
                    if let Some((fi, si)) = job.x.check.pop_front() {
                        return Some(job.take_check(fi, si));
                    }
                }
                continue;
            }
            let mut i = 0;
            while i < job.retry.len() {
                let (fi, si) = job.retry[i];
                let seg = &job.files[fi as usize].segments[si as usize];
                if seg.state != SegState::Pending {
                    job.retry.swap_remove(i);
                    continue;
                }
                if seg.tried & bit == 0 && seg.tried & higher == higher {
                    job.retry.swap_remove(i);
                    return Some(job.take(fi, si));
                }
                i += 1;
            }
            if top {
                while let Some((fi, si)) = job.fresh.pop_front() {
                    let f = &job.files[fi as usize];
                    let seg = &f.segments[si as usize];
                    if f.held || seg.state != SegState::Pending {
                        continue;
                    }
                    // La precomprobación ya vio que este servidor no lo tiene: a los de respaldo.
                    if seg.tried & bit != 0 {
                        job.retry.push((fi, si));
                        continue;
                    }
                    return Some(job.take(fi, si));
                }
            }
        }
        None
    }

    pub fn complete(self: &Arc<Self>, t: &Task, s: usize, gen: u64, outcome: Outcome) {
        let (max_retries, abort_hopeless, direct_unpack) = {
            let st = self.settings.read();
            (st.max_retries, st.abort_hopeless, st.direct_unpack)
        };
        let stale = gen != self.gen.load(Ordering::SeqCst);
        let outcome = match outcome {
            Outcome::Missing | Outcome::Retry if stale => Outcome::Returned,
            o => o,
        };
        let mut start_pp = None;
        let mut hopeless = None;
        let mut quota_hit = None;
        let mut unpack = None;
        let closing;
        {
            let mut guard = self.st.lock();
            let st = &mut *guard;
            let mut counted = None;
            if !stale {
                if let Some(r) = st.servers.get_mut(s) {
                    if matches!(outcome, Outcome::Ok { .. } | Outcome::Missing) {
                        // Está vivo: los fallos de antes, de esta u otra conexión, ya no cuentan.
                        r.last_answer = Some(Instant::now());
                        r.fails = 0;
                    }
                    match outcome {
                        Outcome::Ok { .. } => {
                            r.articles_ok += 1;
                            r.bytes += t.bytes;
                            counted = Some(true);
                            if r.quota > 0 {
                                let u = st.quota.entry(r.id.clone()).or_insert_with(|| crate::quota::QuotaUse { used: 0, since: util::now_secs() });
                                u.used += t.bytes;
                                st.quota_dirty = true;
                                if u.used >= r.quota && !r.quota_hit {
                                    r.quota_hit = true;
                                    quota_hit = Some(r.name.clone());
                                }
                            }
                        }
                        Outcome::Missing => {
                            r.articles_missing += 1;
                            counted = Some(false);
                        }
                        _ => {}
                    }
                }
            }
            let Some(job) = st.jobs.iter_mut().find(|j| j.id == t.job_id) else { return };
            let needed = needed_mask(&st.servers, job);
            if let (Some(ok), Some(r)) = (counted, st.servers.get(s)) {
                stats::count(&mut job.server_use, &r.id, &r.name, ok, t.bytes);
            }
            let fi = t.file as usize;
            let si = t.seg as usize;
            // Con los servidores cambiados, `s` puede ser ya otro.
            let bit = if s < 64 && !stale { 1u64 << s } else { 0 };
            let seg = &mut job.files[fi].segments[si];
            if seg.state != SegState::Active {
                return;
            }
            let nobody_left = |tried: u64| needed != 0 && tried & needed == needed;
            enum Next {
                Done,
                Failed,
                Requeue,
            }
            let next = match outcome {
                Outcome::Ok { crc_ok: true } => Next::Done,
                Outcome::Ok { crc_ok: false } => {
                    seg.tried |= bit;
                    if nobody_left(seg.tried) {
                        // Ninguno lo tiene bien. Lo que ha llegado se queda en el archivo, pero cuenta como
                        // dañado: que lo arregle el PAR2 o que se sepa.
                        lwarn!("{}", t!("log.badCrcAll", id = t.message_id));
                        Next::Failed
                    } else {
                        lwarn!("{}", t!("log.badCrc", id = t.message_id));
                        Next::Requeue
                    }
                }
                Outcome::Missing => {
                    seg.tried |= bit;
                    seg.attempts = 0;
                    if nobody_left(seg.tried) {
                        Next::Failed
                    } else {
                        Next::Requeue
                    }
                }
                Outcome::Retry => {
                    seg.attempts += 1;
                    if seg.attempts > max_retries {
                        seg.tried |= bit;
                        seg.attempts = 0;
                    }
                    if nobody_left(seg.tried) {
                        Next::Failed
                    } else {
                        Next::Requeue
                    }
                }
                Outcome::Returned => Next::Requeue,
            };
            let lost = matches!(next, Next::Failed);
            match next {
                Next::Done => {
                    job.files[fi].segments[si].state = SegState::Done;
                    job.seg_done(fi, t.bytes);
                }
                Next::Failed => {
                    job.files[fi].segments[si].state = SegState::Failed;
                    job.seg_failed(fi, t.bytes);
                }
                Next::Requeue => {
                    job.files[fi].segments[si].state = SegState::Pending;
                    job.retry.push((t.file, t.seg));
                }
            }
            let was_complete = job.files[fi].complete;
            closing = job.finish_file(fi);
            if closing.is_none() && !was_complete && job.files[fi].complete && direct_unpack && job.wants_unpack() {
                job.x.unpacking = true;
                unpack = Some(job.id.clone());
            }
            if job.status.is_download() {
                if abort_hopeless && lost && (job.is_hopeless() || job.too_much_lost()) {
                    hopeless = Some((job.id.clone(), job.options.par2 && job.files.iter().any(|f| f.is_par2)));
                } else if job.download_done() {
                    job.status = JobStatus::Verifying;
                    job.post = Some(PostInfo { stage: "waiting".into(), ..Default::default() });
                    start_pp = Some(job.id.clone());
                }
            }
        }
        self.dirty.store(true, Ordering::Relaxed);
        if matches!(outcome, Outcome::Returned) {
            self.work.notify_one();
        }
        if let Some(name) = quota_hit {
            lwarn!("{}", t!("log.quotaReached", name = name));
            self.toast("info", t!("toast.quotaReached", name = name));
            self.work.notify_waiters();
        }
        if let Some(id) = unpack {
            let e = self.clone();
            crate::rt::spawn(async move { crate::postproc::direct_unpack(e, id).await });
        }
        if let Some((id, par2)) = hopeless {
            if let Some(c) = closing.and_then(|c| c.out) {
                c.close();
            }
            lerror!("{}", t!("log.hopeless", id = id));
            self.fail_job(&id, Failure::new("download", if par2 { t!("err.hopeless") } else { t!("err.hopelessNoPar2") }));
            return;
        }
        if let Some(c) = closing {
            self.close_file(&t.job_id, c);
        }
        if let Some(id) = start_pp {
            self.start_pp(id);
        }
    }

    /// Cierra un archivo ya descargado y le pone el nombre que traía yEnc. Se hace sin el cerrojo del
    /// estado porque puede tardar (una carpeta de red); el trabajo no pasa al post-procesado hasta que acaba.
    fn close_file(self: &Arc<Self>, id: &str, c: Closing) {
        if let Some(out) = &c.out {
            out.close();
        }
        let renamed = c.rename.and_then(|(from, name)| {
            let to = from.with_file_name(&name);
            (util::exists(&from) && !util::exists(&to) && std::fs::rename(&from, &to).is_ok()).then_some(name)
        });
        let direct_unpack = self.settings.read().direct_unpack;
        let (mut start_pp, mut unpack) = (false, false);
        {
            let mut st = self.st.lock();
            let Some(job) = st.jobs.iter_mut().find(|j| j.id == id) else { return };
            if let Some(name) = renamed {
                job.files[c.fi].name = name;
            }
            job.x.closing = job.x.closing.saturating_sub(1);
            if direct_unpack && job.wants_unpack() {
                job.x.unpacking = true;
                unpack = true;
            }
            if job.status.is_download() && !job.x.checking && job.download_done() {
                job.status = JobStatus::Verifying;
                job.post = Some(PostInfo { stage: "waiting".into(), ..Default::default() });
                start_pp = true;
            }
        }
        if unpack {
            let (e, id) = (self.clone(), id.to_string());
            crate::rt::spawn(async move { crate::postproc::direct_unpack(e, id).await });
        }
        if start_pp {
            self.start_pp(id.to_string());
        }
    }

    /// Al abrir un archivo a medias, lo descargado antes ya no estaba: se vuelve a pedir.
    pub fn file_lost(&self, id: &str, fi: usize) {
        let mut st = self.st.lock();
        let Some(job) = st.jobs.iter_mut().find(|j| j.id == id) else { return };
        lwarn!("{}", t!("log.fileLost", name = job.name, file = job.files[fi].name));
        job.files[fi].synced.clear();
        let done: Vec<usize> = (0..job.files[fi].segments.len()).filter(|&i| job.files[fi].segments[i].state == SegState::Done).collect();
        for si in done {
            let s = &mut job.files[fi].segments[si];
            s.state = SegState::Pending;
            s.tried = 0;
            let bytes = s.bytes;
            let f = &mut job.files[fi];
            f.done_bytes -= bytes;
            f.remaining += 1;
            job.done_bytes -= bytes;
            job.remaining += 1;
            job.retry.push((fi as u32, si as u32));
        }
        drop(st);
        self.work.notify_waiters();
    }

    /// Resultado de un STAT de la precomprobación: `Some(existe)` o `None` si no se pudo preguntar.
    pub fn complete_check(self: &Arc<Self>, t: &Task, s: usize, gen: u64, found: Option<bool>) {
        let stale = gen != self.gen.load(Ordering::SeqCst);
        let found = if stale { None } else { found };
        let verdict = {
            let mut guard = self.st.lock();
            let st = &mut *guard;
            if let (Some(found), Some(r)) = (found, st.servers.get_mut(s)) {
                r.last_answer = Some(Instant::now());
                r.fails = 0;
                r.articles_missing += !found as u64;
            }
            let Some(job) = st.jobs.iter_mut().find(|j| j.id == t.job_id) else { return };
            if !job.x.checking {
                return;
            }
            let needed = needed_mask(&st.servers, job);
            let (fi, si) = (t.file as usize, t.seg as usize);
            let bit = if s < 64 { 1u64 << s } else { 0 };
            let seg = &mut job.files[fi].segments[si];
            match found {
                Some(true) => job.x.check_done += 1,
                Some(false) => {
                    seg.tried |= bit;
                    if needed != 0 && seg.tried & needed == needed {
                        seg.state = SegState::Failed;
                        job.seg_failed(fi, t.bytes);
                        job.x.check_done += 1;
                    } else {
                        job.x.check_retry.push((t.file, t.seg));
                    }
                }
                None => job.x.check_retry.push((t.file, t.seg)),
            }
            self.check_verdict(job)
        };
        self.dirty.store(true, Ordering::Relaxed);
        if found.is_none() {
            self.work.notify_one();
        }
        if let Some(v) = verdict {
            self.after_check(v);
        }
    }

    /// ¿Ha terminado (o fracasado ya) la precomprobación de este trabajo?
    fn check_verdict(&self, job: &mut Job) -> Option<(String, String, bool, u32)> {
        if job.check_hopeless() {
            job.x.checking = false;
            return Some((job.id.clone(), job.name.clone(), false, job.failed_segs));
        }
        if job.x.check_done >= job.x.check_total {
            job.x.checking = false;
            job.x.check.clear();
            job.x.check_retry.clear();
            return Some((job.id.clone(), job.name.clone(), true, job.failed_segs));
        }
        None
    }

    fn after_check(self: &Arc<Self>, (id, name, ok, missing): (String, String, bool, u32)) {
        if ok {
            linfo!("{}", t!("log.precheckDone", name = name, n = missing));
            let pp = {
                let mut st = self.st.lock();
                match st.jobs.iter_mut().find(|j| j.id == id) {
                    Some(job) if job.download_done() && job.status.is_download() => {
                        job.status = JobStatus::Verifying;
                        job.post = Some(PostInfo { stage: "waiting".into(), ..Default::default() });
                        true
                    }
                    _ => false,
                }
            };
            if pp {
                self.start_pp(id);
            }
            self.work.notify_waiters();
        } else {
            lerror!("{}", t!("log.precheckFailed", name = name, n = missing));
            self.fail_job(&id, Failure::new("download", t!("err.precheckFailed", n = missing)));
        }
    }

    /// Devuelve una tarea sin resultado (conexión caída, motor reiniciado…).
    fn give_back(self: &Arc<Self>, t: &Task, s: usize, gen: u64) {
        if t.stat {
            self.complete_check(t, s, gen, None);
        } else {
            self.complete(t, s, gen, Outcome::Returned);
        }
    }

    /// Reinicia las cuotas cuyo periodo terminó y vuelve a usar esos servidores.
    fn roll_quotas(&self) {
        let servers = self.settings.read().servers.clone();
        let mut st = self.st.lock();
        let st = &mut *st;
        let changed = crate::quota::roll(&servers, &mut st.quota);
        let mut freed = false;
        for r in st.servers.iter_mut() {
            let hit = r.quota > 0 && st.quota.get(&r.id).is_some_and(|u| u.used >= r.quota);
            if r.quota_hit && !hit {
                linfo!("{}", t!("log.quotaReset", name = r.name));
                freed = true;
            }
            r.quota_hit = hit;
        }
        if changed {
            st.quota_dirty = true;
        }
        if freed {
            self.work.notify_waiters();
        }
    }

    fn save_quotas(&self) {
        let q = {
            let mut st = self.st.lock();
            if !st.quota_dirty {
                return;
            }
            st.quota_dirty = false;
            st.quota.clone()
        };
        crate::quota::save(&self.paths, &q);
    }

    /// Pone a cero lo usado de la cuota de un servidor.
    pub fn reset_quota(&self, id: &str) {
        {
            let mut st = self.st.lock();
            if let Some(u) = st.quota.get_mut(id) {
                u.used = 0;
            }
            if let Some(r) = st.servers.iter_mut().find(|r| r.id == id) {
                r.quota_hit = false;
            }
            st.quota_dirty = true;
        }
        self.save_quotas();
        self.work.notify_waiters();
    }

    /// Al arrancar: el estado que dejaron las últimas tareas del programador.
    fn apply_schedule_state(self: &Arc<Self>) {
        let rules = self.settings.read().schedule.clone();
        if rules.is_empty() {
            return;
        }
        let now = chrono::Local::now().naive_local();
        let (pause, speed) = crate::schedule::current(&rules, now);
        if let Some(p) = pause {
            self.st.lock().paused = p;
            self.platform.tray_paused(p);
        }
        if let Some(kbps) = speed {
            if kbps != self.settings.read().speed_limit_kbps {
                let _ = self.set_speed_limit(kbps);
            }
        }
    }

    /// Cada minuto: las tareas del programador que tocan ahora.
    fn run_schedule(self: &Arc<Self>) {
        let now = chrono::Local::now().naive_local();
        let minute = now.and_utc().timestamp() / 60;
        let last = {
            let mut st = self.st.lock();
            if st.sched_minute == Some(minute) {
                return;
            }
            st.sched_minute.replace(minute)
        };
        let rules = self.settings.read().schedule.clone();
        for r in crate::schedule::due_since(&rules, last, now) {
            match r.action.as_str() {
                "pause" => {
                    linfo!("{}", t!("log.schedPause"));
                    self.set_paused(true);
                }
                "resume" => {
                    linfo!("{}", t!("log.schedResume"));
                    self.set_paused(false);
                }
                _ => {
                    linfo!("{}", t!("log.schedSpeed", speed = if r.value == 0 { "∞".to_string() } else { format!("{}/s", util::fmt_bytes(r.value * 1024)) }));
                    let _ = self.set_speed_limit(r.value);
                }
            }
        }
    }

    /// Dónde escribir un artículo ya decodificado. No toca el disco: de eso se encarga su hilo.
    fn out_file(&self, t: &Task, dec: &YencDecoder) -> Slot {
        let mut st = self.st.lock();
        let Some(job) = st.jobs.iter_mut().find(|j| j.id == t.job_id) else { return Slot::Gone };
        let fi = t.file as usize;
        let f = &job.files[fi];
        // La posición y el tamaño los pone quien hizo la publicación. Con uno absurdo, el disco falla y la
        // descarga se para una y otra vez; así solo se pierde ese artículo.
        let max = f.bytes.saturating_mul(2).max(f.segments.len() as u64 * MAX_ARTICLE);
        if dec.offset().saturating_add(dec.data.len() as u64) > max {
            return Slot::Bad;
        }
        let real = f.yenc_name.clone().or_else(|| dec.name.clone());
        if let Some(h) = &f.handle {
            return Slot::File(h.clone());
        }
        // Si Nebula se cerró de golpe justo después de ponerle el nombre definitivo, sigue con ese.
        let renamed = real.as_deref().map(util::sanitize_filename).filter(|n| *n != f.name && !job.files.iter().any(|x| x.name == *n));
        let out = OutFile::new(
            job.work_dir.join(&f.name),
            renamed.map(|n| job.work_dir.join(n)),
            dec.total_size.filter(|&s| s <= max).unwrap_or(0),
            f.done_bytes > 0,
        );
        let f = &mut job.files[fi];
        f.yenc_name = real;
        f.handle = Some(out.clone());
        Slot::File(out)
    }

    pub fn write_error(self: &Arc<Self>, t: &Task, s: usize, gen: u64, err: std::io::Error) {
        let full = crate::disk::is_full(&err);
        if full {
            // Antes de devolver el artículo: que no lo coja otra conexión para nada.
            self.disk_full();
            // Un trabajo forzado baja aunque la cola esté en pausa: hay que pararlo a él.
            let mut st = self.st.lock();
            if let Some(job) = st.jobs.iter_mut().find(|j| j.id == t.job_id && j.priority >= crate::categories::PRIO_FORCE) {
                if job.status.is_download() {
                    job.status = JobStatus::Paused;
                    job.error = Some(t!("toast.diskFull"));
                }
            }
        }
        self.complete(t, s, gen, Outcome::Returned);
        if !full {
            let msg = t!("err.diskWrite", error = err);
            lerror!("{}", msg);
            let mut st = self.st.lock();
            let mut first = false;
            if let Some(job) = st.jobs.iter_mut().find(|j| j.id == t.job_id) {
                first = job.status.is_download();
                if first {
                    job.status = JobStatus::Paused;
                    job.error = Some(msg.clone());
                }
                // Al reanudar se abren otra vez: si el disco se ha desconectado, los de ahora ya no sirven.
                for f in job.files.iter_mut() {
                    f.handle = None;
                }
            }
            drop(st);
            if first {
                self.toast("error", msg);
            }
        }
    }

    /// No queda sitio en el disco: se pausa la cola y se avisa, una sola vez aunque fallen a la vez
    /// las escrituras de todas las conexiones.
    pub fn disk_full(&self) {
        if self.st.lock().paused {
            return;
        }
        lerror!("{}", t!("log.diskFull"));
        self.set_paused(true);
        self.toast("error", t!("toast.diskFull"));
    }

    pub fn server_ok(&self, s: usize) {
        let now = Instant::now();
        let mut st = self.st.lock();
        // Si no funcionaba ninguno, lo que ha vuelto es la conexión a internet: a los demás se les prueba
        // ya, y el tiempo que se les espera empieza ahora.
        let back = st.servers.iter().all(|r| r.down_since.is_some());
        if back {
            for r in st.servers.iter_mut().filter(|r| !r.auth_failed) {
                r.down_until = None;
                r.down_since = Some(now);
            }
        }
        if let Some(r) = st.servers.get_mut(s) {
            if r.last_error.is_some() {
                linfo!("{}", t!("log.reconnected", name = r.name));
            }
            r.fails = 0;
            r.down_until = None;
            r.down_since = None;
            r.last_answer = Some(now);
            r.last_error = None;
            r.auth_failed = false;
            r.auth_tries = 0;
        }
    }

    /// Apunta un fallo del servidor `s`; `took` es lo que duró el intento y `rejected`, si es que no
    /// nos ha dejado entrar. Devuelve cuánto esperar antes de seguir.
    pub fn server_error(&self, s: usize, gen: u64, e: &NntpError, took: Duration, rejected: Option<Rejection>) -> Duration {
        if gen != self.gen.load(Ordering::SeqCst) {
            return Duration::from_secs(1);
        }
        let msg = e.message();
        let now = Instant::now();
        let alive = self.timeout() + Duration::from_secs(5);
        let mut toast = None;
        {
            let mut st = self.st.lock();
            let Some(r) = st.servers.get_mut(s) else { return Duration::from_secs(5) };
            // Otras conexiones funcionan: se sigue con ellas (conns.rs prueba otra más adelante).
            if let Some(Rejection { alone: false, first }) = rejected {
                if first {
                    lwarn!("{}", t!("log.connLimit", name = r.name, error = msg));
                }
                return Duration::from_secs(1);
            }
            let changed = r.last_error.as_deref() != Some(msg.as_str());
            // Una conexión que no se abre no dice nada del servidor si por las demás está llegando algo.
            // Esta espera un poco antes de volver a probar, y las otras siguen.
            let healthy = r.counters.connected.load(Ordering::Relaxed) > 0 && r.last_answer.is_some_and(|t| now.duration_since(t) < alive);
            if healthy && rejected.is_none() {
                if changed {
                    lwarn!("{}: {}", r.name, msg);
                    r.last_error = Some(msg);
                }
                return Duration::from_secs(10);
            }
            r.last_error = Some(msg.clone());
            r.fails += 1;
            match e {
                NntpError::Auth(_) => {
                    if !r.auth_failed {
                        lerror!("{}: {}", r.name, msg);
                        toast = Some(format!("{}: {}", r.name, msg));
                    }
                    r.auth_failed = true;
                    // Puede ser algo pasajero del proveedor, así que se vuelve a probar; poco y cada
                    // vez más espaciado, que insistir con una contraseña mala bloquea la cuenta.
                    let mins = [1, 5, 15, 30][(r.auth_tries as usize).min(3)];
                    r.auth_tries += 1;
                    r.down(now, Duration::from_secs(mins * 60));
                    linfo!("{}", t!("log.authRetry", name = r.name, n = mins));
                }
                NntpError::TooMany(_) => {
                    // No entra ninguna: las usa otro equipo, o el servidor aún cuenta las de antes. Se
                    // le espera un poco (conns.rs decide cuándo volver a probar) antes de darlo por
                    // caído y dejar paso a los de respaldo.
                    if changed {
                        lwarn!("{}: {}", r.name, msg);
                    }
                    if r.fails >= 4 {
                        let secs = (15u64 << r.fails.min(5)).min(300);
                        r.down(now, Duration::from_secs(secs));
                    }
                }
                _ => {
                    if changed {
                        lwarn!("{}: {}", r.name, msg);
                    }
                    // Un intento que se queda esperando vale por tres: que entren ya los de respaldo.
                    let fails = r.fails;
                    if took >= Duration::from_secs(10) {
                        r.fails = r.fails.max(3);
                    }
                    if r.fails >= 3 {
                        let secs = (10u64 << (r.fails - 3).min(5)).min(300);
                        r.down(now, Duration::from_secs(secs));
                        if fails <= 3 {
                            toast = Some(t!("toast.cantConnect", name = r.name, error = msg));
                        }
                    }
                }
            }
        }
        if let Some(t) = toast {
            self.toast("error", t);
        }
        Duration::from_secs(3)
    }

    // ---- Cola ----

    pub fn register_pending(&self, raw: Vec<u8>, name_hint: &str, strong_hint: bool, source: String) -> Result<NzbPreview, String> {
        let nzb = nzb::parse(&raw)?;
        let hint = name_hint
            .trim()
            .trim_end_matches(".gz")
            .trim_end_matches(".GZ")
            .trim_end_matches(".nzb")
            .trim_end_matches(".NZB")
            .trim()
            .to_string();
        let fallback = || {
            nzb.files
                .iter()
                .find(|f| !f.is_par2())
                .map(|f| f.filename.split('.').next().unwrap_or(&f.filename).to_string())
                .unwrap_or_else(|| t!("job.defaultName"))
        };
        let raw_name = if strong_hint && !hint.is_empty() {
            hint.clone()
        } else if let Some(t) = &nzb.title {
            t.clone()
        } else if !hint.is_empty() {
            hint.clone()
        } else {
            fallback()
        };
        let (name, pw_in_name) = util::split_password(&raw_name);
        let name = util::sanitize_filename(&name);
        let password = nzb.password.clone().or(pw_in_name);

        let settings = self.settings.read().clone();
        let par2_bytes: u64 = nzb.files.iter().filter(|f| f.is_par2()).map(|f| f.bytes).sum();
        let total: u64 = nzb.files.iter().map(|f| f.bytes).sum();
        let mut groups: Vec<String> = Vec::new();
        for f in &nzb.files {
            for g in &f.groups {
                if !groups.contains(g) && groups.len() < 6 {
                    groups.push(g.clone());
                }
            }
        }
        let oldest = nzb.files.iter().map(|f| f.date).filter(|d| *d > 0).min().unwrap_or(0);
        let retention_warning = if oldest > 0 {
            let age_days = util::now_secs().saturating_sub(oldest) / 86400;
            let ret = settings.servers.iter().filter(|s| s.enabled).map(|s| s.retention_days).max().unwrap_or(0);
            if ret > 0 && age_days as u32 > ret {
                Some(t!("warn.retention", age = age_days, days = ret))
            } else {
                None
            }
        } else {
            None
        };
        let archive_re = regex::Regex::new(r"(?i)\.(rar|r\d{2}|7z|zip|\d{3})$").unwrap();
        let preview = NzbPreview {
            token: util::new_id(),
            name: name.clone(),
            source: source.clone(),
            password,
            total_bytes: total,
            data_bytes: total - par2_bytes,
            par2_bytes,
            par2_blocks: nzb.files.iter().filter_map(|f| f.vol_blocks()).sum(),
            file_count: nzb.files.len(),
            segment_count: nzb.files.iter().map(|f| f.segments.len()).sum(),
            has_archives: nzb.files.iter().any(|f| archive_re.is_match(&f.filename)),
            groups,
            oldest_post: oldest,
            files: nzb
                .files
                .iter()
                .take(400)
                .map(|f| PreviewFile { name: f.filename.clone(), bytes: f.bytes, par2: f.is_par2() })
                .collect(),
            default_dir: settings.download_dir.clone(),
            retention_warning,
        };
        self.st
            .lock()
            .pending
            .insert(preview.token.clone(), PendingNzb { nzb, raw, name, created: Instant::now(), indexer: None });
        Ok(preview)
    }

    /// Anota de qué indexador viene un NZB pendiente de añadir.
    pub fn set_pending_indexer(&self, token: &str, indexer: String) {
        if let Some(p) = self.st.lock().pending.get_mut(token) {
            p.indexer = Some(indexer);
        }
    }

    /// NZB ya descargado de una vista previa (para guardarlo sin volver a pedirlo).
    pub fn pending_nzb(&self, token: &str) -> Option<(Vec<u8>, String)> {
        let st = self.st.lock();
        st.pending.get(token).map(|p| (p.raw.clone(), p.name.clone()))
    }

    pub fn discard_pending(&self, token: &str) {
        self.st.lock().pending.remove(token);
    }

    /// Carpeta temporal de un trabajo. Lleva su id: dos descargas con el mismo nombre no la comparten.
    fn work_dir_for(&self, dest: &Path, name: &str, id: &str) -> PathBuf {
        let inc = self.settings.read().incomplete_dir.trim().to_string();
        let base = if inc.is_empty() { dest.join(crate::postproc::INCOMPLETE) } else { PathBuf::from(inc) };
        base.join(format!("{}.{}", util::clip_name(name, 100, 160).trim_end_matches(['.', ' ']), &id[..8]))
    }

    /// Nombre de una descarga igual en la cola o ya completada, si la hay.
    pub fn find_duplicate(&self, name: &str, fingerprint: &str) -> Option<String> {
        let key = util::dup_key(name);
        let same = |n: &str, fp: &str| (!key.is_empty() && util::dup_key(n) == key) || (!fingerprint.is_empty() && fp == fingerprint);
        let st = self.st.lock();
        st.jobs
            .iter()
            .filter(|j| !j.pp_only)
            .find(|j| same(&j.name, &j.x.fingerprint))
            .map(|j| j.name.clone())
            .or_else(|| st.history.iter().filter(|h| h.status == "completed").find(|h| same(&h.name, &h.fingerprint)).map(|h| h.name.clone()))
    }

    pub fn add_job(self: &Arc<Self>, req: AddRequest) -> Result<String, String> {
        self.try_add(req).map_err(|r| r.error)
    }

    pub fn try_add(self: &Arc<Self>, req: AddRequest) -> Result<String, Refused> {
        let token = req.token.clone();
        let pending = self.st.lock().pending.remove(&token).ok_or_else(|| t!("err.previewExpiredReAdd"))?;
        let added = self.add_pending(&pending, req);
        if added.is_err() {
            // No se ha añadido: el NZB ya está bajado, que se pueda corregir y volver a intentarlo.
            self.st.lock().pending.insert(token, pending);
        }
        added
    }

    fn add_pending(self: &Arc<Self>, pending: &PendingNzb, req: AddRequest) -> Result<String, Refused> {
        // La categoría pone lo que la petición no trae: carpeta, método, prioridad y post-procesado.
        let cat = crate::categories::resolve(&self.settings.read(), req.category.as_deref(), &req.newznab);
        let dest = if req.dest_dir.trim().is_empty() { cat.dest_dir.clone() } else { PathBuf::from(req.dest_dir.trim()) };
        let req = AddRequest {
            via: req.via.filter(|v| !v.trim().is_empty()).or(cat.via.clone()),
            options: Some(req.options.clone().unwrap_or(cat.options.clone())),
            priority: Some(crate::categories::clamp_priority(req.priority.unwrap_or(cat.priority))),
            ..req
        };
        let name = if req.name.trim().is_empty() { pending.name.clone() } else { util::sanitize_filename(req.name.trim()) };
        let fingerprint = nzb::fingerprint(&pending.nzb);
        let (dup_action, unwanted_action, unwanted, precheck) = {
            let s = self.settings.read();
            (s.duplicate_action.clone(), s.unwanted_action.clone(), s.unwanted_extensions.clone(), s.precheck)
        };
        let mut notes: Vec<String> = Vec::new();
        let mut force_pause = false;
        if !req.force && dup_action != "off" {
            if let Some(other) = self.find_duplicate(&name, &fingerprint) {
                lwarn!("{}", t!("log.duplicate", name = name, other = other));
                match dup_action.as_str() {
                    "skip" => return Err(Refused { error: t!("err.duplicate", name = other), rejected: true }),
                    "pause" => force_pause = true,
                    _ => {}
                }
                notes.push(t!("warn.duplicate", name = other));
            }
        }
        let bad: Vec<String> = if unwanted_action == "off" {
            Vec::new()
        } else {
            pending.nzb.files.iter().map(|f| f.filename.clone()).filter(|n| util::has_extension(n, &unwanted)).collect()
        };
        if !bad.is_empty() {
            let list = bad.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
            lwarn!("{}", t!("log.unwanted", name = name, files = list));
            match unwanted_action.as_str() {
                "fail" => return Err(Refused { error: t!("err.unwanted", files = list), rejected: true }),
                "skip" => notes.push(t!("warn.unwantedSkipped", files = list)),
                _ => notes.push(t!("warn.unwanted", files = list)),
            }
        }
        std::fs::create_dir_all(&dest)
            .map_err(|e| t!("err.createDest", path = dest.display(), error = e))?;
        let id = util::new_id();
        let nzb_path = self.paths.nzb.join(format!("{}.nzb", id));
        write_atomic(&nzb_path, &pending.raw).map_err(|e| t!("err.saveNzb", error = e))?;
        let work_dir = self.work_dir_for(&dest, &name, &id);
        let password = req.password.filter(|p| !p.trim().is_empty());
        let options = req.options.clone().unwrap_or_default();
        let via = crate::debrid_job::resolve(&self.settings.read(), req.via.as_deref());
        let via_label = via.as_ref().map(|(c, _)| format!(" ({})", t!("log.via", name = c.label()))).unwrap_or_default();
        let mut job = match via {
            Some((cfg, auto)) => {
                let estimate = pending.nzb.files.iter().filter(|f| !f.is_par2()).map(|f| f.bytes).sum();
                Job::new_debrid(id.clone(), name.clone(), nzb_path, dest, work_dir, password, options, DebridJob::new(&cfg, auto, estimate))
            }
            None => Job::build(id.clone(), name.clone(), nzb_path, dest, work_dir, password, options, &pending.nzb),
        };
        let pin = if job.debrid.is_none() { pinned_server(&self.settings.read(), req.via.as_deref()) } else { None };
        let via_label = match &pin {
            Some((_, n)) => format!(" ({})", t!("log.via", name = n)),
            None => via_label,
        };
        if let Some((sid, sname)) = pin {
            job.server = Some(sid);
            job.server_name = Some(sname);
        }
        if req.paused || force_pause {
            job.status = JobStatus::Paused;
        }
        job.x.fingerprint = fingerprint;
        if !notes.is_empty() {
            job.warning = Some(notes.join(" "));
        }
        if job.debrid.is_none() {
            if unwanted_action == "skip" && !bad.is_empty() {
                job.hold(&unwanted);
            }
            if precheck {
                job.start_check();
            }
        }
        job.indexer = pending.indexer.clone();
        job.category = cat.category.clone();
        job.priority = req.priority.unwrap_or(crate::categories::PRIO_NORMAL);
        let empty = job.download_done();
        {
            let mut st = self.st.lock();
            let pos = queue_position(&st.jobs, job.priority, req.top);
            st.jobs.insert(pos, job);
        }
        let cat_label = if crate::categories::is_default(&cat.category) { String::new() } else { format!(" [{}]", cat.category) };
        linfo!("{}{}{}", t!("log.added", name = name), cat_label, via_label);
        crate::finish::on_job_added(self);
        self.save_queue();
        self.work.notify_waiters();
        self.debrid_schedule();
        if empty && !req.paused {
            self.start_pp(id.clone());
        }
        Ok(id)
    }

    pub fn set_paused(&self, paused: bool) {
        self.st.lock().paused = paused;
        if !paused {
            self.work.notify_waiters();
        }
        linfo!("{}", if paused { t!("log.queuePaused") } else { t!("log.queueResumed") });
        self.platform.tray_paused(paused);
        self.save_queue();
    }

    pub fn pause_job(&self, id: &str) {
        let mut st = self.st.lock();
        if let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) {
            if j.status.is_download() {
                j.status = JobStatus::Paused;
                j.speedo.reset();
            }
        }
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn resume_job(self: &Arc<Self>, id: &str) {
        let mut start = false;
        {
            let mut st = self.st.lock();
            if let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) {
                if j.status == JobStatus::Paused {
                    j.error = None;
                    if j.download_done() {
                        j.status = JobStatus::Verifying;
                        start = true;
                    } else {
                        j.status = JobStatus::Queued;
                    }
                }
            }
        }
        self.dirty.store(true, Ordering::Relaxed);
        self.work.notify_waiters();
        self.debrid_schedule();
        if start {
            self.start_pp(id.to_string());
        }
    }

    pub fn remove_job(&self, id: &str, delete_files: bool) {
        let job = {
            let mut st = self.st.lock();
            let Some(pos) = st.jobs.iter().position(|j| j.id == id) else { return };
            st.jobs.remove(pos)
        };
        job.cancel.cancel();
        self.debrid_forget(&job);
        linfo!("{}", t!("log.removed", name = job.name));
        let staging = crate::postproc::staging_dir(&job.dest_dir, &job.work_dir);
        // Lo que se haya extraído no es más que una copia de lo descargado, salvo a mitad de la entrega.
        let keep = !delete_files && job.x.moving.is_some();
        let mut dirs = if keep { Vec::new() } else { vec![staging] };
        if delete_files {
            dirs.push(job.work_dir.clone());
        }
        self.forget_files(&[job.nzb_path.clone()], dirs);
        self.save_queue();
    }

    /// Borra los NZB y las carpetas temporales de descargas que ya no están ni en la cola ni en el
    /// historial. Si otra usa la misma carpeta (pasaba con el mismo nombre hasta la 1.13.2), se queda.
    fn forget_files(&self, nzbs: &[PathBuf], mut dirs: Vec<PathBuf>) {
        for n in nzbs {
            let _ = std::fs::remove_file(n);
            let _ = std::fs::remove_file(parts_file(n));
        }
        {
            let st = self.st.lock();
            let jobs = st.jobs.iter().map(|j| (j.work_dir.as_path(), j.dest_dir.as_path()));
            let used: Vec<(&Path, &Path)> = jobs.chain(st.history.iter().map(|h| (Path::new(&h.work_dir), Path::new(&h.dest_dir)))).collect();
            dirs.retain(|d| d.parent().is_some() && !used.iter().any(|(work, dest)| *work == d || dest.starts_with(d)));
        }
        if dirs.is_empty() {
            return;
        }
        std::thread::spawn(move || {
            // Que dé tiempo a que se cierren los archivos y acaben par2 y 7-Zip.
            std::thread::sleep(Duration::from_millis(500));
            for d in dirs {
                util::remove_dir_retry(&d);
                crate::postproc::drop_incomplete(&d);
            }
        });
    }

    pub fn move_job(&self, id: &str, to: usize) {
        let mut st = self.st.lock();
        let Some(pos) = st.jobs.iter().position(|j| j.id == id) else { return };
        let job = st.jobs.remove(pos);
        let to = to.min(st.jobs.len());
        st.jobs.insert(to, job);
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// Cambia la prioridad de un trabajo y lo recoloca en la cola según ella.
    pub fn set_job_priority(&self, id: &str, priority: i32) -> bool {
        let priority = crate::categories::clamp_priority(priority);
        {
            let mut st = self.st.lock();
            let Some(pos) = st.jobs.iter().position(|j| j.id == id) else { return false };
            let mut job = st.jobs.remove(pos);
            let changed = job.priority != priority;
            job.priority = priority;
            let to = if changed { queue_position(&st.jobs, priority, false) } else { pos.min(st.jobs.len()) };
            st.jobs.insert(to, job);
        }
        self.dirty.store(true, Ordering::Relaxed);
        self.work.notify_waiters();
        true
    }

    /// Cambia la categoría de un trabajo de la cola (no mueve lo ya descargado).
    pub fn set_job_category(&self, id: &str, category: &str) -> bool {
        let name = crate::categories::canonical(&self.settings.read(), Some(category));
        let mut st = self.st.lock();
        let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) else { return false };
        j.category = name;
        self.dirty.store(true, Ordering::Relaxed);
        true
    }

    pub fn job_files(&self, id: &str) -> Vec<FileView> {
        let st = self.st.lock();
        st.jobs
            .iter()
            .find(|j| j.id == id)
            .map(|j| {
                j.files
                    .iter()
                    .map(|f| FileView {
                        name: f.name.clone(),
                        bytes: f.bytes,
                        done: f.done_bytes,
                        failed: f.failed_bytes,
                        segments: f.segments.len(),
                        failed_segs: f.failed_segs,
                        held: f.held,
                        par2: f.is_par2,
                        complete: f.complete,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Libera volúmenes PAR2 retenidos para cubrir los `needed` bloques que le faltan al juego `set`, que en
    /// disco tiene los archivos `names`. Devuelve false si no hay suficientes. `block_size` (el que informa
    /// par2) sirve para estimar los bloques de los volúmenes ofuscados, cuyo nombre no dice cuántos traen;
    /// sin él se liberan todos los retenidos. No los empieza a bajar: eso es `back_to_download`.
    pub fn unhold_vols(&self, id: &str, set: SetId, names: &[String], needed: u32, block_size: Option<u64>) -> bool {
        let mut st = self.st.lock();
        let Some(job) = st.jobs.iter_mut().find(|j| j.id == id) else { return false };
        // Los de este juego se reconocen por el nombre. Con nombres aleatorios no se sabe de cuál son:
        // valen todos los que no sean, por su nombre, de otro.
        let base = |f: &JobFile| nzb::par2_base(&f.subject);
        let (own, others): (Vec<&JobFile>, Vec<&JobFile>) = job.files.iter().filter(|f| f.is_par2 && !f.held).partition(|f| names.contains(&f.name));
        let own: HashSet<String> = own.into_iter().map(base).collect();
        let others: HashSet<String> = others.into_iter().map(base).collect();
        let reserve: Vec<usize> = (0..job.files.len()).filter(|&i| job.files[i].held && job.files[i].is_vol).collect();
        let mut held: Vec<usize> = reserve.iter().copied().filter(|&i| own.contains(&base(&job.files[i]))).collect();
        if held.is_empty() {
            held = reserve.into_iter().filter(|&i| !others.contains(&base(&job.files[i]))).collect();
        }
        let blocks_of = |f: &JobFile| -> Option<u32> {
            if f.vol_blocks > 0 {
                return Some(f.vol_blocks);
            }
            // Estimación a la baja: cada bloque va en un paquete con 68 bytes de cabecera, y el
            // tamaño del NZB incluye la sobrecarga de yEnc. Si se queda corta, par2 pedirá más.
            let bs = block_size.filter(|&b| b > 0)?;
            Some(((f.bytes * 97 / 100) / (bs + 68)).max(1).min(u32::MAX as u64) as u32)
        };
        let estimates: Vec<Option<u32>> = held.iter().map(|&i| blocks_of(&job.files[i])).collect();
        let exact = held.iter().all(|&i| job.files[i].vol_blocks > 0);
        let available: u32 = estimates.iter().map(|b| b.unwrap_or(0)).fold(0u32, |a, b| a.saturating_add(b));
        if held.is_empty() || (exact && available < needed) {
            return false;
        }
        let target = (needed.saturating_add(needed / 20 + 1)).min(available);
        let chosen: Vec<usize> = if estimates.iter().any(|b| b.is_none()) || available < needed {
            // Sin forma de saber cuántos bloques traen: se bajan todos.
            held.clone()
        } else {
            let est = |i: usize| blocks_of(&job.files[i]).unwrap_or(0);
            held.sort_by_key(|&i| est(i));
            // Primero el volumen más pequeño que cubra todo; si no existe, se acumulan.
            if let Some(&one) = held.iter().find(|&&i| est(i) >= target) {
                vec![one]
            } else {
                let mut acc = 0u32;
                let mut v = Vec::new();
                for &i in held.iter().rev() {
                    if acc >= target {
                        break;
                    }
                    acc = acc.saturating_add(est(i));
                    v.push(i);
                }
                v
            }
        };
        let blocks = chosen.iter().map(|&i| blocks_of(&job.files[i]).unwrap_or(0)).fold(0u32, |a, b| a.saturating_add(b));
        if !job.x.repair_next.contains(&set) {
            job.x.repair_next.push(set);
        }
        for i in chosen {
            job.release(i);
        }
        linfo!("{}", t!("log.par2Extra", name = job.name, n = blocks));
        true
    }

    /// De los juegos PAR2 de los que no ha llegado nada que sirva para verificar, libera el volumen más
    /// pequeño, que también trae el índice. `known`: archivos en disco de los juegos que ya se pueden usar.
    /// Devuelve si ha liberado alguno.
    pub fn release_index(&self, id: &str, known: &[String]) -> bool {
        let mut st = self.st.lock();
        let Some(job) = st.jobs.iter_mut().find(|j| j.id == id) else { return false };
        let bases: HashSet<String> =
            job.files.iter().filter(|f| known.contains(&f.name)).flat_map(|f| [nzb::par2_base(&f.subject), nzb::par2_base(&f.name)]).collect();
        let chosen = smallest_vols(&job.files, |f| !bases.contains(&nzb::par2_base(&f.subject)), known.is_empty());
        for &i in &chosen {
            linfo!("{}", t!("log.par2Index", name = job.name, file = job.files[i].name));
            job.release(i);
        }
        !chosen.is_empty()
    }

    /// Sale del post-procesado porque hay que bajar algo más. Al acabar vuelve a entrar.
    pub fn back_to_download(self: &Arc<Self>, id: &str) {
        let done = {
            let mut st = self.st.lock();
            let Some(job) = st.jobs.iter_mut().find(|j| j.id == id) else { return };
            job.status = JobStatus::Queued;
            job.post = None;
            // No debería pasar, pero un trabajo en la cola sin nada que bajar se quedaría ahí para siempre.
            job.download_done()
        };
        self.save_queue();
        self.work.notify_waiters();
        self.debrid_schedule();
        if done {
            self.start_pp(id.to_string());
        }
    }

    // ---- Post-procesado ----

    pub fn start_pp(self: &Arc<Self>, id: String) {
        {
            let mut st = self.st.lock();
            if let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) {
                if !j.status.is_pp() {
                    j.status = JobStatus::Verifying;
                }
                if j.post.is_none() {
                    j.post = Some(PostInfo { stage: "waiting".into(), ..Default::default() });
                }
            }
        }
        let e = self.clone();
        crate::rt::spawn(async move { crate::postproc::run(e, id).await });
    }

    pub fn pp_context(&self, id: &str) -> Option<crate::postproc::PpCtx> {
        let (par2, sevenzip, deobfuscate, extra_passwords, unwanted, unwanted_action) = {
            let s = self.settings.read();
            (
                crate::tools::resolve(&s, &self.paths.tools, crate::tools::Tool::Par2),
                crate::tools::resolve(&s, &self.paths.tools, crate::tools::Tool::SevenZip),
                s.deobfuscate,
                s.extra_passwords.clone(),
                s.unwanted_extensions.clone(),
                s.unwanted_action.clone(),
            )
        };
        let st = self.st.lock();
        let j = st.jobs.iter().find(|j| j.id == id)?;
        Some(crate::postproc::PpCtx {
            id: j.id.clone(),
            name: j.name.clone(),
            work_dir: j.work_dir.clone(),
            staging: crate::postproc::staging_dir(&j.dest_dir, &j.work_dir),
            dest_dir: j.dest_dir.clone(),
            password: j.password.clone(),
            options: j.options.clone(),
            pp_only: j.pp_only,
            salvage: j.x.salvage,
            damaged: j.damaged(),
            expected: if j.x.touched { Vec::new() } else { j.files.iter().filter(|f| !f.held && f.done_bytes > 0).map(|f| f.name.clone()).collect() },
            total: j.total_bytes,
            verified: j.x.verified.clone(),
            repair_next: j.x.repair_next.clone(),
            moving: j.x.moving.clone(),
            cancel: j.cancel.clone(),
            par2,
            sevenzip,
            deobfuscate,
            extra_passwords,
            unwanted,
            unwanted_action,
        })
    }

    fn with_job<R>(&self, id: &str, f: impl FnOnce(&mut Job) -> R) -> Option<R> {
        self.st.lock().jobs.iter_mut().find(|j| j.id == id).map(f)
    }

    /// Los juegos PAR2 que ya están comprobados: si hay que volver, no se miran otra vez.
    pub fn set_verified(&self, id: &str, sets: Vec<SetId>) {
        self.with_job(id, |j| {
            j.x.repair_next.retain(|s| !sets.contains(s));
            j.x.verified = sets;
        });
    }

    /// par2 va a reparar: puede cambiar nombres en la carpeta temporal.
    pub fn mark_touched(&self, id: &str) {
        if self.with_job(id, |j| !std::mem::replace(&mut j.x.touched, true)) == Some(true) {
            self.save_queue();
        }
    }

    /// Archivos de la carpeta temporal que han cambiado de nombre (de, a).
    pub fn renamed(&self, id: &str, names: Vec<(String, String)>) {
        if names.is_empty() {
            return;
        }
        self.with_job(id, |j| {
            for f in &mut j.files {
                if let Some((_, to)) = names.iter().find(|(from, _)| *from == f.name) {
                    f.name = to.clone();
                }
            }
        });
        // Ya, y no dentro de unos segundos: con los nombres de antes se darían por desaparecidos.
        self.save_queue();
    }

    /// Archivos descargados que ya no están en la carpeta temporal: se vuelven a pedir. La segunda vez que
    /// pasa se dan por perdidos y los devuelve.
    pub fn redo_files(&self, id: &str, names: &[String]) -> Option<Vec<Damage>> {
        self.with_job(id, |j| {
            let gone: Vec<usize> = (0..j.files.len()).filter(|&i| names.contains(&j.files[i].name)).collect();
            if std::mem::replace(&mut j.x.redone, true) {
                return Some(gone.iter().map(|&i| &j.files[i]).map(|f| Damage { name: f.name.clone(), bytes: f.bytes, articles: f.segments.len() as u32 }).collect());
            }
            for i in gone {
                j.redo_file(i);
            }
            j.recount();
            None
        })
        .unwrap_or_else(|| Some(Vec::new()))
    }

    /// Empieza la entrega al destino. Se guarda antes de mover nada.
    pub fn set_moving(&self, id: &str, m: Moving) {
        self.with_job(id, |j| j.x.moving = Some(m));
        self.save_queue();
    }

    pub fn is_moving(&self, id: &str) -> bool {
        self.with_job(id, |j| j.x.moving.is_some()).unwrap_or(false)
    }

    /// Siguiente archivo comprimido listo para extraer durante la descarga. Si no hay ninguno,
    /// la extracción directa de este trabajo termina.
    pub fn next_unpack(&self, id: &str) -> Option<(crate::postproc::ArchiveSet, crate::postproc::PpCtx)> {
        let set = {
            let mut st = self.st.lock();
            let job = st.jobs.iter_mut().find(|j| j.id == id)?;
            let set = if job.status.is_download() && !job.cancel.is() && job.options.extract { job.ready_archive() } else { None };
            match &set {
                Some(s) => job.x.unpack_tried.push(util::file_name(&s.first)),
                None => job.x.unpacking = false,
            }
            set
        }?;
        match self.pp_context(id) {
            Some(ctx) => Some((set, ctx)),
            None => {
                self.unpack_stop(id);
                None
            }
        }
    }

    fn unpack_stop(&self, id: &str) {
        if let Some(job) = self.st.lock().jobs.iter_mut().find(|j| j.id == id) {
            job.x.unpacking = false;
        }
    }

    pub fn unpack_done(&self, id: &str, first: String) {
        self.with_job(id, |j| j.x.unpacked.push(first));
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn is_unpacking(&self, id: &str) -> bool {
        self.st.lock().jobs.iter().any(|j| j.id == id && j.x.unpacking)
    }

    /// Lo extraído durante la descarga: el primer volumen de cada comprimido.
    pub fn unpacked(&self, id: &str) -> Vec<String> {
        self.with_job(id, |j| j.x.unpacked.clone()).unwrap_or_default()
    }

    pub fn set_stage(&self, id: &str, status: JobStatus, stage: &str, percent: f64, speed: u64, detail: &str) {
        let mut st = self.st.lock();
        if let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) {
            j.status = status;
            j.post = Some(PostInfo {
                stage: stage.to_string(),
                percent: percent.clamp(0.0, 100.0),
                speed,
                detail: detail.to_string(),
            });
        }
    }

    fn history_from(job: &Job, status: &str) -> HistoryEntry {
        let now = util::now_secs();
        let secs = job.started_at.map(|s| now.saturating_sub(s)).unwrap_or(0);
        HistoryEntry {
            id: job.id.clone(),
            name: job.name.clone(),
            status: status.into(),
            size: job.total_bytes,
            dest: job.final_dir().to_string_lossy().to_string(),
            dest_dir: job.dest_dir.to_string_lossy().to_string(),
            work_dir: job.work_dir.to_string_lossy().to_string(),
            nzb_path: job.nzb_path.to_string_lossy().to_string(),
            error: None,
            warning: job.warning.clone(),
            failed_stage: None,
            can_retry_extract: false,
            password: job.password.clone(),
            options: job.options.clone(),
            added_at: job.added_at,
            completed_at: now,
            download_secs: secs,
            avg_speed: if secs > 0 { job.done_bytes / secs } else { 0 },
            via: Some(match (&job.debrid, &job.server) {
                (Some(d), _) => d.provider.clone(),
                (None, Some(srv)) => format!("nntp:{}", srv),
                (None, None) => "nntp".into(),
            }),
            via_name: job.debrid.as_ref().map(|d| d.label.clone()).or_else(|| job.server_name.clone()),
            stats_id: Some(job.stats_id.clone()),
            indexer: job.indexer.clone(),
            category: job.category.clone(),
            fingerprint: job.x.fingerprint.clone(),
            output: None,
            disk_full: false,
            bad_data: false,
            missing: job.failed_segs,
            moving: job.x.moving.clone(),
        }
    }

    fn push_history(&self, entry: HistoryEntry) {
        let limit = self.settings.read().history_limit.max(10) as usize;
        let removed: Vec<HistoryEntry> = {
            let mut st = self.st.lock();
            st.history.insert(0, entry);
            if st.history.len() > limit {
                st.history.split_off(limit)
            } else {
                Vec::new()
            }
        };
        self.forget_history(removed);
        self.save_history();
        bus::emit(Event::History);
        crate::remote::publish_history();
    }

    /// Descargas que salen del historial: ya no se podrán reintentar, así que lo que las fallidas tienen en
    /// la carpeta temporal (pueden ser muchos GB) se quedaría ahí para siempre.
    fn forget_history(&self, entries: Vec<HistoryEntry>) {
        let nzbs: Vec<PathBuf> = entries.iter().map(|h| PathBuf::from(&h.nzb_path)).collect();
        let dirs = entries.iter().filter(|h| h.status == "failed").flat_map(|h| [PathBuf::from(&h.work_dir), h.staging()]).collect();
        self.forget_files(&nzbs, dirs);
    }

    pub fn finish_job(&self, id: &str, done: Delivered) {
        let job = {
            let mut st = self.st.lock();
            let Some(pos) = st.jobs.iter().position(|j| j.id == id) else { return };
            st.jobs.remove(pos)
        };
        let mut entry = Self::history_from(&job, "completed");
        entry.dest = done.dir.to_string_lossy().to_string();
        entry.output = done.output.map(|p| p.to_string_lossy().to_string());
        entry.moving = None;
        entry.warning = match (entry.warning.take(), done.warning.clone()) {
            (Some(a), Some(b)) => Some(format!("{} {}", a, b)),
            (a, b) => b.or(a),
        };
        let _ = std::fs::remove_file(parts_file(&job.nzb_path));
        self.debrid_forget(&job);
        linfo!("{}{}", t!("log.completed", name = job.name), done.warning.map(|w| format!(" ({})", t!("log.warning", detail = w))).unwrap_or_default());
        if self.settings.read().notify_complete {
            self.notify_os(&t!("notify.completed"), &job.name);
        }
        self.toast("success", t!("log.completed", name = job.name));
        self.record_stats(&job, &entry);
        crate::finish::on_job(self, &job, &entry, true);
        self.push_history(entry);
        self.save_queue();
    }

    pub fn fail_job(&self, id: &str, f: Failure) {
        let job = {
            let mut st = self.st.lock();
            let Some(pos) = st.jobs.iter().position(|j| j.id == id) else { return };
            st.jobs.remove(pos)
        };
        job.cancel.cancel();
        self.debrid_forget(&job);
        // Qué está ya bajado, para que «Reintentar» solo pida lo que falta.
        if !job.pp_only && job.debrid.is_none() {
            let parts = SavedParts { files: job.saved_files(true), touched: job.x.touched };
            if let Ok(data) = serde_json::to_vec(&parts) {
                let _ = write_atomic(&parts_file(&job.nzb_path), &data);
            }
        }
        let mut entry = Self::history_from(&job, "failed");
        entry.error = Some(f.error.clone());
        entry.failed_stage = Some(f.stage.into());
        entry.can_retry_extract = f.retry_extract;
        entry.disk_full = f.full;
        entry.bad_data = f.bad_data && job.failed_segs == 0;
        lerror!("{}", t!("log.failed", name = job.name, error = f.error));
        if self.settings.read().notify_failed {
            self.notify_os(&t!("notify.failed"), &format!("{}: {}", job.name, f.error));
        }
        self.toast("error", format!("{}: {}", job.name, f.error));
        self.record_stats(&job, &entry);
        crate::finish::on_job(self, &job, &entry, false);
        self.push_history(entry);
        self.save_queue();
    }

    // ---- Estadísticas ----

    fn record_stats(&self, job: &Job, entry: &HistoryEntry) {
        let rec = StatRecord::from_history(entry, job.server_use.clone());
        let mut list = self.stats.lock();
        stats::upsert(&mut list, rec);
        stats::save(&self.paths, &list);
    }

    pub fn stats(&self) -> Vec<StatRecord> {
        self.stats.lock().clone()
    }

    /// Anota una petición a un indexador (se guarda en disco cada pocos segundos).
    pub fn record_indexer(&self, ev: IndexerEvent) {
        stats::push_indexer(&mut self.indexer_stats.lock(), ev);
        self.indexer_dirty.store(true, Ordering::Relaxed);
    }

    pub fn indexer_stats(&self) -> Vec<IndexerEvent> {
        self.indexer_stats.lock().clone()
    }

    fn save_indexer_stats(&self) {
        if self.indexer_dirty.swap(false, Ordering::Relaxed) {
            let events = self.indexer_stats.lock().clone();
            stats::save_indexer(&self.paths, &events);
            bus::emit(Event::Stats);
        }
    }

    // ---- Historial ----

    pub fn history(&self) -> Vec<HistoryEntry> {
        self.st.lock().history.clone()
    }

    pub fn remove_history(&self, id: &str, delete_files: bool) {
        let entry = {
            let mut st = self.st.lock();
            let Some(pos) = st.history.iter().position(|h| h.id == id) else { return };
            st.history.remove(pos)
        };
        if delete_files {
            self.forget_history(vec![entry]);
        } else {
            self.forget_files(&[PathBuf::from(&entry.nzb_path)], Vec::new());
        }
        self.save_history();
    }

    pub fn clear_history(&self, only_completed: bool) {
        let removed: Vec<HistoryEntry> = {
            let mut st = self.st.lock();
            let (keep, rem): (Vec<_>, Vec<_>) =
                st.history.drain(..).partition(|h| only_completed && h.status != "completed");
            st.history = keep;
            rem
        };
        self.forget_history(removed);
        self.save_history();
    }

    /// Vuelve a intentar una descarga aprovechando lo que ya está bajado: solo se piden los artículos que
    /// faltaban. Si lo descargado no servía, o ya no está, empieza de cero.
    pub fn retry_history(self: &Arc<Self>, id: &str) -> Result<String, String> {
        let entry = {
            let st = self.st.lock();
            st.history.iter().find(|h| h.id == id).cloned().ok_or_else(|| t!("err.historyNotFound"))?
        };
        let old_work = PathBuf::from(&entry.work_dir);
        // Solo le faltaba llegar al destino.
        if entry.moving.is_some() && (old_work.exists() || entry.staging().exists()) {
            return self.retry_pp(entry, None);
        }
        let raw = std::fs::read(&entry.nzb_path).map_err(|_| t!("err.nzbGone"))?;
        let nzb = nzb::parse(&raw)?;
        let new_id = util::new_id();
        let nzb_path = PathBuf::from(&entry.nzb_path);
        let dest = PathBuf::from(&entry.dest_dir);
        let via = crate::debrid_job::resolve(&self.settings.read(), entry.via.as_deref());
        let saved: Option<SavedParts> = if via.is_none() && !entry.bad_data && old_work.exists() { crate::store::peek(&parts_file(&nzb_path)) } else { None };
        let work = if saved.is_some() { old_work.clone() } else { self.work_dir_for(&dest, &entry.name, &new_id) };
        let mut job = match via {
            Some((cfg, auto)) => {
                let estimate = nzb.files.iter().filter(|f| !f.is_par2()).map(|f| f.bytes).sum();
                Job::new_debrid(new_id.clone(), entry.name.clone(), nzb_path, dest, work, entry.password.clone(), entry.options.clone(), DebridJob::new(&cfg, auto, estimate))
            }
            None => Job::build(new_id.clone(), entry.name.clone(), nzb_path, dest, work, entry.password.clone(), entry.options.clone(), &nzb),
        };
        job.added_at = util::now_secs();
        job.stats_id = entry.stats_id.clone().unwrap_or_else(|| entry.id.clone());
        job.indexer = entry.indexer.clone();
        job.category = entry.category.clone();
        job.priority = crate::categories::find(&self.settings.read(), &entry.category).map_or(0, |c| c.priority);
        job.x.fingerprint = entry.fingerprint.clone();
        if job.debrid.is_none() {
            let s = self.settings.read();
            if let Some((sid, sname)) = pinned_server(&s, entry.via.as_deref()) {
                job.server = Some(sid);
                job.server_name = Some(sname);
            }
            match &saved {
                Some(p) => {
                    job.restore_files(&p.files);
                    job.x.touched = p.touched;
                    job.revive_failed();
                }
                None if s.unwanted_action == "skip" => job.hold(&s.unwanted_extensions),
                None => {}
            }
            if s.precheck && job.remaining > 0 {
                job.start_check();
            }
        }
        let ready = job.download_done();
        {
            let mut st = self.st.lock();
            st.history.retain(|h| h.id != id);
            let pos = queue_position(&st.jobs, job.priority, false);
            st.jobs.insert(pos, job);
        }
        if saved.is_none() {
            self.forget_files(&[], vec![old_work, entry.staging()]);
        }
        linfo!("{}", t!("log.retrying", name = entry.name));
        crate::finish::on_job_added(self);
        self.save_history();
        self.save_queue();
        self.work.notify_waiters();
        self.debrid_schedule();
        if ready {
            self.start_pp(new_id.clone());
        }
        Ok(new_id)
    }

    /// Repite el post-procesado con lo que hay en la carpeta temporal, sin descargar nada. Si la descarga
    /// está dañada, entrega lo que se pueda. Devuelve el id que tiene ahora en la cola.
    pub fn retry_extract(self: &Arc<Self>, id: &str, password: Option<String>) -> Result<String, String> {
        let entry = {
            let st = self.st.lock();
            st.history.iter().find(|h| h.id == id).cloned().ok_or_else(|| t!("err.historyNotFound"))?
        };
        self.retry_pp(entry, password)
    }

    fn retry_pp(self: &Arc<Self>, entry: HistoryEntry, password: Option<String>) -> Result<String, String> {
        if !Path::new(&entry.work_dir).exists() && !(entry.moving.is_some() && entry.staging().exists()) {
            return Err(t!("err.tempGone"));
        }
        let pw = password.filter(|p| !p.is_empty()).or(entry.password.clone());
        let mut job = Job::pp_only_job(&entry, pw);
        job.x.moving = entry.moving.clone();
        job.x.fingerprint = entry.fingerprint.clone();
        job.x.salvage = matches!(entry.failed_stage.as_deref(), Some("download" | "verify" | "repair"));
        if job.x.salvage {
            // Se entrega sabiendo que está dañada: que siga constando por qué.
            job.warning = entry.error.clone().or(entry.warning.clone());
        }
        let jid = job.id.clone();
        {
            let mut st = self.st.lock();
            st.history.retain(|h| h.id != entry.id);
            st.jobs.insert(0, job);
        }
        linfo!("{}", t!("log.retryExtract", name = entry.name));
        // Que no se apague el equipo a mitad.
        crate::finish::on_job_added(self);
        self.save_history();
        self.save_queue();
        self.start_pp(jid.clone());
        Ok(jid)
    }

    // ---- Instantáneas / muestreo ----

    fn snapshot_tick(&self) -> Snapshot {
        let total_rx = self.rx_bytes.load(Ordering::Relaxed);
        let limit = self.settings.read().speed_limit_kbps;
        let mut st = self.st.lock();
        st.speedo.push(total_rx);
        st.speed = st.speedo.rate();
        let paused = st.paused;
        for j in st.jobs.iter_mut() {
            if j.status == JobStatus::Downloading && !paused {
                j.speedo.push(j.done_bytes + j.failed_bytes + j.live_bytes);
                j.speed = j.speedo.rate();
            } else {
                j.speedo.reset();
                j.speed = 0;
            }
        }
        let remaining: u64 = st
            .jobs
            .iter()
            .filter(|j| j.status.is_download())
            .map(|j| j.total_bytes.saturating_sub(j.done_bytes + j.failed_bytes + j.live_bytes))
            .sum();
        let speed = if paused { 0 } else { st.speed };
        let now = Instant::now();
        let servers: Vec<ServerView> = st
            .servers
            .iter()
            .map(|r| {
                let connected = r.counters.connected.load(Ordering::Relaxed);
                let active = r.counters.active.load(Ordering::Relaxed);
                let state = if r.auth_failed {
                    "auth"
                } else if r.quota_hit {
                    "quota"
                } else if !r.available(now) {
                    "down"
                } else if r.last_error.is_some() {
                    "warn"
                } else if active > 0 {
                    "active"
                } else if connected > 0 {
                    "idle"
                } else {
                    "ready"
                };
                ServerView {
                    id: r.id.clone(),
                    name: r.name.clone(),
                    priority: r.priority,
                    connected,
                    active,
                    max_conns: r.max_conns,
                    state: state.into(),
                    last_error: r.last_error.clone(),
                    articles_ok: r.articles_ok,
                    articles_missing: r.articles_missing,
                    bytes: r.bytes,
                    quota: r.quota,
                    quota_used: if r.quota > 0 { st.quota.get(&r.id).map_or(0, |u| u.used) } else { 0 },
                }
            })
            .collect();
        Snapshot {
            paused,
            speed,
            remaining,
            eta: if speed > 0 { remaining / speed } else { 0 },
            speed_limit: limit,
            active_conns: servers.iter().map(|s| s.active).sum(),
            no_servers: st.servers.is_empty() || avail_mask(&st.servers) == 0,
            jobs: st.jobs.iter().map(|j| j.view()).collect(),
            servers,
        }
    }

    /// La última foto de la cola, o una nueva si desde entonces se ha añadido, quitado o cambiado algo: quien acaba
    /// de añadir una descarga por la API espera verla.
    pub fn snapshot(&self) -> Snapshot {
        let last = {
            let st = self.st.lock();
            let same = |v: &JobView, j: &Job| v.id == j.id && v.status == j.status && v.priority == j.priority && v.category == j.category;
            st.last_snapshot.clone().filter(|s| s.paused == st.paused && s.jobs.len() == st.jobs.len() && s.jobs.iter().zip(&st.jobs).all(|(v, j)| same(v, j)))
        };
        last.unwrap_or_else(|| self.snapshot_tick())
    }

    /// Da por perdidos los artículos que ya no tienen a quién pedirse. Hace falta además de lo que mira
    /// `complete`: un servidor caído deja de contar al cabo de un rato, sin que llegue ninguna respuesta.
    fn sweep(self: &Arc<Self>) {
        let mut to_pp = Vec::new();
        let mut verdicts = Vec::new();
        let mut closing = Vec::new();
        {
            let mut guard = self.st.lock();
            let st = &mut *guard;
            for job in st.jobs.iter_mut().filter(|j| j.status.is_download() && j.debrid.is_none()) {
                let needed = needed_mask(&st.servers, job);
                if needed == 0 {
                    continue;
                }
                let lost = |job: &Job, (fi, si): (u32, u32)| {
                    let s = &job.files[fi as usize].segments[si as usize];
                    s.state == SegState::Pending && s.tried & needed == needed
                };
                let mut i = 0;
                while i < job.retry.len() {
                    if !lost(job, job.retry[i]) {
                        i += 1;
                        continue;
                    }
                    let (fi, si) = job.retry.swap_remove(i);
                    let (fi, si) = (fi as usize, si as usize);
                    job.files[fi].segments[si].state = SegState::Failed;
                    job.seg_failed(fi, job.files[fi].segments[si].bytes);
                    if let Some(c) = job.finish_file(fi) {
                        closing.push((job.id.clone(), c));
                    }
                }
                if job.x.checking {
                    let mut i = 0;
                    while i < job.x.check_retry.len() {
                        if !lost(job, job.x.check_retry[i]) {
                            i += 1;
                            continue;
                        }
                        let (fi, si) = job.x.check_retry.swap_remove(i);
                        let (fi, si) = (fi as usize, si as usize);
                        job.files[fi].segments[si].state = SegState::Failed;
                        job.seg_failed(fi, job.files[fi].segments[si].bytes);
                        job.x.check_done += 1;
                    }
                    if let Some(v) = self.check_verdict(job) {
                        verdicts.push(v);
                    }
                    continue;
                }
                if job.download_done() {
                    job.status = JobStatus::Verifying;
                    to_pp.push(job.id.clone());
                }
            }
            let hour = Duration::from_secs(3600);
            st.pending.retain(|_, p| p.created.elapsed() < hour);
        }
        for (id, c) in closing {
            self.close_file(&id, c);
        }
        for id in to_pp {
            self.start_pp(id);
        }
        for v in verdicts {
            self.after_check(v);
        }
    }

    /// Trabajos en los que se está haciendo algo ahora mismo: es lo que mantiene despierto el equipo. No
    /// cuentan los que esperan en pausa, sin cuota o sin servidor; sí los que se están extrayendo o
    /// moviendo, aunque la cola esté en pausa.
    pub fn busy(&self) -> usize {
        let st = self.st.lock();
        let servers = avail_mask(&st.servers) != 0;
        st.jobs
            .iter()
            .filter(|j| {
                let moves = !st.paused || j.priority >= crate::categories::PRIO_FORCE;
                j.status.is_pp() || (j.status.is_download() && moves && (servers || j.debrid.is_some()))
            })
            .count()
    }

    async fn sampler(self: Arc<Self>) {
        let mut iv = tokio::time::interval(Duration::from_millis(500));
        let mut tick: u64 = 0;
        let mut saving: Option<tokio::task::JoinHandle<()>> = None;
        let mut sweeping: Option<tokio::task::JoinHandle<()>> = None;
        loop {
            iv.tick().await;
            tick += 1;
            let snap = self.snapshot_tick();
            let changed = {
                let mut st = self.st.lock();
                if st.last_snapshot.as_ref() != Some(&snap) {
                    st.last_snapshot = Some(snap.clone());
                    true
                } else {
                    false
                }
            };
            if changed {
                bus::emit(Event::Queue(snap.clone()));
                crate::remote::publish_queue(&snap);
            }
            self.debrid_schedule();
            if tick % 4 == 0 {
                let active = snap.jobs.iter().filter(|j| j.status.is_download() || j.status.is_pp()).count();
                let tip = if snap.paused {
                    format!("Nebula — {}", t!("tray.paused", n = active))
                } else if snap.speed > 0 {
                    format!("Nebula — {}/s · {}", util::fmt_bytes(snap.speed), t!("tray.queued", n = active))
                } else {
                    format!("Nebula — {}", t!("tray.queued", n = active))
                };
                let busy = self.busy();
                self.platform.queue_status(busy, tip);
                self.platform.keep_awake(busy > 0 && self.settings.read().keep_awake);
                // Puede cerrar archivos en una carpeta de red que no contesta.
                if sweeping.as_ref().is_none_or(|t| t.is_finished()) {
                    let e = self.clone();
                    sweeping = Some(tokio::task::spawn_blocking(move || e.sweep()));
                }
            }
            // En un hilo aparte: forzar el paso al disco puede tardar si está muy ocupado. Si lo de
            // la vez anterior no ha acabado, se deja para la siguiente.
            if tick % 20 == 0 && saving.as_ref().is_none_or(|t| t.is_finished()) {
                let e = self.clone();
                saving = Some(tokio::task::spawn_blocking(move || {
                    if e.dirty.swap(false, Ordering::Relaxed) {
                        e.save_progress();
                    }
                    e.save_indexer_stats();
                    e.save_quotas();
                }));
            }
            if tick % 20 == 1 {
                self.roll_quotas();
                self.run_schedule();
            }
        }
    }

    // ---- Persistencia ----

    /// Guarda la cola cada pocos segundos, forzando antes el paso al disco de lo descargado. Si no, tras un
    /// corte de luz se darían por buenos artículos que se quedaron en la memoria del sistema.
    fn save_progress(&self) {
        // Con el cerrojo solo se mira qué hay que forzar: hacerlo puede tardar.
        let written: Vec<(String, usize, String, PathBuf)> = {
            let mut st = self.st.lock();
            let mut v = Vec::new();
            for j in st.jobs.iter_mut() {
                for fi in std::mem::take(&mut j.x.unsynced) {
                    let f = &j.files[fi];
                    v.push((j.id.clone(), fi, f.done_bits(), crate::debrid_job::local_path(&j.work_dir, &f.name)));
                }
            }
            v
        };
        let synced: Vec<_> = written.into_iter().map(|(id, fi, bits, path)| (id, fi, crate::disk::sync(&path).is_ok().then_some(bits))).collect();
        {
            let mut st = self.st.lock();
            for (id, fi, bits) in synced {
                let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) else { continue };
                match (bits, j.files.get_mut(fi)) {
                    (Some(bits), Some(f)) => f.synced = bits,
                    // Estaría cambiando de nombre: a la siguiente.
                    (None, Some(_)) => drop(j.x.unsynced.insert(fi)),
                    _ => {}
                }
            }
        }
        self.save_queue();
    }

    pub fn save_queue(&self) {
        // Con el cerrojo puesto antes de copiar la cola: lo último que se escribe es lo más nuevo.
        let _io = self.queue_io.lock();
        self.write_queue(self.queue_to_save(false));
    }

    /// `trust`: dar por guardado también lo que aún no se ha forzado al disco.
    fn queue_to_save(&self, trust: bool) -> SavedQueue {
        let st = self.st.lock();
        SavedQueue {
            paused: st.paused,
            jobs: st
                .jobs
                .iter()
                .map(|j| SavedJob {
                    id: j.id.clone(),
                    name: j.name.clone(),
                    nzb_path: j.nzb_path.to_string_lossy().to_string(),
                    dest_dir: j.dest_dir.to_string_lossy().to_string(),
                    work_dir: j.work_dir.to_string_lossy().to_string(),
                    password: j.password.clone(),
                    options: j.options.clone(),
                    status: j.status,
                    added_at: j.added_at,
                    started_at: j.started_at,
                    pp_only: j.pp_only,
                    total: j.total_bytes,
                    debrid: j.debrid.as_ref().map(|d| d.saved()),
                    warning: j.warning.clone(),
                    stats_id: Some(j.stats_id.clone()),
                    servers: j.server_use.clone(),
                    indexer: j.indexer.clone(),
                    server: j.server.clone(),
                    server_name: j.server_name.clone(),
                    category: j.category.clone(),
                    priority: j.priority,
                    checking: j.x.checking,
                    fingerprint: j.x.fingerprint.clone(),
                    unpacked: j.x.unpacked.clone(),
                    touched: j.x.touched,
                    redone: j.x.redone,
                    salvage: j.x.salvage,
                    moving: j.x.moving.clone(),
                    files: j.saved_files(trust),
                })
                .collect(),
        }
    }

    fn write_queue(&self, queue: SavedQueue) {
        match serde_json::to_vec(&queue) {
            Ok(data) => {
                if let Err(e) = write_atomic(&self.paths.queue_file(), &data) {
                    lerror!("{}", e);
                }
            }
            Err(e) => lerror!("{}", t!("log.queueSerialize", error = e)),
        }
    }

    /// Carga la cola guardada. Devuelve los trabajos que deben reanudar su post-procesado.
    fn load_queue(&self) -> Vec<String> {
        let Some(saved) = crate::store::read_or_aside::<SavedQueue>(&self.paths.queue_file()) else { return Vec::new() };
        let mut pp = Vec::new();
        let mut jobs = Vec::new();
        let mut broken = Vec::new();
        for sj in saved.jobs {
            let entry = || HistoryEntry {
                id: sj.id.clone(),
                name: sj.name.clone(),
                size: sj.total,
                dest: sj.dest_dir.clone(),
                dest_dir: sj.dest_dir.clone(),
                work_dir: sj.work_dir.clone(),
                nzb_path: sj.nzb_path.clone(),
                password: sj.password.clone(),
                options: sj.options.clone(),
                added_at: sj.added_at,
                stats_id: sj.stats_id.clone(),
                indexer: sj.indexer.clone(),
                category: sj.category.clone(),
                fingerprint: sj.fingerprint.clone(),
                ..Default::default()
            };
            let extras = |job: &mut Job| {
                job.x.fingerprint = sj.fingerprint.clone();
                job.x.touched = sj.touched;
                job.x.redone = sj.redone;
                job.x.salvage = sj.salvage;
                job.x.moving = sj.moving.clone();
                job.warning = sj.warning.clone();
                // Lo extraído durante la descarga, si sigue ahí.
                if !sj.unpacked.is_empty() && crate::postproc::staging_dir(&job.dest_dir, &job.work_dir).is_dir() {
                    job.x.unpacked = sj.unpacked.clone();
                    job.x.unpack_tried = sj.unpacked.clone();
                }
            };
            let pp_only = || {
                let mut job = Job::pp_only_job(&entry(), sj.password.clone());
                job.id = sj.id.clone();
                job.priority = sj.priority;
                job.server_use = sj.servers.clone();
                extras(&mut job);
                job
            };
            if sj.pp_only {
                let job = pp_only();
                pp.push(job.id.clone());
                jobs.push(job);
                continue;
            }
            if let Some(sd) = sj.debrid.clone() {
                let mut job = Job::new_debrid(
                    sj.id.clone(),
                    sj.name.clone(),
                    PathBuf::from(&sj.nzb_path),
                    PathBuf::from(&sj.dest_dir),
                    PathBuf::from(&sj.work_dir),
                    sj.password.clone(),
                    sj.options.clone(),
                    DebridJob::from_saved(sd),
                );
                job.added_at = sj.added_at;
                job.started_at = sj.started_at;
                job.stats_id = sj.stats_id.clone().unwrap_or_else(|| sj.id.clone());
                job.server_use = sj.servers.clone();
                job.indexer = sj.indexer.clone();
                job.category = sj.category.clone();
                job.priority = sj.priority;
                job.files = sj
                    .files
                    .iter()
                    .map(|sf| {
                        let mut f = crate::debrid_job::job_file(sf.name.clone(), sf.bytes, sf.remote.clone().unwrap_or_default());
                        let n = f.segments.len();
                        let done = hex_to_bits(&sf.done, n);
                        for (i, s) in f.segments.iter_mut().enumerate() {
                            if done[i] {
                                s.state = SegState::Done;
                            }
                        }
                        f.synced = sf.done.clone();
                        f
                    })
                    .collect();
                job.recount();
                extras(&mut job);
                if job.x.moving.is_some() || (sj.status.is_pp() && job.remaining == 0) || (job.download_done() && sj.status != JobStatus::Paused) {
                    job.status = JobStatus::Verifying;
                    pp.push(job.id.clone());
                } else if sj.status == JobStatus::Paused {
                    job.status = JobStatus::Paused;
                }
                jobs.push(job);
                continue;
            }
            let nzb = match std::fs::read(&sj.nzb_path).map_err(|e| e.to_string()).and_then(|r| nzb::parse(&r)) {
                Ok(n) => n,
                // Para acabar la entrega no hace falta el NZB.
                Err(_) if sj.moving.is_some() => {
                    let job = pp_only();
                    pp.push(job.id.clone());
                    jobs.push(job);
                    continue;
                }
                Err(e) => {
                    let error = t!("log.restoreFailed", name = sj.name, error = e);
                    lerror!("{}", error);
                    broken.push(HistoryEntry { status: "failed".into(), completed_at: util::now_secs(), error: Some(error), failed_stage: Some("download".into()), ..entry() });
                    continue;
                }
            };
            let mut job = Job::build(
                sj.id.clone(),
                sj.name.clone(),
                PathBuf::from(&sj.nzb_path),
                PathBuf::from(&sj.dest_dir),
                PathBuf::from(&sj.work_dir),
                sj.password.clone(),
                sj.options.clone(),
                &nzb,
            );
            job.added_at = sj.added_at;
            job.started_at = sj.started_at;
            job.stats_id = sj.stats_id.clone().unwrap_or_else(|| sj.id.clone());
            job.server_use = sj.servers.clone();
            job.indexer = sj.indexer.clone();
            job.server = sj.server.clone();
            job.server_name = sj.server_name.clone();
            job.category = sj.category.clone();
            job.priority = sj.priority;
            job.restore_files(&sj.files);
            extras(&mut job);
            if sj.checking && !sj.status.is_pp() {
                job.start_check();
            }
            if job.x.moving.is_some() || (sj.status.is_pp() && job.remaining == 0) || (job.download_done() && sj.status != JobStatus::Paused) {
                job.status = JobStatus::Verifying;
                pp.push(job.id.clone());
            } else if sj.status == JobStatus::Paused {
                job.status = JobStatus::Paused;
            }
            jobs.push(job);
        }
        let mut st = self.st.lock();
        st.paused = saved.paused;
        st.jobs = jobs;
        drop(st);
        if saved.paused {
            self.platform.tray_paused(true);
        }
        for entry in broken {
            self.push_history(entry);
        }
        pp
    }

    pub fn save_history(&self) {
        let _io = self.history_io.lock();
        let data = {
            let st = self.st.lock();
            serde_json::to_vec(&st.history)
        };
        if let Ok(d) = data {
            if let Err(e) = write_atomic(&self.paths.history_file(), &d) {
                lerror!("{}", e);
            }
        }
    }

    fn load_history(&self) {
        if let Some(h) = crate::store::read_or_aside::<Vec<HistoryEntry>>(&self.paths.history_file()) {
            self.st.lock().history = h;
        }
    }

    pub fn shutdown(&self) {
        self.gen.fetch_add(1, Ordering::SeqCst);
        {
            let st = self.st.lock();
            for j in &st.jobs {
                j.cancel.cancel();
            }
            // Que el servidor vea cerrarse las conexiones: si no, las cuenta un rato y al volver a
            // abrir Nebula dice que hay demasiadas.
            for r in &st.servers {
                r.gate.stop();
            }
        }
        {
            let _io = self.queue_io.lock();
            self.write_queue(self.queue_to_save(true));
        }
        self.save_history();
        self.save_indexer_stats();
        self.save_quotas();
        linfo!("{}", t!("log.closed"));
    }

    // ---- Apertura de archivos / enlaces externos ----

    pub fn open_items(&self, items: Vec<OpenItem>) {
        if items.is_empty() {
            return;
        }
        if self.ui_ready.load(Ordering::SeqCst) {
            bus::emit(Event::OpenItems(items));
        } else {
            self.pending_open.lock().extend(items);
        }
    }

    /// Cambia los ajustes a partir de los que hay, los guarda, los aplica y avisa a todas las
    /// ventanas. De uno en uno: si dos cambian cosas a la vez (el PC y el navegador, el motor y la
    /// interfaz), el segundo parte de lo que dejó el primero y ninguno pisa al otro.
    pub fn update_settings(self: &Arc<Self>, change: impl FnOnce(&mut Settings) -> Result<(), String>) -> Result<Settings, String> {
        let _one = self.settings_io.lock();
        let mut next = self.settings.read().clone();
        change(&mut next)?;
        self.apply(next)?;
        let now = self.settings.read().clone();
        bus::emit(Event::Settings(Box::new(now.clone())));
        self.platform.refresh_power();
        Ok(now)
    }

    /// Cambia todos los ajustes por `new`.
    pub fn apply_settings(self: &Arc<Self>, new: Settings) -> Result<(), String> {
        self.update_settings(|s| {
            *s = new;
            Ok(())
        })
        .map(|_| ())
    }

    fn apply(self: &Arc<Self>, mut new: Settings) -> Result<(), String> {
        crate::categories::validate(&mut new.categories)?;
        for s in &new.servers {
            if s.enabled && s.host.trim().is_empty() {
                return Err(t!("err.serverNoHost"));
            }
        }
        let old = self.settings.read().clone();
        new.save(&self.paths)?;
        if old.associate_nzb != new.associate_nzb {
            if let Err(e) = self.platform.set_association(new.associate_nzb) {
                lerror!("{}", t!("err.association", error = e));
                self.toast("error", t!("err.association", error = e));
            }
        }
        if old.start_with_windows != new.start_with_windows {
            if let Err(e) = self.platform.set_autostart(new.start_with_windows) {
                lerror!("{}", t!("err.autostart", error = e));
            }
        }
        if old.speed_limit_kbps != new.speed_limit_kbps {
            self.limiter.set(new.speed_limit_kbps * 1024);
        }
        let servers_changed = serde_json::to_string(&old.servers).ok() != serde_json::to_string(&new.servers).ok()
            || old.timeout_secs != new.timeout_secs;
        let api_changed = old.api_enabled != new.api_enabled || old.api_port != new.api_port || old.api_lan != new.api_lan;
        let remote_changed = old.remote_enabled != new.remote_enabled || old.remote_port != new.remote_port;
        *self.settings.write() = new;
        if api_changed {
            crate::api::restart(self);
        }
        if remote_changed {
            crate::remote::restart(self);
        }
        if servers_changed {
            linfo!("{}", t!("log.serversUpdated"));
            self.restart_workers();
        }
        Ok(())
    }

    pub fn set_speed_limit(self: &Arc<Self>, kbps: u64) -> Result<(), String> {
        self.update_settings(|s| {
            s.speed_limit_kbps = kbps;
            Ok(())
        })
        .map(|_| ())
    }
}

// ---------------------------------------------------------------------------
// Worker: una conexión NNTP
// ---------------------------------------------------------------------------

/// Segundos sin trabajo antes de cerrar una conexión.
const IDLE_CLOSE: Duration = Duration::from_secs(40);

/// Una de las conexiones de un servidor: pide artículos y los pasa al disco. No espera a que llegue
/// uno para pedir el siguiente (`pipelining` en los ajustes del servidor), así que la distancia al
/// servidor deja de notarse.
struct Worker {
    e: Arc<Engine>,
    cfg: ServerConfig,
    sidx: usize,
    gen: u64,
    counters: Arc<ConnCounters>,
    gate: Arc<Gate>,
}

/// Cómo acaba una conexión.
enum End {
    /// Sin trabajo un rato, o los ajustes han cambiado.
    Done,
    /// Se ha cortado o el servidor ha fallado.
    Lost(NntpError),
}

/// La respuesta a una petición.
enum Got {
    Body(u64),
    Exists(bool),
}

impl Worker {
    async fn run(self) {
        let mut stop = self.gate.stopped();
        let mut dec = YencDecoder::new();
        while !*stop.borrow() {
            // Primero el permiso y después la tarea: así nadie coge un artículo que no va a pedir.
            let Some(ticket) = self.gate.try_open(Instant::now()) else {
                self.wait_for_work(&mut stop).await;
                continue;
            };
            let Some(task) = self.e.next_task(self.sidx) else {
                self.gate.closed();
                self.wait_for_work(&mut stop).await;
                continue;
            };
            let start = Instant::now();
            let conn = match unless_stopped(&mut stop, NntpConn::connect(&self.cfg, self.e.timeout())).await {
                Some(Ok(c)) => c,
                Some(Err(err)) => {
                    self.e.give_back(&task, self.sidx, self.gen);
                    let wait = self.failed(&err, start.elapsed());
                    unless_stopped(&mut stop, tokio::time::sleep(wait)).await;
                    continue;
                }
                None => {
                    self.e.give_back(&task, self.sidx, self.gen);
                    self.gate.closed();
                    break;
                }
            };
            self.counters.connected.fetch_add(1, Ordering::Relaxed);
            self.e.server_ok(self.sidx);
            if self.gate.accepted(ticket, Instant::now()) {
                // Ya se pueden abrir las demás.
                self.e.work.notify_waiters();
            }
            let end = self.serve(conn, task, &mut dec, &mut stop).await;
            self.counters.connected.fetch_sub(1, Ordering::Relaxed);
            let wait = match end {
                End::Done => {
                    self.gate.closed();
                    continue;
                }
                End::Lost(NntpError::Timeout | NntpError::Io(_) | NntpError::Skipped) => {
                    self.gate.closed();
                    Duration::from_millis(500)
                }
                End::Lost(err) => self.failed(&err, Duration::ZERO),
            };
            unless_stopped(&mut stop, tokio::time::sleep(wait)).await;
        }
    }

    /// Una conexión que no se ha podido abrir, o que el servidor ha echado.
    fn failed(&self, err: &NntpError, took: Duration) -> Duration {
        let rejected = match err {
            NntpError::TooMany(_) | NntpError::Auth(_) => Some(self.gate.rejected(Instant::now())),
            _ => {
                self.gate.closed();
                None
            }
        };
        self.e.server_error(self.sidx, self.gen, err, took, rejected)
    }

    async fn wait_for_work(&self, stop: &mut tokio::sync::watch::Receiver<bool>) {
        unless_stopped(stop, tokio::time::timeout(Duration::from_secs(1), self.e.work.notified())).await;
    }

    /// Usa la conexión hasta que se queda sin trabajo, falla o hay que cerrarla. Lo que se ha pedido
    /// y no ha llegado vuelve a la cola.
    async fn serve(&self, mut c: NntpConn, first: Task, dec: &mut YencDecoder, stop: &mut tokio::sync::watch::Receiver<bool>) -> End {
        let (e, sidx, gen) = (&self.e, self.sidx, self.gen);
        let mut first = Some(first);
        let mut last_used = Instant::now();
        // Lo pedido, en orden, y si se pidió sin esperar a la respuesta de lo anterior.
        let mut flying: VecDeque<(Task, bool)> = VecDeque::new();
        let end = loop {
            if *stop.borrow() {
                break End::Done;
            }
            loop {
                let depth = self.gate.depth();
                // Las preguntas de la precomprobación (STAT) ocupan una línea: caben muchas más.
                let max = if depth > 1 && flying.iter().all(|(t, _)| t.stat) { depth * 8 } else { depth };
                if flying.len() >= max {
                    break;
                }
                let Some(t) = first.take().or_else(|| e.next_task(sidx)) else { break };
                c.request(&t.message_id, t.stat);
                let ahead = !flying.is_empty();
                flying.push_back((t, ahead));
            }
            let Some((task, _)) = flying.front() else {
                if last_used.elapsed() > IDLE_CLOSE {
                    break End::Done;
                }
                self.wait_for_work(stop).await;
                continue;
            };
            last_used = Instant::now();
            self.counters.active.fetch_add(1, Ordering::Relaxed);
            let res = unless_stopped(stop, async {
                c.flush().await?;
                if task.stat {
                    return c.read_stat().await.map(Got::Exists);
                }
                dec.reset();
                c.read_body(dec).await.map(Got::Body)
            })
            .await;
            self.counters.active.fetch_sub(1, Ordering::Relaxed);
            let Some(res) = res else { break End::Done };
            let Some((task, ahead)) = flying.pop_front() else { break End::Done };
            if ahead && res.is_ok() {
                self.gate.pipe_worked();
            }
            let one_by_one = match &res {
                Err(NntpError::Skipped) => self.gate.one_by_one(),
                Err(NntpError::Timeout | NntpError::Io(_) | NntpError::Protocol(_)) => ahead && self.gate.pipe_failed(),
                _ => !c.names_articles && self.gate.one_by_one(),
            };
            if one_by_one {
                lwarn!("{}", t!("log.pipelineOff", name = self.cfg.label()));
            }
            match res {
                Ok(Got::Exists(found)) => e.complete_check(&task, sidx, gen, Some(found)),
                Ok(Got::Body(raw)) => {
                    e.rx_bytes.fetch_add(raw, Ordering::Relaxed);
                    self.store(task, dec).await;
                    unless_stopped(stop, e.limiter.acquire(raw)).await;
                }
                Err(NntpError::NotFound) => e.complete(&task, sidx, gen, Outcome::Missing),
                Err(err) => {
                    match err {
                        // Cuenta como intento de este artículo: si siempre corta con él, se deja.
                        NntpError::Timeout | NntpError::Io(_) | NntpError::Protocol(_) if !task.stat => e.complete(&task, sidx, gen, Outcome::Retry),
                        _ => e.give_back(&task, sidx, gen),
                    }
                    break End::Lost(err);
                }
            }
        };
        // Con respuestas pendientes no se puede despedir: se cierra sin más.
        let clean = flying.is_empty() && matches!(end, End::Done);
        for (t, _) in flying {
            e.give_back(&t, sidx, gen);
        }
        if clean {
            c.quit().await;
        }
        end
    }

    /// Pasa al disco el artículo recién decodificado.
    async fn store(&self, task: Task, dec: &mut YencDecoder) {
        let (e, sidx, gen) = (&self.e, self.sidx, self.gen);
        let Ok(crc_ok) = dec.finish() else {
            lwarn!("{}", t!("log.badYenc", id = task.message_id));
            return e.complete(&task, sidx, gen, Outcome::Missing);
        };
        let file = match e.out_file(&task, dec) {
            Slot::File(f) => f,
            Slot::Gone => return,
            Slot::Bad => {
                lwarn!("{}", t!("log.badYenc", id = task.message_id));
                return e.complete(&task, sidx, gen, Outcome::Missing);
            }
        };
        // Lo escribe el hilo de disco; esta conexión sigue con otro búfer.
        let data = std::mem::replace(&mut dec.data, e.disk.buffer());
        let offset = dec.offset();
        e.disk.submit(e, crate::disk::Write { file, data, offset, task, sidx, gen, crc_ok }).await;
    }
}

// ---------------------------------------------------------------------------
// Prueba de servidor
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestResult {
    pub ok: bool,
    pub message: String,
    pub latency_ms: u64,
}

pub async fn test_server(cfg: ServerConfig) -> TestResult {
    let start = Instant::now();
    match NntpConn::connect(&cfg, Duration::from_secs(20)).await {
        Ok(mut c) => {
            let latency = start.elapsed().as_millis() as u64;
            let _ = c.date().await;
            let greeting = c.greeting.clone();
            c.quit().await;
            TestResult {
                ok: true,
                message: format!(
                    "{}{}",
                    t!("server.testOk"),
                    if greeting.is_empty() { String::new() } else { format!(": {}", greeting.chars().take(90).collect::<String>()) }
                ),
                latency_ms: latency,
            }
        }
        Err(err) => TestResult { ok: false, message: err.message(), latency_ms: start.elapsed().as_millis() as u64 },
    }
}

impl Engine {
    pub fn show_main(&self) {
        self.platform.show_main();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(id: &str, priority: i32, status: JobStatus) -> Job {
        let xml = r#"<nzb><file subject="&quot;a.rar&quot; yEnc (1/1)"><groups><group>a.b</group></groups>
            <segments><segment bytes="10" number="1">a@x</segment></segments></file></nzb>"#;
        let nzb = nzb::parse(xml.as_bytes()).unwrap();
        let mut j = Job::build(id.into(), id.into(), "x.nzb".into(), "d".into(), "w".into(), None, JobOptions::default(), &nzb);
        j.priority = priority;
        j.status = status;
        j
    }

    fn order(jobs: &[Job]) -> Vec<&str> {
        jobs.iter().map(|j| j.id.as_str()).collect()
    }

    #[test]
    fn priority_orders_the_queue() {
        let mut jobs = vec![job("pp", 0, JobStatus::Extracting), job("n1", 0, JobStatus::Queued), job("low", -1, JobStatus::Queued)];
        let ins = |jobs: &mut Vec<Job>, j: Job, top: bool| {
            let pos = queue_position(jobs, j.priority, top);
            jobs.insert(pos, j);
        };
        ins(&mut jobs, job("n2", 0, JobStatus::Queued), false);
        assert_eq!(order(&jobs), ["pp", "n1", "n2", "low"]);
        ins(&mut jobs, job("high", 1, JobStatus::Queued), false);
        assert_eq!(order(&jobs), ["pp", "high", "n1", "n2", "low"]);
        // "Arriba del todo" no adelanta a los de más prioridad.
        ins(&mut jobs, job("top", 0, JobStatus::Queued), true);
        assert_eq!(order(&jobs), ["pp", "high", "top", "n1", "n2", "low"]);
        ins(&mut jobs, job("force", 2, JobStatus::Queued), false);
        assert_eq!(order(&jobs), ["pp", "force", "high", "top", "n1", "n2", "low"]);
        ins(&mut jobs, job("low2", -1, JobStatus::Queued), false);
        assert_eq!(order(&jobs).last(), Some(&"low2"));
    }

    /// La cola y el historial de versiones anteriores (sin categoría ni prioridad) cargan como Default.
    #[test]
    fn legacy_queue_and_history_load_as_default() {
        let q = r#"{"paused":false,"jobs":[{"id":"a","name":"x","nzbPath":"n","destDir":"d","workDir":"w",
            "password":null,"options":{},"status":"queued","addedAt":1,"startedAt":null,"files":[]}]}"#;
        let saved: SavedQueue = serde_json::from_str(q).unwrap();
        assert_eq!(saved.jobs[0].category, "*");
        assert_eq!(saved.jobs[0].priority, 0);
        let h = r#"[{"id":"a","name":"x","status":"completed","size":5}]"#;
        let hist: Vec<HistoryEntry> = serde_json::from_str(h).unwrap();
        assert_eq!(hist[0].category, "*");
        // Y se guarda con la categoría.
        let back = serde_json::to_value(&hist[0]).unwrap();
        assert_eq!(back["category"], "*");
    }

    #[test]
    fn add_request_without_options_or_category() {
        let r: AddRequest = serde_json::from_str(r#"{"token":"t","name":"","destDir":"","password":null,"paused":false,"top":false}"#).unwrap();
        assert!(r.options.is_none() && r.category.is_none() && r.priority.is_none() && r.newznab.is_empty());
        let r: AddRequest = serde_json::from_str(
            r#"{"token":"t","name":"","destDir":"","password":null,"paused":false,"top":false,"options":{"par2":false},"category":"tv","priority":1}"#,
        )
        .unwrap();
        assert!(!r.options.unwrap().par2);
        assert_eq!((r.category.as_deref(), r.priority), (Some("tv"), Some(1)));
    }
}
