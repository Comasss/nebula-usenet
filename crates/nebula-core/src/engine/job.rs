// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Un trabajo de la cola: sus archivos, sus artículos y en qué punto está.
use super::history::HistoryEntry;
use super::saved::bits_to_hex;
use crate::debrid_job::{DebridJob, DebridPhase};
use crate::disk::OutFile;
use crate::nzb::{self, Nzb};
use crate::par2::SetId;
use crate::postproc::{Damage, Moving};
use crate::stats::ServerUse;
use crate::util::{self, Speedo};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;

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
    pub(super) fn done_bits(&self) -> String {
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
    /// Está en el post-procesado, o esperando su turno.
    pub in_pp: bool,
    /// La entrega al destino ya ha empezado.
    pub moving: Option<Moving>,
    /// Entregar lo que se pueda de una descarga dañada.
    pub salvage: bool,
}

/// Lo que queda por hacer con un archivo cuyo último artículo acaba de llegar.
pub(super) struct Closing {
    pub(super) fi: usize,
    pub(super) out: Option<Arc<OutFile>>,
    /// Cambio de nombre pendiente (de, a).
    pub(super) rename: Option<(PathBuf, String)>,
}

/// El volumen PAR2 más pequeño, de los que están en reserva, de cada juego que cumpla `want`. Los que
/// tienen un nombre aleatorio no dicen de qué juego son: con `unnamed` se elige uno de todos ellos.
pub(super) fn smallest_vols(files: &[JobFile], want: impl Fn(&JobFile) -> bool, unnamed: bool) -> Vec<usize> {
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

impl Job {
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

    pub(super) fn pp_only_job(e: &HistoryEntry, password: Option<String>) -> Job {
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
    pub(super) fn revive_failed(&mut self) {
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
    pub(super) fn release(&mut self, fi: usize) {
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
    pub(super) fn redo_file(&mut self, fi: usize) {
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
        self.remaining == 0 && self.x.closing == 0 && self.debrid.as_ref().is_none_or(|d| d.phase == DebridPhase::Fetch && !self.files.is_empty())
    }

    /// Deja sin descargar los archivos con una extensión no deseada.
    pub(super) fn hold(&mut self, unwanted: &[String]) {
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
    pub(super) fn wants_unpack(&self) -> bool {
        !self.x.unpacking && self.remaining > 0 && self.x.closing == 0 && self.options.extract && self.status.is_download() && self.ready_archive().is_some()
    }

    /// Un archivo comprimido con todos sus volúmenes descargados sin errores y aún sin extraer.
    pub(super) fn ready_archive(&self) -> Option<crate::postproc::ArchiveSet> {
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
    pub(super) fn check_hopeless(&self) -> bool {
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

    pub(super) fn seg_failed(&mut self, fi: usize, bytes: u64) {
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
    pub(super) fn finish_file(&mut self, fi: usize) -> Option<Closing> {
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
    pub(super) fn is_hopeless(&self) -> bool {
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
    pub(super) fn too_much_lost(&self) -> bool {
        let data: u64 = self.files.iter().filter(|f| !f.is_par2 && !f.held).map(|f| f.bytes).sum();
        let repairable = self.options.par2 && self.files.iter().any(|f| f.is_par2);
        !repairable && self.data_failed() * 20 > data
    }

    /// Archivos con artículos que faltan o que han llegado mal.
    pub(super) fn damaged(&self) -> Vec<Damage> {
        self.files
            .iter()
            .filter(|f| !f.held && !f.is_par2 && f.failed_segs > 0)
            .map(|f| Damage { name: f.name.clone(), bytes: f.bytes, articles: f.failed_segs })
            .collect()
    }

    /// Dónde quedará, mientras no se ha entregado.
    pub(super) fn final_dir(&self) -> PathBuf {
        match &self.x.moving {
            Some(m) => m.to.clone(),
            None if self.options.create_folder => self.dest_dir.join(util::sanitize_filename(&self.name)),
            None => self.dest_dir.clone(),
        }
    }
}
