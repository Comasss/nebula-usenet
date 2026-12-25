// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! El historial: lo terminado y lo fallido, los reintentos y las estadísticas.
use super::Engine;
use super::job::{Job, JobOptions};
use super::queue::queue_position;
use super::saved::{SavedParts, parts_file};
use super::servers::pinned_server;
use crate::bus::{self, Event};
use crate::config::write_atomic;
use crate::debrid_job::DebridJob;
use crate::nzb;
use crate::postproc::{Delivered, Failure, Moving};
use crate::stats::{self, IndexerEvent, StatRecord};
use crate::util;
use crate::{lerror, linfo};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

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

impl Engine {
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
            avg_speed: job.done_bytes.checked_div(secs).unwrap_or(0),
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

    pub(super) fn push_history(&self, entry: HistoryEntry) {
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

    pub(super) fn save_indexer_stats(&self) {
        if self.indexer_dirty.swap(false, Ordering::Relaxed) {
            let events = self.indexer_stats.lock().clone();
            stats::save_indexer(&self.paths, &events);
            bus::emit(Event::Stats);
        }
    }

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

    pub(super) fn load_history(&self) {
        if let Some(h) = crate::store::read_or_aside::<Vec<HistoryEntry>>(&self.paths.history_file()) {
            self.st.lock().history = h;
        }
    }
}
