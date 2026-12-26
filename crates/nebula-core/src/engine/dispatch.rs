// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! El reparto: qué artículo se pide ahora y qué se hace con lo que llega.
use super::Engine;
use super::job::{Closing, Job, JobStatus, PostInfo, SegState};
use super::servers::{eligibility, needed_mask, pin_index};
use crate::disk::OutFile;
use crate::postproc::Failure;
use crate::stats;
use crate::util;
use crate::yenc::YencDecoder;
use crate::{lerror, linfo, lwarn};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

pub struct Task {
    pub job_id: String,
    pub file: u32,
    pub seg: u32,
    pub message_id: String,
    pub bytes: u64,
    /// Solo comprobar que existe (STAT), sin descargarlo.
    pub stat: bool,
}

/// Dónde va lo que ha llegado.
pub(super) enum Slot {
    File(Arc<OutFile>),
    /// El trabajo ya no está en la cola.
    Gone,
    /// El artículo dice que va en un sitio imposible.
    Bad,
}

/// Lo que puede traer un artículo. Los normales no llegan a 1 MB.
const MAX_ARTICLE: u64 = 16 * 1024 * 1024;

pub enum Outcome {
    Ok { crc_ok: bool },
    Missing,
    Retry,
    Returned,
}

impl Job {
    pub(super) fn take(&mut self, fi: u32, si: u32) -> Task {
        let seg = &mut self.files[fi as usize].segments[si as usize];
        seg.state = SegState::Active;
        if self.status == JobStatus::Queued {
            self.status = JobStatus::Downloading;
            if self.started_at.is_none() {
                self.started_at = Some(util::now_secs());
            }
        }
        Task {
            job_id: self.id.clone(),
            file: fi,
            seg: si,
            message_id: seg.message_id.clone(),
            bytes: seg.bytes,
            stat: false,
        }
    }

    fn take_check(&mut self, fi: u32, si: u32) -> Task {
        let mut t = self.take(fi, si);
        // Solo se pregunta si existe: el segmento sigue pendiente de descargar.
        self.files[fi as usize].segments[si as usize].state = SegState::Pending;
        t.stat = true;
        t
    }
}

impl Engine {
    pub fn next_task(&self, s: usize) -> Option<Task> {
        let mut guard = self.st.lock();
        let st = &mut *guard;
        // En pausa solo se descargan los trabajos forzados.
        let paused = st.paused;
        if paused && !st.jobs.iter().any(|j| j.priority >= crate::categories::PRIO_FORCE && j.status.is_download()) {
            return None;
        }
        let (_avail, higher, top) = eligibility(&st.servers, s)?;
        let bit = 1u64 << s;
        let servers = &st.servers;
        for job in st.jobs.iter_mut() {
            if !job.status.is_download() || job.debrid.is_some() || (paused && job.priority < crate::categories::PRIO_FORCE) {
                continue;
            }
            // Un trabajo limitado a un servidor solo lo descarga ese servidor, sea cual sea su prioridad.
            let pinned = pin_index(servers, job);
            if pinned.is_some_and(|p| p != s) {
                continue;
            }
            let (higher, top) = if pinned.is_some() { (0, true) } else { (higher, top) };
            if job.x.checking {
                let mut i = 0;
                while i < job.x.check_retry.len() {
                    let (fi, si) = job.x.check_retry[i];
                    let seg = &job.files[fi as usize].segments[si as usize];
                    if seg.state != SegState::Pending {
                        job.x.check_retry.swap_remove(i);
                        continue;
                    }
                    if seg.tried & bit == 0 && seg.tried & higher == higher {
                        job.x.check_retry.swap_remove(i);
                        return Some(job.take_check(fi, si));
                    }
                    i += 1;
                }
                if top {
                    if let Some((fi, si)) = job.x.check.pop_front() {
                        return Some(job.take_check(fi, si));
                    }
                }
                continue;
            }
            let mut i = 0;
            while i < job.retry.len() {
                let (fi, si) = job.retry[i];
                let seg = &job.files[fi as usize].segments[si as usize];
                if seg.state != SegState::Pending {
                    job.retry.swap_remove(i);
                    continue;
                }
                if seg.tried & bit == 0 && seg.tried & higher == higher {
                    job.retry.swap_remove(i);
                    return Some(job.take(fi, si));
                }
                i += 1;
            }
            if top {
                while let Some((fi, si)) = job.fresh.pop_front() {
                    let f = &job.files[fi as usize];
                    let seg = &f.segments[si as usize];
                    if f.held || seg.state != SegState::Pending {
                        continue;
                    }
                    // La precomprobación ya vio que este servidor no lo tiene: a los de respaldo.
                    if seg.tried & bit != 0 {
                        job.retry.push((fi, si));
                        continue;
                    }
                    return Some(job.take(fi, si));
                }
            }
        }
        None
    }

