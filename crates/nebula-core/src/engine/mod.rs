// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! El motor: la cola, el historial y las conexiones a los servidores.
//!
//! [`Engine`] es uno solo y se reparte por módulos:
//! - `job`: un trabajo por dentro, con sus archivos y sus artículos.
//! - `queue`: añadir, quitar, ordenar y pausar trabajos.
//! - `servers`: los servidores, qué artículos se le pueden pedir a cada uno y sus cuotas.
//! - `dispatch`: qué artículo toca ahora y qué hacer con lo que llega.
//! - `worker`: cada conexión.
//! - `pp`: lo que necesita el post-procesado (`crate::postproc`).
//! - `history`: el historial, los reintentos y las estadísticas.
//! - `saved`: la cola en el disco.
//! - `sampler`: lo que se mira cada medio segundo, y el programador.
//! - `views`: lo que se enseña.
//! - `limiter`: el límite de velocidad.
//!
//! Con el estado (`Engine::st`) bloqueado no se toca el disco ni la red.
mod dispatch;
mod history;
mod job;
mod limiter;
mod pp;
mod queue;
mod sampler;
mod saved;
mod servers;
mod views;
mod worker;

pub use dispatch::{Outcome, Task};
pub use history::HistoryEntry;
pub use job::{Cancel, Job, JobExt, JobFile, JobOptions, JobStatus, PostInfo, SegState, Segment};
pub use limiter::RateLimiter;
pub use queue::{AddRequest, PendingNzb, Refused};
pub use servers::{ConnCounters, ServerRt, TestResult, pinned_server, test_server};
pub use views::{FileView, JobView, NzbPreview, PreviewFile, ServerView, Snapshot, Toast};

use crate::bus::{self, Event};
use crate::config::{AppPaths, MAX_SPEED_KBPS, Settings};
use crate::platform::Platform;
use crate::stats::{self, IndexerEvent, StatRecord};
use crate::util::Speedo;
use crate::{lerror, linfo};
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{Notify, Semaphore};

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
    /// Nebula se está cerrando.
    closing: AtomicBool,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct OpenItem {
    pub kind: String,
    pub value: String,
}

impl Engine {
    pub fn new(platform: Arc<dyn Platform>, paths: AppPaths, settings: Settings) -> Arc<Self> {
        let limiter = RateLimiter::default();
        limiter.set(settings.speed_limit_kbps.min(MAX_SPEED_KBPS) * 1024);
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
            closing: AtomicBool::new(false),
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

    pub fn shutdown(&self) {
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
        // Lo que ya ha llegado y espera a un disco lento: si no, habría que volver a bajarlo. Sin eternizarse, que
        // Windows y Docker solo dan unos segundos.
        self.disk.flush(Duration::from_secs(3));
        self.gen.fetch_add(1, Ordering::SeqCst);
        self.closing.store(true, Ordering::SeqCst);
        self.save_queue();
        self.save_history();
        self.save_indexer_stats();
        self.save_quotas();
        linfo!("{}", t!("log.closed"));
    }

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
        new.speed_limit_kbps = new.speed_limit_kbps.min(MAX_SPEED_KBPS);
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

    pub fn show_main(&self) {
        self.platform.show_main();
    }
}
