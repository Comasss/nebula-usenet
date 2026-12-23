// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Cuántas conexiones abre cada servidor, y cuándo.
//!
//! - Se empieza por una; cuando el servidor la acepta, se abren las demás. Así una contraseña mal
//!   escrita es un intento fallido y no cincuenta, que a más de un proveedor le bastan para bloquear
//!   la cuenta.
//! - Si el servidor rechaza alguna mientras otras funcionan (demasiadas conexiones), se sigue con
//!   las que admite y se prueba una más cada cierto tiempo, cada vez más espaciado, hasta volver a
//!   las configuradas.
//! - Si las rechaza todas (las usa otro equipo, o aún cuenta las que se acaban de cerrar), se prueba
//!   con una: a los pocos segundos, y luego cada vez más espaciado.
//! - Al cambiar los ajustes, las conexiones nuevas esperan a que se cierren las de antes: entre
//!   todas nunca pasan del máximo de la cuenta.
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// Espera antes de probar una conexión más que las que admite el servidor. Se dobla hasta `MAX`.
const FIRST_WAIT: Duration = Duration::from_secs(30);
const MAX_WAIT: Duration = Duration::from_secs(300);
/// Segundos antes de volver a probar cuando no entra ninguna.
const REFUSED_WAIT: [u64; 7] = [2, 5, 15, 30, 60, 120, 300];
/// Cuánto se espera, como mucho, a que se cierren las conexiones de antes de cambiar los ajustes, y
/// después, para que el servidor se entere.
const OLD_WAIT: Duration = Duration::from_secs(15);
const SETTLE: Duration = Duration::from_millis(300);
/// Conexiones caídas con varias peticiones en vuelo, sin que ninguna haya ido bien, para dejar de
/// pedir por adelantado a ese servidor.
const PIPE_FAILS: u32 = 3;

/// Permiso para abrir una conexión.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ticket {
    /// Es la de prueba, por encima de las que el servidor admitía.
    probe: bool,
}

/// Una conexión rechazada por el servidor.
#[derive(Debug, PartialEq)]
pub struct Rejection {
    /// No hay ninguna otra que funcione: el problema es del servidor (o de la cuenta) entero.
    pub alone: bool,
    /// La primera vez desde que admitía todas.
    pub first: bool,
}

pub struct Gate {
    st: Mutex<State>,
    stop: watch::Sender<bool>,
    /// Peticiones que se mandan seguidas por conexión, sin esperar a la respuesta de la anterior.
    depth: AtomicU32,
    pipe_ok: AtomicBool,
    pipe_fails: AtomicU32,
}

struct State {
    max: u32,
    /// Abiertas o abriéndose.
    open: u32,
    /// Las que el servidor deja tener ahora.
    allowed: u32,
    /// Alguna ha entrado desde el arranque o el último fallo de acceso.
    proven: bool,
    /// El servidor admite menos de `max`.
    limited: bool,
    probe_at: Instant,
    wait: Duration,
    /// Veces seguidas que no ha entrado ninguna, y hasta cuándo no se prueba.
    refused: usize,
    hold: Instant,
    /// Las de antes de cambiar los ajustes, hasta que se cierren.
    before: Vec<Arc<Gate>>,
    before_until: Instant,
}

impl Gate {
    /// `before`: las del mismo servidor que se están cerrando.
    pub fn new(max: u32, depth: u32, before: Vec<Arc<Gate>>) -> Arc<Self> {
        let now = Instant::now();
        // Las que a su vez esperaban a otras (dos cambios seguidos) también cuentan.
        let older: Vec<Arc<Gate>> = before.iter().flat_map(|g| g.st.lock().before.clone()).collect();
        Arc::new(Gate {
            st: Mutex::new(State {
                max: max.max(1),
                open: 0,
                allowed: 1,
                proven: false,
                limited: false,
                probe_at: now,
                wait: FIRST_WAIT,
                refused: 0,
                hold: now,
                before: before.into_iter().chain(older).collect(),
                before_until: now + OLD_WAIT,
            }),
            stop: watch::channel(false).0,
            depth: AtomicU32::new(depth.max(1)),
            pipe_ok: AtomicBool::new(false),
            pipe_fails: AtomicU32::new(0),
        })
    }

    pub fn open(&self) -> u32 {
        self.st.lock().open
    }

