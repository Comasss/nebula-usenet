// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Lo que se mira cada medio segundo: cómo va la cola, archivos que cerrar, el programador y qué guardar.
use super::Engine;
use super::job::{Job, JobStatus, SegState};
use super::servers::{avail_mask, needed_mask};
use super::views::{JobView, ServerView, Snapshot};
use crate::bus::{self, Event};
use crate::linfo;
use crate::util;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

impl Engine {
    /// Al arrancar: el estado que dejaron las últimas tareas del programador.
    pub(super) fn apply_schedule_state(self: &Arc<Self>) {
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
                    linfo!("{}", t!("log.schedSpeed", speed = if r.value == 0 { "∞".to_string() } else { format!("{}/s", util::fmt_bytes(r.value.saturating_mul(1024))) }));
                    let _ = self.set_speed_limit(r.value);
                }
            }
        }
    }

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
            eta: remaining.checked_div(speed).unwrap_or(0),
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

    pub(super) async fn sampler(self: Arc<Self>) {
        let mut iv = tokio::time::interval(Duration::from_millis(500));
        // Al despertar el equipo no se recuperan de golpe todas las vueltas de cuando dormía.
        iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut tick: u64 = 0;
        let mut saving: Option<tokio::task::JoinHandle<()>> = None;
        let mut sweeping: Option<tokio::task::JoinHandle<()>> = None;
        loop {
            iv.tick().await;
            if self.closing.load(Ordering::Relaxed) {
                return;
            }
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
            if tick.is_multiple_of(4) {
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
            if tick.is_multiple_of(20) && saving.as_ref().is_none_or(|t| t.is_finished()) {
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
}
