// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! La cola en el disco, para seguir donde estaba al volver a abrir Nebula.
use super::Engine;
use super::history::HistoryEntry;
use super::job::{Job, JobFile, JobOptions, JobStatus, SegState};
use crate::config::write_atomic;
use crate::debrid_job::{DebridJob, SavedDebrid};
use crate::lerror;
use crate::nzb;
use crate::postproc::Moving;
use crate::stats::ServerUse;
use crate::util;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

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
pub(super) struct SavedFile {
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
pub(super) struct SavedParts {
    pub(super) files: Vec<SavedFile>,
    #[serde(default)]
    pub(super) touched: bool,
}

pub(super) fn parts_file(nzb: &Path) -> PathBuf {
    nzb.with_extension("parts.json")
}

pub(super) fn bits_to_hex(bits: impl Iterator<Item = bool>) -> String {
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
    (0..len).map(|i| bytes.get(i / 8).is_some_and(|b| b & (1 << (i % 8)) != 0)).collect()
}

impl Job {
    /// Aplica lo que ya estaba descargado cuando se guardó.
    pub(super) fn restore_files(&mut self, saved: &[SavedFile]) {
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
    pub(super) fn saved_files(&self, trust: bool) -> Vec<SavedFile> {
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

impl Engine {
    /// Guarda la cola cada pocos segundos, forzando antes el paso al disco de lo descargado. Si no, tras un
    /// corte de luz se darían por buenos artículos que se quedaron en la memoria del sistema.
    pub(super) fn save_progress(&self) {
        // Con el cerrojo solo se mira qué hay que forzar: hacerlo puede tardar.
        let mut written: Vec<(String, usize, String, PathBuf)> = {
            let st = self.st.lock();
            let mut v = Vec::new();
            for j in &st.jobs {
                for &fi in &j.x.unsynced {
                    let f = &j.files[fi];
                    v.push((j.id.clone(), fi, f.done_bits(), crate::debrid_job::local_path(&j.work_dir, &f.name)));
                }
            }
            v
        };
        // Uno que no se puede forzar estaría cambiando de nombre: a la siguiente.
        written.retain(|(_, _, _, path)| crate::disk::sync(path).is_ok());
        {
            let mut st = self.st.lock();
            for (id, fi, bits, path) in written {
                let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) else { continue };
                let same = |f: &&mut JobFile| crate::debrid_job::local_path(&j.work_dir, &f.name) == path;
                let Some(f) = j.files.get_mut(fi).filter(same) else { continue };
                // Lo que haya llegado mientras tanto sigue sin estar seguro.
                if f.done_bits() == bits {
                    j.x.unsynced.remove(&fi);
                }
                f.synced = bits;
            }
        }
        self.save_queue();
    }

    pub fn save_queue(&self) {
        // Con el cerrojo puesto antes de copiar la cola: lo último que se escribe es lo más nuevo.
        let _io = self.queue_io.lock();
        // Al cerrar consta también lo que aún no se ha forzado al disco: de pasarlo ya se encarga el sistema.
        self.write_queue(self.queue_to_save(self.closing.load(Ordering::SeqCst)));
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
    pub(super) fn load_queue(&self) -> Vec<String> {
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
