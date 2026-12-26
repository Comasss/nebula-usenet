// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Lo que ven la interfaz, las API y el control remoto.
use super::job::{Job, JobStatus, PostInfo};
use crate::debrid_job::{DebridPhase, DebridView};
use serde::Serialize;
use std::sync::atomic::Ordering;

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

#[derive(Serialize, Clone)]
pub struct Toast {
    pub kind: &'static str,
    pub message: String,
}

impl Job {
    pub(super) fn view(&self) -> JobView {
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
                eta = left.checked_div(speed).unwrap_or(0);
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
}