    pub fn complete(self: &Arc<Self>, t: &Task, s: usize, gen: u64, outcome: Outcome) {
        let (max_retries, abort_hopeless, direct_unpack) = {
            let st = self.settings.read();
            (st.max_retries, st.abort_hopeless, st.direct_unpack)
        };
        let stale = gen != self.gen.load(Ordering::SeqCst);
        let outcome = match outcome {
            Outcome::Missing | Outcome::Retry if stale => Outcome::Returned,
            o => o,
        };
        let mut start_pp = None;
        let mut hopeless = None;
        let mut quota_hit = None;
        let mut unpack = None;
        let closing;
        {
            let mut guard = self.st.lock();
            let st = &mut *guard;
            let mut counted = None;
            if !stale {
                if let Some(r) = st.servers.get_mut(s) {
                    if matches!(outcome, Outcome::Ok { .. } | Outcome::Missing) {
                        // Está vivo: los fallos de antes, de esta u otra conexión, ya no cuentan.
                        r.last_answer = Some(Instant::now());
                        r.fails = 0;
                    }
                    match outcome {
                        Outcome::Ok { .. } => {
                            r.articles_ok += 1;
                            r.bytes += t.bytes;
                            counted = Some(true);
                            if r.quota > 0 {
                                let u = st.quota.entry(r.id.clone()).or_insert_with(|| crate::quota::QuotaUse { used: 0, since: util::now_secs() });
                                u.used += t.bytes;
                                st.quota_dirty = true;
                                if u.used >= r.quota && !r.quota_hit {
                                    r.quota_hit = true;
                                    quota_hit = Some(r.name.clone());
                                }
                            }
                        }
                        Outcome::Missing => {
                            r.articles_missing += 1;
                            counted = Some(false);
                        }
                        _ => {}
                    }
                }
            }
            let Some(job) = st.jobs.iter_mut().find(|j| j.id == t.job_id) else { return };
            let needed = needed_mask(&st.servers, job);
            if let (Some(ok), Some(r)) = (counted, st.servers.get(s)) {
                stats::count(&mut job.server_use, &r.id, &r.name, ok, t.bytes);
            }
            let fi = t.file as usize;
            let si = t.seg as usize;
            // Con los servidores cambiados, `s` puede ser ya otro.
            let bit = if s < 64 && !stale { 1u64 << s } else { 0 };
            let seg = &mut job.files[fi].segments[si];
            if seg.state != SegState::Active {
                return;
            }
            let nobody_left = |tried: u64| needed != 0 && tried & needed == needed;
            enum Next {
                Done,
                Failed,
                Requeue,
            }
            let next = match outcome {
                Outcome::Ok { crc_ok: true } => Next::Done,
                Outcome::Ok { crc_ok: false } => {
                    seg.tried |= bit;
                    if nobody_left(seg.tried) {
                        // Ninguno lo tiene bien. Lo que ha llegado se queda en el archivo, pero cuenta como
                        // dañado: que lo arregle el PAR2 o que se sepa.
                        lwarn!("{}", t!("log.badCrcAll", id = t.message_id));
                        Next::Failed
                    } else {
                        lwarn!("{}", t!("log.badCrc", id = t.message_id));
                        Next::Requeue
                    }
                }
                Outcome::Missing => {
                    seg.tried |= bit;
                    seg.attempts = 0;
                    if nobody_left(seg.tried) {
                        Next::Failed
                    } else {
                        Next::Requeue
                    }
                }
                Outcome::Retry => {
                    seg.attempts += 1;
                    if seg.attempts > max_retries {
                        seg.tried |= bit;
                        seg.attempts = 0;
                    }
                    if nobody_left(seg.tried) {
                        Next::Failed
                    } else {
                        Next::Requeue
                    }
                }
                Outcome::Returned => Next::Requeue,
            };
            let lost = matches!(next, Next::Failed);
            match next {
                Next::Done => {
                    job.files[fi].segments[si].state = SegState::Done;
                    job.seg_done(fi, t.bytes);
                }
                Next::Failed => {
                    job.files[fi].segments[si].state = SegState::Failed;
                    job.seg_failed(fi, t.bytes);
                }
                Next::Requeue => {
                    job.files[fi].segments[si].state = SegState::Pending;
                    job.retry.push((t.file, t.seg));
                }
            }
            let was_complete = job.files[fi].complete;
            closing = job.finish_file(fi);
            if closing.is_none() && !was_complete && job.files[fi].complete && direct_unpack && job.wants_unpack() {
                job.x.unpacking = true;
                unpack = Some(job.id.clone());
            }
            if job.status.is_download() {
                if abort_hopeless && lost && (job.is_hopeless() || job.too_much_lost()) {
                    hopeless = Some((job.id.clone(), job.options.par2 && job.files.iter().any(|f| f.is_par2)));
                } else if job.download_done() {
                    job.status = JobStatus::Verifying;
                    job.post = Some(PostInfo { stage: "waiting".into(), ..Default::default() });
                    start_pp = Some(job.id.clone());
                }
            }
        }
        self.dirty.store(true, Ordering::Relaxed);
        if matches!(outcome, Outcome::Returned) {
            self.work.notify_one();
        }
        if let Some(name) = quota_hit {
            lwarn!("{}", t!("log.quotaReached", name = name));
            self.toast("info", t!("toast.quotaReached", name = name));
            self.work.notify_waiters();
        }
        if let Some(id) = unpack {
            let e = self.clone();
            crate::rt::spawn(async move { crate::postproc::direct_unpack(e, id).await });
        }
        if let Some((id, par2)) = hopeless {
            if let Some(c) = closing.and_then(|c| c.out) {
                c.close();
            }
            lerror!("{}", t!("log.hopeless", id = id));
            self.fail_job(&id, Failure::new("download", if par2 { t!("err.hopeless") } else { t!("err.hopelessNoPar2") }));
            return;
        }
        if let Some(c) = closing {
            self.close_file(&t.job_id, c);
        }
        if let Some(id) = start_pp {
            self.start_pp(id);
        }
    }

