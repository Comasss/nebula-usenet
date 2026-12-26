// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! El límite de velocidad: un saldo de bytes que admite deuda.
use parking_lot::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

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