    /// Pide permiso para abrir una conexión. Quien lo recibe tiene que acabar llamando a `closed`
    /// o a `rejected`.
    pub fn try_open(&self, now: Instant) -> Option<Ticket> {
        let s = &mut *self.st.lock();
        if !s.before.is_empty() {
            if now < s.before_until && s.before.iter().any(|g| g.open() > 0) {
                return None;
            }
            s.before.clear();
            s.hold = now + SETTLE;
        }
        if now < s.hold || s.open >= s.max {
            return None;
        }
        if s.open < s.allowed {
            s.open += 1;
            return Some(Ticket { probe: false });
        }
        if s.proven && s.allowed < s.max && now >= s.probe_at {
            s.allowed += 1;
            s.open += 1;
            s.probe_at = now + s.wait;
            s.wait = (s.wait * 2).min(MAX_WAIT);
            return Some(Ticket { probe: true });
        }
        None
    }

    /// El servidor la ha aceptado. Devuelve si ahora se pueden abrir más.
    pub fn accepted(&self, t: Ticket, now: Instant) -> bool {
        let s = &mut *self.st.lock();
        s.refused = 0;
        if !s.proven {
            s.proven = true;
            s.allowed = s.max;
            s.limited = false;
            s.wait = FIRST_WAIT;
        } else if t.probe {
            // Ha entrado una más: se prueba otra enseguida.
            s.probe_at = now;
            s.wait = FIRST_WAIT;
            s.limited = s.allowed < s.max;
        }
        s.open < s.max
    }

    /// Una conexión se ha cerrado (o no se ha llegado a usar el permiso).
    pub fn closed(&self) {
        let s = &mut *self.st.lock();
        s.open = s.open.saturating_sub(1);
    }

    /// El servidor la ha rechazado: demasiadas conexiones, o usuario y contraseña que no valen.
    pub fn rejected(&self, now: Instant) -> Rejection {
        let s = &mut *self.st.lock();
        s.open = s.open.saturating_sub(1);
        let first = !s.limited;
        if first {
            s.limited = true;
            s.probe_at = now + s.wait;
            s.wait = (s.wait * 2).min(MAX_WAIT);
        }
        s.allowed = s.open.max(1);
        let alone = s.open == 0;
        if alone {
            // Se vuelve a empezar por una, dentro de un rato.
            s.proven = false;
            s.hold = now + Duration::from_secs(REFUSED_WAIT[s.refused.min(REFUSED_WAIT.len() - 1)]);
            s.refused += 1;
        }
        Rejection { alone, first }
    }

    // ---- Peticiones por adelantado ----

    pub fn depth(&self) -> usize {
        self.depth.load(Ordering::Relaxed) as usize
    }

    /// Con este servidor, de uno en uno. Devuelve si antes no era así.
    pub fn one_by_one(&self) -> bool {
        self.depth.swap(1, Ordering::Relaxed) > 1
    }

    /// Ha llegado bien la respuesta a algo pedido por adelantado.
    pub fn pipe_worked(&self) {
        self.pipe_ok.store(true, Ordering::Relaxed);
    }

    /// La conexión se ha caído esperando algo pedido por adelantado. Devuelve si por ello se deja de
    /// hacer con este servidor (solo si nunca le ha funcionado).
    pub fn pipe_failed(&self) -> bool {
        if self.pipe_ok.load(Ordering::Relaxed) || self.depth() == 1 {
            return false;
        }
        self.pipe_fails.fetch_add(1, Ordering::Relaxed) + 1 >= PIPE_FAILS && self.one_by_one()
    }

    // ---- Parada ----

    /// Las conexiones de este reparto se tienen que cerrar ya.
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }

    pub fn stopped(&self) -> watch::Receiver<bool> {
        self.stop.subscribe()
    }
}