    /// Cierra un archivo ya descargado y le pone el nombre que traía yEnc. Se hace sin el cerrojo del
    /// estado porque puede tardar (una carpeta de red); el trabajo no pasa al post-procesado hasta que acaba.
    pub(super) fn close_file(self: &Arc<Self>, id: &str, c: Closing) {
        if let Some(out) = &c.out {
            out.close();
        }
        let renamed = c.rename.and_then(|(from, name)| {
            let to = from.with_file_name(&name);
            (util::exists(&from) && !util::exists(&to) && std::fs::rename(&from, &to).is_ok()).then_some(name)
        });
        let direct_unpack = self.settings.read().direct_unpack;
        let (mut start_pp, mut unpack) = (false, false);
        {
            let mut st = self.st.lock();
            let Some(job) = st.jobs.iter_mut().find(|j| j.id == id) else { return };
            if let Some(name) = renamed {
                job.files[c.fi].name = name;
            }
            job.x.closing = job.x.closing.saturating_sub(1);
            if direct_unpack && job.wants_unpack() {
                job.x.unpacking = true;
                unpack = true;
            }
            if job.status.is_download() && !job.x.checking && job.download_done() {
                job.status = JobStatus::Verifying;
                job.post = Some(PostInfo { stage: "waiting".into(), ..Default::default() });
                start_pp = true;
            }
        }
        if unpack {
            let (e, id) = (self.clone(), id.to_string());
            crate::rt::spawn(async move { crate::postproc::direct_unpack(e, id).await });
        }
        if start_pp {
            self.start_pp(id.to_string());
        }
    }

