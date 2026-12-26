// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Cada conexión: pide artículos sin esperar al anterior, los decodifica y los manda a escribir.
use super::Engine;
use super::dispatch::{Outcome, Slot, Task};
use super::servers::ConnCounters;
use crate::config::ServerConfig;
use crate::conns::{unless_stopped, Gate};
use crate::lwarn;
use crate::nntp::{NntpConn, NntpError};
use crate::yenc::YencDecoder;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// Segundos sin trabajo antes de cerrar una conexión.
const IDLE_CLOSE: Duration = Duration::from_secs(40);

/// Una de las conexiones de un servidor: pide artículos y los pasa al disco. No espera a que llegue
/// uno para pedir el siguiente (`pipelining` en los ajustes del servidor), así que la distancia al
/// servidor deja de notarse.
pub(super) struct Worker {
    pub(super) e: Arc<Engine>,
    pub(super) cfg: ServerConfig,
    pub(super) sidx: usize,
    pub(super) gen: u64,
    pub(super) counters: Arc<ConnCounters>,
    pub(super) gate: Arc<Gate>,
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
    pub(super) async fn run(self) {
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
    pub(super) fn failed(&self, err: &NntpError, took: Duration) -> Duration {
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
    pub(super) async fn store(&self, task: Task, dec: &mut YencDecoder) {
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