/// Espera a `f`, salvo que haya que parar antes.
pub async fn unless_stopped<T>(stop: &mut watch::Receiver<bool>, f: impl std::future::Future<Output = T>) -> Option<T> {
    tokio::select! {
        biased;
        _ = stop.wait_for(|s| *s) => None,
        v = f => Some(v),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Abre todas las que se pueden y devuelve cuántas.
    fn fill(g: &Gate, now: Instant) -> usize {
        std::iter::from_fn(|| g.try_open(now)).count()
    }

    #[test]
    fn one_connection_until_the_server_accepts_it() {
        let g = Gate::new(20, 1, vec![]);
        let t0 = Instant::now();
        let t = g.try_open(t0).unwrap();
        // Con la contraseña sin comprobar no se abre ninguna más.
        assert_eq!(g.try_open(t0), None);
        // No entra: otra a los 2 s, la siguiente a los 5…
        assert_eq!(g.rejected(t0), Rejection { alone: true, first: true });
        assert_eq!(fill(&g, t0 + Duration::from_secs(1)), 0);
        let t0 = t0 + Duration::from_secs(2);
        assert_eq!(fill(&g, t0), 1);
        assert!(g.rejected(t0).alone);
        assert_eq!(fill(&g, t0 + Duration::from_secs(4)), 0);
        let t0 = t0 + Duration::from_secs(5);
        assert_eq!(fill(&g, t0), 1);
        assert!(g.accepted(t, t0));
        assert_eq!(fill(&g, t0), 19);
        assert_eq!((g.open(), g.try_open(t0)), (20, None));
        // Las que se caen se vuelven a abrir.
        g.closed();
        assert_eq!(fill(&g, t0), 1);
    }

    #[test]
    fn a_connection_limit_is_not_forever() {
        let g = Gate::new(20, 1, vec![]);
        let t0 = Instant::now();
        let t = g.try_open(t0).unwrap();
        g.accepted(t, t0);
        fill(&g, t0);
        // De las 20, el servidor solo admite 8.
        assert_eq!(g.rejected(t0), Rejection { alone: false, first: true });
        for _ in 0..11 {
            assert_eq!(g.rejected(t0), Rejection { alone: false, first: false });
        }
        assert_eq!((g.open(), g.try_open(t0)), (8, None));
        // A los 30 s se prueba una más, y solo una; si no entra, la siguiente a los 60.
        let t1 = t0 + Duration::from_secs(30);
        assert_eq!(g.try_open(t1), Some(Ticket { probe: true }));
        assert_eq!(g.try_open(t1), None);
        g.rejected(t1);
        assert_eq!(g.try_open(t1 + Duration::from_secs(59)), None);
        let t2 = t1 + Duration::from_secs(60);
        let probe = g.try_open(t2).unwrap();
        // Esta vez entra (se han cerrado las que había en otro equipo): suben hasta las 20.
        assert!(g.accepted(probe, t2));
        while let Some(t) = g.try_open(t2) {
            g.accepted(t, t2);
        }
        assert_eq!(g.open(), 20);
        // Otro límite más tarde vuelve a empezar por 30 s.
        assert!(g.rejected(t2).first);
        assert_eq!(g.try_open(t2 + Duration::from_secs(29)), None);
        assert!(g.try_open(t2 + Duration::from_secs(30)).is_some());
    }

    #[test]
    fn new_connections_wait_for_the_old_ones() {
        let old = Gate::new(10, 1, vec![]);
        let t0 = Instant::now();
        old.accepted(old.try_open(t0).unwrap(), t0);
        assert_eq!(fill(&old, t0), 9);
        // Dos cambios de ajustes seguidos: las terceras también esperan a las primeras.
        let new = Gate::new(10, 1, vec![old.clone()]);
        let third = Gate::new(10, 1, vec![new.clone()]);
        let t1 = t0 + Duration::from_secs(5);
        assert_eq!((new.try_open(t1), third.try_open(t1)), (None, None));
        for _ in 0..10 {
            old.closed();
        }
        // Ya no queda ninguna; se da un respiro para que el servidor se entere.
        assert_eq!(third.try_open(t1), None);
        assert!(third.try_open(t1 + SETTLE).is_some());
        // Si alguna se queda colgada, no se espera para siempre.
        let stuck = Gate::new(10, 1, vec![]);
        assert_eq!(fill(&stuck, Instant::now()), 1);
        let next = Gate::new(10, 1, vec![stuck]);
        let late = Instant::now() + OLD_WAIT;
        assert_eq!(next.try_open(late - Duration::from_secs(1)), None);
        assert_eq!(next.try_open(late), None);
        assert!(next.try_open(late + SETTLE).is_some());
    }

    #[test]
    fn pipelining_turns_itself_off() {
        let g = Gate::new(10, 4, vec![]);
        assert_eq!(g.depth(), 4);
        assert!(!g.pipe_failed() && !g.pipe_failed());
        assert!(g.pipe_failed());
        assert_eq!(g.depth(), 1);
        // Donde ha funcionado alguna vez, un corte es solo un corte.
        let g = Gate::new(10, 4, vec![]);
        g.pipe_worked();
        for _ in 0..10 {
            assert!(!g.pipe_failed());
        }
        assert_eq!(g.depth(), 4);
    }
}