    /// Al abrir un archivo a medias, lo descargado antes ya no estaba: se vuelve a pedir.
    pub fn file_lost(&self, id: &str, fi: usize) {
        let mut st = self.st.lock();
        let Some(job) = st.jobs.iter_mut().find(|j| j.id == id) else { return };
        lwarn!("{}", t!("log.fileLost", name = job.name, file = job.files[fi].name));
        job.files[fi].synced.clear();
        let done: Vec<usize> = (0..job.files[fi].segments.len()).filter(|&i| job.files[fi].segments[i].state == SegState::Done).collect();
        for si in done {
            let s = &mut job.files[fi].segments[si];
            s.state = SegState::Pending;
            s.tried = 0;
            let bytes = s.bytes;
            let f = &mut job.files[fi];
            f.done_bytes -= bytes;
            f.remaining += 1;
            job.done_bytes -= bytes;
            job.remaining += 1;
            job.retry.push((fi as u32, si as u32));
        }
        drop(st);
        self.work.notify_waiters();
    }

    /// Resultado de un STAT de la precomprobación: `Some(existe)` o `None` si no se pudo preguntar.
    pub fn complete_check(self: &Arc<Self>, t: &Task, s: usize, gen: u64, found: Option<bool>) {
        let stale = gen != self.gen.load(Ordering::SeqCst);
        let found = if stale { None } else { found };
        let verdict = {
            let mut guard = self.st.lock();
            let st = &mut *guard;
            if let (Some(found), Some(r)) = (found, st.servers.get_mut(s)) {
                r.last_answer = Some(Instant::now());
                r.fails = 0;
                r.articles_missing += !found as u64;
            }
            let Some(job) = st.jobs.iter_mut().find(|j| j.id == t.job_id) else { return };
            if !job.x.checking {
                return;
            }
            let needed = needed_mask(&st.servers, job);
            let (fi, si) = (t.file as usize, t.seg as usize);
            let bit = if s < 64 { 1u64 << s } else { 0 };
            let seg = &mut job.files[fi].segments[si];
            match found {
                Some(true) => job.x.check_done += 1,
                Some(false) => {
                    seg.tried |= bit;
                    if needed != 0 && seg.tried & needed == needed {
                        seg.state = SegState::Failed;
                        job.seg_failed(fi, t.bytes);
                        job.x.check_done += 1;
                    } else {
                        job.x.check_retry.push((t.file, t.seg));
                    }
                }
                None => job.x.check_retry.push((t.file, t.seg)),
            }
            self.check_verdict(job)
        };
        self.dirty.store(true, Ordering::Relaxed);
        if found.is_none() {
            self.work.notify_one();
        }
        if let Some(v) = verdict {
            self.after_check(v);
        }
    }

    /// ¿Ha terminado (o fracasado ya) la precomprobación de este trabajo?
    pub(super) fn check_verdict(&self, job: &mut Job) -> Option<(String, String, bool, u32)> {
        if job.check_hopeless() {
            job.x.checking = false;
            return Some((job.id.clone(), job.name.clone(), false, job.failed_segs));
        }
        if job.x.check_done >= job.x.check_total {
            job.x.checking = false;
            job.x.check.clear();
            job.x.check_retry.clear();
            return Some((job.id.clone(), job.name.clone(), true, job.failed_segs));
        }
        None
    }

    pub(super) fn after_check(self: &Arc<Self>, (id, name, ok, missing): (String, String, bool, u32)) {
        if ok {
            linfo!("{}", t!("log.precheckDone", name = name, n = missing));
            let pp = {
                let mut st = self.st.lock();
                match st.jobs.iter_mut().find(|j| j.id == id) {
                    Some(job) if job.download_done() && job.status.is_download() => {
                        job.status = JobStatus::Verifying;
                        job.post = Some(PostInfo { stage: "waiting".into(), ..Default::default() });
                        true
                    }
                    _ => false,
                }
            };
            if pp {
                self.start_pp(id);
            }
            self.work.notify_waiters();
        } else {
            lerror!("{}", t!("log.precheckFailed", name = name, n = missing));
            self.fail_job(&id, Failure::new("download", t!("err.precheckFailed", n = missing)));
        }
    }

