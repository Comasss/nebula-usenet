// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Los servidores: cuáles se pueden usar, para qué artículos, qué se hace cuando fallan y sus cuotas.
use super::Engine;
use super::job::Job;
use super::worker::Worker;
use crate::config::{ServerConfig, Settings};
use crate::conns::{Gate, Rejection};
use crate::nntp::{NntpConn, NntpError};
use crate::{lerror, linfo, lwarn};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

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
    pub(super) last_answer: Option<Instant>,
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
    pub(super) fn available(&self, now: Instant) -> bool {
        !self.quota_hit && self.down_until.is_none_or(|t| now >= t)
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
pub(super) fn pin_index(servers: &[ServerRt], job: &Job) -> Option<usize> {
    let id = job.server.as_deref()?;
    servers.iter().position(|r| r.id == id).filter(|i| *i < 64)
}

fn mask(servers: &[ServerRt], which: impl Fn(&ServerRt) -> bool) -> u64 {
    servers.iter().enumerate().filter(|(_, r)| which(r)).fold(0u64, |m, (i, _)| m | (1 << i))
}

pub(super) fn avail_mask(servers: &[ServerRt]) -> u64 {
    let now = Instant::now();
    mask(servers, |r| r.available(now))
}

/// Servidores que tienen que decir que no tienen un artículo para darlo por perdido. Que uno no conteste
/// durante un rato no es que no lo tenga. 0 = ahora mismo no se puede decidir nada.
pub(super) fn needed_mask(servers: &[ServerRt], job: &Job) -> u64 {
    // Un trabajo limitado a un servidor solo depende de él.
    if let Some(p) = pin_index(servers, job) {
        return 1u64 << p;
    }
    let now = Instant::now();
    mask(servers, |r| r.counts(now))
}

/// (máscara disponibles, máscara de servidores con más prioridad, ¿es del nivel principal?)
pub(super) fn eligibility(servers: &[ServerRt], s: usize) -> Option<(u64, u64, bool)> {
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

    /// Reinicia las cuotas cuyo periodo terminó y vuelve a usar esos servidores.
    pub(super) fn roll_quotas(&self) {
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

    pub(super) fn save_quotas(&self) {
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
}