    /// Devuelve una tarea sin resultado (conexión caída, motor reiniciado…).
    pub(super) fn give_back(self: &Arc<Self>, t: &Task, s: usize, gen: u64) {
        if t.stat {
            self.complete_check(t, s, gen, None);
        } else {
            self.complete(t, s, gen, Outcome::Returned);
        }
    }

    /// Dónde escribir un artículo ya decodificado. No toca el disco: de eso se encarga su hilo.
    pub(super) fn out_file(&self, t: &Task, dec: &YencDecoder) -> Slot {
        let mut st = self.st.lock();
        let Some(job) = st.jobs.iter_mut().find(|j| j.id == t.job_id) else { return Slot::Gone };
        let fi = t.file as usize;
        let f = &job.files[fi];
        // La posición y el tamaño los pone quien hizo la publicación. Con uno absurdo, el disco falla y la
        // descarga se para una y otra vez; así solo se pierde ese artículo.
        let max = f.bytes.saturating_mul(2).max(f.segments.len() as u64 * MAX_ARTICLE);
        if dec.offset().saturating_add(dec.data.len() as u64) > max {
            return Slot::Bad;
        }
        let real = f.yenc_name.clone().or_else(|| dec.name.clone());
        if let Some(h) = &f.handle {
            return Slot::File(h.clone());
        }
        // Si Nebula se cerró de golpe justo después de ponerle el nombre definitivo, sigue con ese.
        let renamed = real.as_deref().map(util::sanitize_filename).filter(|n| *n != f.name && !job.files.iter().any(|x| x.name == *n));
        let out = OutFile::new(
            job.work_dir.join(&f.name),
            renamed.map(|n| job.work_dir.join(n)),
            dec.total_size.filter(|&s| s <= max).unwrap_or(0),
            f.done_bytes > 0,
        );
        let f = &mut job.files[fi];
        f.yenc_name = real;
        f.handle = Some(out.clone());
        Slot::File(out)
    }

    pub fn write_error(self: &Arc<Self>, t: &Task, s: usize, gen: u64, err: std::io::Error) {
        let full = crate::disk::is_full(&err);
        if full {
            // Antes de devolver el artículo: que no lo coja otra conexión para nada.
            self.disk_full();
            // Un trabajo forzado baja aunque la cola esté en pausa: hay que pararlo a él.
            let mut st = self.st.lock();
            if let Some(job) = st.jobs.iter_mut().find(|j| j.id == t.job_id && j.priority >= crate::categories::PRIO_FORCE) {
                if job.status.is_download() {
                    job.status = JobStatus::Paused;
                    job.error = Some(t!("toast.diskFull"));
                }
            }
        }
        self.complete(t, s, gen, Outcome::Returned);
        if !full {
            let msg = t!("err.diskWrite", error = err);
            lerror!("{}", msg);
            let mut st = self.st.lock();
            let mut first = false;
            if let Some(job) = st.jobs.iter_mut().find(|j| j.id == t.job_id) {
                first = job.status.is_download();
                if first {
                    job.status = JobStatus::Paused;
                    job.error = Some(msg.clone());
                }
                // Al reanudar se abren otra vez: si el disco se ha desconectado, los de ahora ya no sirven.
                for f in job.files.iter_mut() {
                    f.handle = None;
                }
            }
            drop(st);
            if first {
                self.toast("error", msg);
            }
        }
    }

    /// No queda sitio en el disco: se pausa la cola y se avisa, una sola vez aunque fallen a la vez
    /// las escrituras de todas las conexiones.
    pub fn disk_full(&self) {
        if self.st.lock().paused {
            return;
        }
        lerror!("{}", t!("log.diskFull"));
        self.set_paused(true);
        self.toast("error", t!("toast.diskFull"));
    }
}
