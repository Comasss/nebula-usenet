// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! La cola: añadir, quitar, ordenar, pausar y cambiar lo que hay en ella.
use super::Engine;
use super::job::{Job, JobFile, JobOptions, JobStatus, smallest_vols};
use super::saved::parts_file;
use super::servers::pinned_server;
use super::views::{FileView, NzbPreview, PreviewFile};
use crate::config::write_atomic;
use crate::debrid_job::DebridJob;
use crate::nzb::{self, Nzb};
use crate::par2::SetId;
use crate::util;
use crate::{linfo, lwarn};
use serde::Deserialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub struct PendingNzb {
    pub nzb: Nzb,
    pub raw: Vec<u8>,
    pub name: String,
    pub created: Instant,
    pub indexer: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddRequest {
    pub token: String,
    pub name: String,
    pub dest_dir: String,
    pub password: Option<String>,
    pub paused: bool,
    pub top: bool,
    /// Sin opciones se usan las de la categoría (o las globales).
    #[serde(default)]
    pub options: Option<JobOptions>,
    /// "nntp", "debrid", id de un servicio debrid o nada (el de la categoría o el predeterminado).
    #[serde(default)]
    pub via: Option<String>,
    /// Categoría; sin ella se usa el mapeo de categorías Newznab (`newznab`) o Default.
    #[serde(default)]
    pub category: Option<String>,
    /// Prioridad (-1 baja, 0 normal, 1 alta, 2 forzar); sin ella, la de la categoría.
    #[serde(default)]
    pub priority: Option<i32>,
    /// Categorías Newznab del resultado del indexador, para elegir la categoría.
    #[serde(default)]
    pub newznab: Vec<u32>,
    /// Añadir aunque parezca repetido.
    #[serde(default)]
    pub force: bool,
}

/// Por qué no ha entrado un NZB en la cola.
#[derive(Debug, Default, Clone)]
pub struct Refused {
    pub error: String,
    /// Por lo que es (repetido, con archivos no deseados) y no por un problema que se pueda pasar solo.
    pub rejected: bool,
}

impl From<String> for Refused {
    fn from(error: String) -> Self {
        Self { error, rejected: false }
    }
}

impl AddRequest {
    /// Petición con todo por defecto (lo decide la categoría) para un NZB ya en vista previa.
    pub fn with_defaults(preview: &NzbPreview, paused: bool) -> Self {
        AddRequest {
            token: preview.token.clone(),
            name: preview.name.clone(),
            dest_dir: String::new(),
            password: preview.password.clone(),
            paused,
            top: false,
            options: None,
            via: None,
            category: None,
            priority: None,
            newznab: Vec::new(),
            force: false,
        }
    }
}

/// Dónde entra en la cola un trabajo de prioridad `priority`: detrás de los que tienen la misma
/// o más prioridad, delante de los de menos. Con `top`, delante de todos los de su prioridad.
/// Los trabajos en post-procesado no se adelantan.
pub(super) fn queue_position(jobs: &[Job], priority: i32, top: bool) -> usize {
    jobs.iter()
        .position(|j| !j.status.is_pp() && if top { j.priority <= priority } else { j.priority < priority })
        .unwrap_or(jobs.len())
}

impl Engine {
    pub fn register_pending(&self, raw: Vec<u8>, name_hint: &str, strong_hint: bool, source: String) -> Result<NzbPreview, String> {
        let nzb = nzb::parse(&raw)?;
        let hint = name_hint
            .trim()
            .trim_end_matches(".gz")
            .trim_end_matches(".GZ")
            .trim_end_matches(".nzb")
            .trim_end_matches(".NZB")
            .trim()
            .to_string();
        let fallback = || {
            nzb.files
                .iter()
                .find(|f| !f.is_par2())
                .map(|f| f.filename.split('.').next().unwrap_or(&f.filename).to_string())
                .unwrap_or_else(|| t!("job.defaultName"))
        };
        let raw_name = if strong_hint && !hint.is_empty() {
            hint.clone()
        } else if let Some(t) = &nzb.title {
            t.clone()
        } else if !hint.is_empty() {
            hint.clone()
        } else {
            fallback()
        };
        let (name, pw_in_name) = util::split_password(&raw_name);
        let name = util::sanitize_filename(&name);
        let password = nzb.password.clone().or(pw_in_name);

        let settings = self.settings.read().clone();
        let par2_bytes: u64 = nzb.files.iter().filter(|f| f.is_par2()).map(|f| f.bytes).sum();
        let total: u64 = nzb.files.iter().map(|f| f.bytes).sum();
        let mut groups: Vec<String> = Vec::new();
        for f in &nzb.files {
            for g in &f.groups {
                if !groups.contains(g) && groups.len() < 6 {
                    groups.push(g.clone());
                }
            }
        }
        let oldest = nzb.files.iter().map(|f| f.date).filter(|d| *d > 0).min().unwrap_or(0);
        let retention_warning = if oldest > 0 {
            let age_days = util::now_secs().saturating_sub(oldest) / 86400;
            let ret = settings.servers.iter().filter(|s| s.enabled).map(|s| s.retention_days).max().unwrap_or(0);
            if ret > 0 && age_days as u32 > ret {
                Some(t!("warn.retention", age = age_days, days = ret))
            } else {
                None
            }
        } else {
            None
        };
        let archive_re = regex::Regex::new(r"(?i)\.(rar|r\d{2}|7z|zip|\d{3})$").unwrap();
        let preview = NzbPreview {
            token: util::new_id(),
            name: name.clone(),
            source: source.clone(),
            password,
            total_bytes: total,
            data_bytes: total - par2_bytes,
            par2_bytes,
            par2_blocks: nzb.files.iter().filter_map(|f| f.vol_blocks()).sum(),
            file_count: nzb.files.len(),
            segment_count: nzb.files.iter().map(|f| f.segments.len()).sum(),
            has_archives: nzb.files.iter().any(|f| archive_re.is_match(&f.filename)),
            groups,
            oldest_post: oldest,
            files: nzb
                .files
                .iter()
                .take(400)
                .map(|f| PreviewFile { name: f.filename.clone(), bytes: f.bytes, par2: f.is_par2() })
                .collect(),
            default_dir: settings.download_dir.clone(),
            retention_warning,
        };
        self.st
            .lock()
            .pending
            .insert(preview.token.clone(), PendingNzb { nzb, raw, name, created: Instant::now(), indexer: None });
        Ok(preview)
    }

    /// Anota de qué indexador viene un NZB pendiente de añadir.
    pub fn set_pending_indexer(&self, token: &str, indexer: String) {
        if let Some(p) = self.st.lock().pending.get_mut(token) {
            p.indexer = Some(indexer);
        }
    }

    /// NZB ya descargado de una vista previa (para guardarlo sin volver a pedirlo).
    pub fn pending_nzb(&self, token: &str) -> Option<(Vec<u8>, String)> {
        let st = self.st.lock();
        st.pending.get(token).map(|p| (p.raw.clone(), p.name.clone()))
    }

    pub fn discard_pending(&self, token: &str) {
        self.st.lock().pending.remove(token);
    }

    /// Carpeta temporal de un trabajo. Lleva su id: dos descargas con el mismo nombre no la comparten.
    pub(super) fn work_dir_for(&self, dest: &Path, name: &str, id: &str) -> PathBuf {
        let inc = self.settings.read().incomplete_dir.trim().to_string();
        let base = if inc.is_empty() { dest.join(crate::postproc::INCOMPLETE) } else { PathBuf::from(inc) };
        base.join(format!("{}.{}", util::clip_name(name, 100, 160).trim_end_matches(['.', ' ']), &id[..8]))
    }

    /// Nombre de una descarga igual en la cola o ya completada, si la hay.
    pub fn find_duplicate(&self, name: &str, fingerprint: &str) -> Option<String> {
        let key = util::dup_key(name);
        let same = |n: &str, fp: &str| (!key.is_empty() && util::dup_key(n) == key) || (!fingerprint.is_empty() && fp == fingerprint);
        let st = self.st.lock();
        st.jobs
            .iter()
            .filter(|j| !j.pp_only)
            .find(|j| same(&j.name, &j.x.fingerprint))
            .map(|j| j.name.clone())
            .or_else(|| st.history.iter().filter(|h| h.status == "completed").find(|h| same(&h.name, &h.fingerprint)).map(|h| h.name.clone()))
    }

    pub fn add_job(self: &Arc<Self>, req: AddRequest) -> Result<String, String> {
        self.try_add(req).map_err(|r| r.error)
    }

    pub fn try_add(self: &Arc<Self>, req: AddRequest) -> Result<String, Refused> {
        let token = req.token.clone();
        let pending = self.st.lock().pending.remove(&token).ok_or_else(|| t!("err.previewExpiredReAdd"))?;
        let added = self.add_pending(&pending, req);
        if added.is_err() {
            // No se ha añadido: el NZB ya está bajado, que se pueda corregir y volver a intentarlo.
            self.st.lock().pending.insert(token, pending);
        }
        added
    }

    fn add_pending(self: &Arc<Self>, pending: &PendingNzb, req: AddRequest) -> Result<String, Refused> {
        // La categoría pone lo que la petición no trae: carpeta, método, prioridad y post-procesado.
        let cat = crate::categories::resolve(&self.settings.read(), req.category.as_deref(), &req.newznab);
        let dest = if req.dest_dir.trim().is_empty() { cat.dest_dir.clone() } else { PathBuf::from(req.dest_dir.trim()) };
        let req = AddRequest {
            via: req.via.filter(|v| !v.trim().is_empty()).or(cat.via.clone()),
            options: Some(req.options.clone().unwrap_or(cat.options.clone())),
            priority: Some(crate::categories::clamp_priority(req.priority.unwrap_or(cat.priority))),
            ..req
        };
        let name = if req.name.trim().is_empty() { pending.name.clone() } else { util::sanitize_filename(req.name.trim()) };
        let fingerprint = nzb::fingerprint(&pending.nzb);
        let (dup_action, unwanted_action, unwanted, precheck) = {
            let s = self.settings.read();
            (s.duplicate_action.clone(), s.unwanted_action.clone(), s.unwanted_extensions.clone(), s.precheck)
        };
        let mut notes: Vec<String> = Vec::new();
        let mut force_pause = false;
        if !req.force && dup_action != "off" {
            if let Some(other) = self.find_duplicate(&name, &fingerprint) {
                lwarn!("{}", t!("log.duplicate", name = name, other = other));
                match dup_action.as_str() {
                    "skip" => return Err(Refused { error: t!("err.duplicate", name = other), rejected: true }),
                    "pause" => force_pause = true,
                    _ => {}
                }
                notes.push(t!("warn.duplicate", name = other));
            }
        }
        let bad: Vec<String> = if unwanted_action == "off" {
            Vec::new()
        } else {
            pending.nzb.files.iter().map(|f| f.filename.clone()).filter(|n| util::has_extension(n, &unwanted)).collect()
        };
        if !bad.is_empty() {
            let list = bad.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
            lwarn!("{}", t!("log.unwanted", name = name, files = list));
            match unwanted_action.as_str() {
                "fail" => return Err(Refused { error: t!("err.unwanted", files = list), rejected: true }),
                "skip" => notes.push(t!("warn.unwantedSkipped", files = list)),
                _ => notes.push(t!("warn.unwanted", files = list)),
            }
        }
        std::fs::create_dir_all(&dest)
            .map_err(|e| t!("err.createDest", path = dest.display(), error = e))?;
        let id = util::new_id();
        let nzb_path = self.paths.nzb.join(format!("{}.nzb", id));
        write_atomic(&nzb_path, &pending.raw).map_err(|e| t!("err.saveNzb", error = e))?;
        let work_dir = self.work_dir_for(&dest, &name, &id);
        let password = req.password.filter(|p| !p.trim().is_empty());
        let options = req.options.clone().unwrap_or_default();
        let via = crate::debrid_job::resolve(&self.settings.read(), req.via.as_deref());
        let via_label = via.as_ref().map(|(c, _)| format!(" ({})", t!("log.via", name = c.label()))).unwrap_or_default();
        let mut job = match via {
            Some((cfg, auto)) => {
                let estimate = pending.nzb.files.iter().filter(|f| !f.is_par2()).map(|f| f.bytes).sum();
                Job::new_debrid(id.clone(), name.clone(), nzb_path, dest, work_dir, password, options, DebridJob::new(&cfg, auto, estimate))
            }
            None => Job::build(id.clone(), name.clone(), nzb_path, dest, work_dir, password, options, &pending.nzb),
        };
        let pin = if job.debrid.is_none() { pinned_server(&self.settings.read(), req.via.as_deref()) } else { None };
        let via_label = match &pin {
            Some((_, n)) => format!(" ({})", t!("log.via", name = n)),
            None => via_label,
        };
        if let Some((sid, sname)) = pin {
            job.server = Some(sid);
            job.server_name = Some(sname);
        }
        if req.paused || force_pause {
            job.status = JobStatus::Paused;
        }
        job.x.fingerprint = fingerprint;
        if !notes.is_empty() {
            job.warning = Some(notes.join(" "));
        }
        if job.debrid.is_none() {
            if unwanted_action == "skip" && !bad.is_empty() {
                job.hold(&unwanted);
            }
            if precheck {
                job.start_check();
            }
        }
        job.indexer = pending.indexer.clone();
        job.category = cat.category.clone();
        job.priority = req.priority.unwrap_or(crate::categories::PRIO_NORMAL);
        let empty = job.download_done();
        {
            let mut st = self.st.lock();
            let pos = queue_position(&st.jobs, job.priority, req.top);
            st.jobs.insert(pos, job);
        }
        let cat_label = if crate::categories::is_default(&cat.category) { String::new() } else { format!(" [{}]", cat.category) };
        linfo!("{}{}{}", t!("log.added", name = name), cat_label, via_label);
        crate::finish::on_job_added(self);
        self.save_queue();
        self.work.notify_waiters();
        self.debrid_schedule();
        if empty && !req.paused {
            self.start_pp(id.clone());
        }
        Ok(id)
    }

    pub fn set_paused(&self, paused: bool) {
        self.st.lock().paused = paused;
        if !paused {
            self.work.notify_waiters();
        }
        linfo!("{}", if paused { t!("log.queuePaused") } else { t!("log.queueResumed") });
        self.platform.tray_paused(paused);
        self.save_queue();
    }

    pub fn pause_job(&self, id: &str) {
        let mut st = self.st.lock();
        if let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) {
            if j.status.is_download() {
                j.status = JobStatus::Paused;
                j.speedo.reset();
            }
        }
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn resume_job(self: &Arc<Self>, id: &str) {
        let mut start = false;
        {
            let mut st = self.st.lock();
            if let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) {
                if j.status == JobStatus::Paused {
                    j.error = None;
                    if j.download_done() {
                        j.status = JobStatus::Verifying;
                        start = true;
                    } else {
                        j.status = JobStatus::Queued;
                    }
                }
            }
        }
        self.dirty.store(true, Ordering::Relaxed);
        self.work.notify_waiters();
        self.debrid_schedule();
        if start {
            self.start_pp(id.to_string());
        }
    }

    pub fn remove_job(&self, id: &str, delete_files: bool) {
        let job = {
            let mut st = self.st.lock();
            let Some(pos) = st.jobs.iter().position(|j| j.id == id) else { return };
            st.jobs.remove(pos)
        };
        job.cancel.cancel();
        self.debrid_forget(&job);
        linfo!("{}", t!("log.removed", name = job.name));
        let staging = crate::postproc::staging_dir(&job.dest_dir, &job.work_dir);
        // Lo que se haya extraído no es más que una copia de lo descargado, salvo a mitad de la entrega.
        let keep = !delete_files && job.x.moving.is_some();
        let mut dirs = if keep { Vec::new() } else { vec![staging] };
        if delete_files {
            dirs.push(job.work_dir.clone());
        }
        self.forget_files(std::slice::from_ref(&job.nzb_path), dirs);
        self.save_queue();
    }

    /// Borra los NZB y las carpetas temporales de descargas que ya no están ni en la cola ni en el
    /// historial. Si otra usa la misma carpeta (pasaba con el mismo nombre hasta la 1.13.2), se queda.
    pub(super) fn forget_files(&self, nzbs: &[PathBuf], mut dirs: Vec<PathBuf>) {
        for n in nzbs {
            let _ = std::fs::remove_file(n);
            let _ = std::fs::remove_file(parts_file(n));
        }
        {
            let st = self.st.lock();
            let jobs = st.jobs.iter().map(|j| (j.work_dir.as_path(), j.dest_dir.as_path()));
            let used: Vec<(&Path, &Path)> = jobs.chain(st.history.iter().map(|h| (Path::new(&h.work_dir), Path::new(&h.dest_dir)))).collect();
            dirs.retain(|d| d.parent().is_some() && !used.iter().any(|(work, dest)| *work == d || dest.starts_with(d)));
        }
        if dirs.is_empty() {
            return;
        }
        std::thread::spawn(move || {
            // Que dé tiempo a que se cierren los archivos y acaben par2 y 7-Zip.
            std::thread::sleep(Duration::from_millis(500));
            for d in dirs {
                util::remove_dir_retry(&d);
                crate::postproc::drop_incomplete(&d);
            }
        });
    }

    pub fn move_job(&self, id: &str, to: usize) {
        let mut st = self.st.lock();
        let Some(pos) = st.jobs.iter().position(|j| j.id == id) else { return };
        let job = st.jobs.remove(pos);
        let to = to.min(st.jobs.len());
        st.jobs.insert(to, job);
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// Cambia la prioridad de un trabajo y lo recoloca en la cola según ella.
    pub fn set_job_priority(&self, id: &str, priority: i32) -> bool {
        let priority = crate::categories::clamp_priority(priority);
        {
            let mut st = self.st.lock();
            let Some(pos) = st.jobs.iter().position(|j| j.id == id) else { return false };
            let mut job = st.jobs.remove(pos);
            let changed = job.priority != priority;
            job.priority = priority;
            let to = if changed { queue_position(&st.jobs, priority, false) } else { pos.min(st.jobs.len()) };
            st.jobs.insert(to, job);
        }
        self.dirty.store(true, Ordering::Relaxed);
        self.work.notify_waiters();
        true
    }

    /// Cambia la categoría de un trabajo de la cola (no mueve lo ya descargado).
    pub fn set_job_category(&self, id: &str, category: &str) -> bool {
        let name = crate::categories::canonical(&self.settings.read(), Some(category));
        let mut st = self.st.lock();
        let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) else { return false };
        j.category = name;
        self.dirty.store(true, Ordering::Relaxed);
        true
    }

    pub fn job_files(&self, id: &str) -> Vec<FileView> {
        let st = self.st.lock();
        st.jobs
            .iter()
            .find(|j| j.id == id)
            .map(|j| {
                j.files
                    .iter()
                    .map(|f| FileView {
                        name: f.name.clone(),
                        bytes: f.bytes,
                        done: f.done_bytes,
                        failed: f.failed_bytes,
                        segments: f.segments.len(),
                        failed_segs: f.failed_segs,
                        held: f.held,
                        par2: f.is_par2,
                        complete: f.complete,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Libera volúmenes PAR2 retenidos para cubrir los `needed` bloques que le faltan al juego `set`, que en
    /// disco tiene los archivos `names`. Devuelve false si no hay suficientes. `block_size` (el que informa
    /// par2) sirve para estimar los bloques de los volúmenes ofuscados, cuyo nombre no dice cuántos traen;
    /// sin él se liberan todos los retenidos. No los empieza a bajar: eso es `back_to_download`.
    pub fn unhold_vols(&self, id: &str, set: SetId, names: &[String], needed: u32, block_size: Option<u64>) -> bool {
        let mut st = self.st.lock();
        let Some(job) = st.jobs.iter_mut().find(|j| j.id == id) else { return false };
        // Los de este juego se reconocen por el nombre. Con nombres aleatorios no se sabe de cuál son:
        // valen todos los que no sean, por su nombre, de otro.
        let base = |f: &JobFile| nzb::par2_base(&f.subject);
        let (own, others): (Vec<&JobFile>, Vec<&JobFile>) = job.files.iter().filter(|f| f.is_par2 && !f.held).partition(|f| names.contains(&f.name));
        let own: HashSet<String> = own.into_iter().map(base).collect();
        let others: HashSet<String> = others.into_iter().map(base).collect();
        let reserve: Vec<usize> = (0..job.files.len()).filter(|&i| job.files[i].held && job.files[i].is_vol).collect();
        let mut held: Vec<usize> = reserve.iter().copied().filter(|&i| own.contains(&base(&job.files[i]))).collect();
        if held.is_empty() {
            held = reserve.into_iter().filter(|&i| !others.contains(&base(&job.files[i]))).collect();
        }
        let blocks_of = |f: &JobFile| -> Option<u32> {
            if f.vol_blocks > 0 {
                return Some(f.vol_blocks);
            }
            // Estimación a la baja: cada bloque va en un paquete con 68 bytes de cabecera, y el
            // tamaño del NZB incluye la sobrecarga de yEnc. Si se queda corta, par2 pedirá más.
            let bs = block_size.filter(|&b| b > 0)?;
            Some(((f.bytes * 97 / 100) / (bs + 68)).max(1).min(u32::MAX as u64) as u32)
        };
        let estimates: Vec<Option<u32>> = held.iter().map(|&i| blocks_of(&job.files[i])).collect();
        let exact = held.iter().all(|&i| job.files[i].vol_blocks > 0);
        let available: u32 = estimates.iter().map(|b| b.unwrap_or(0)).fold(0u32, |a, b| a.saturating_add(b));
        if held.is_empty() || (exact && available < needed) {
            return false;
        }
        let target = (needed.saturating_add(needed / 20 + 1)).min(available);
        let chosen: Vec<usize> = if estimates.iter().any(|b| b.is_none()) || available < needed {
            // Sin forma de saber cuántos bloques traen: se bajan todos.
            held.clone()
        } else {
            let est = |i: usize| blocks_of(&job.files[i]).unwrap_or(0);
            held.sort_by_key(|&i| est(i));
            // Primero el volumen más pequeño que cubra todo; si no existe, se acumulan.
            if let Some(&one) = held.iter().find(|&&i| est(i) >= target) {
                vec![one]
            } else {
                let mut acc = 0u32;
                let mut v = Vec::new();
                for &i in held.iter().rev() {
                    if acc >= target {
                        break;
                    }
                    acc = acc.saturating_add(est(i));
                    v.push(i);
                }
                v
            }
        };
        let blocks = chosen.iter().map(|&i| blocks_of(&job.files[i]).unwrap_or(0)).fold(0u32, |a, b| a.saturating_add(b));
        if !job.x.repair_next.contains(&set) {
            job.x.repair_next.push(set);
        }
        for i in chosen {
            job.release(i);
        }
        linfo!("{}", t!("log.par2Extra", name = job.name, n = blocks));
        true
    }

    /// De los juegos PAR2 de los que no ha llegado nada que sirva para verificar, libera el volumen más
    /// pequeño, que también trae el índice. `known`: archivos en disco de los juegos que ya se pueden usar.
    /// Devuelve si ha liberado alguno.
    pub fn release_index(&self, id: &str, known: &[String]) -> bool {
        let mut st = self.st.lock();
        let Some(job) = st.jobs.iter_mut().find(|j| j.id == id) else { return false };
        let bases: HashSet<String> =
            job.files.iter().filter(|f| known.contains(&f.name)).flat_map(|f| [nzb::par2_base(&f.subject), nzb::par2_base(&f.name)]).collect();
        let chosen = smallest_vols(&job.files, |f| !bases.contains(&nzb::par2_base(&f.subject)), known.is_empty());
        for &i in &chosen {
            linfo!("{}", t!("log.par2Index", name = job.name, file = job.files[i].name));
            job.release(i);
        }
        !chosen.is_empty()
    }

    /// Sale del post-procesado porque hay que bajar algo más. Al acabar vuelve a entrar.
    pub fn back_to_download(self: &Arc<Self>, id: &str) {
        let done = {
            let mut st = self.st.lock();
            let Some(job) = st.jobs.iter_mut().find(|j| j.id == id) else { return };
            job.status = JobStatus::Queued;
            job.post = None;
            job.x.in_pp = false;
            // No debería pasar, pero un trabajo en la cola sin nada que bajar se quedaría ahí para siempre.
            job.download_done()
        };
        self.save_queue();
        self.work.notify_waiters();
        self.debrid_schedule();
        if done {
            self.start_pp(id.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(id: &str, priority: i32, status: JobStatus) -> Job {
        let xml = r#"<nzb><file subject="&quot;a.rar&quot; yEnc (1/1)"><groups><group>a.b</group></groups>
            <segments><segment bytes="10" number="1">a@x</segment></segments></file></nzb>"#;
        let nzb = nzb::parse(xml.as_bytes()).unwrap();
        let mut j = Job::build(id.into(), id.into(), "x.nzb".into(), "d".into(), "w".into(), None, JobOptions::default(), &nzb);
        j.priority = priority;
        j.status = status;
        j
    }

    fn order(jobs: &[Job]) -> Vec<&str> {
        jobs.iter().map(|j| j.id.as_str()).collect()
    }

    #[test]
    fn priority_orders_the_queue() {
        let mut jobs = vec![job("pp", 0, JobStatus::Extracting), job("n1", 0, JobStatus::Queued), job("low", -1, JobStatus::Queued)];
        let ins = |jobs: &mut Vec<Job>, j: Job, top: bool| {
            let pos = queue_position(jobs, j.priority, top);
            jobs.insert(pos, j);
        };
        ins(&mut jobs, job("n2", 0, JobStatus::Queued), false);
        assert_eq!(order(&jobs), ["pp", "n1", "n2", "low"]);
        ins(&mut jobs, job("high", 1, JobStatus::Queued), false);
        assert_eq!(order(&jobs), ["pp", "high", "n1", "n2", "low"]);
        // "Arriba del todo" no adelanta a los de más prioridad.
        ins(&mut jobs, job("top", 0, JobStatus::Queued), true);
        assert_eq!(order(&jobs), ["pp", "high", "top", "n1", "n2", "low"]);
        ins(&mut jobs, job("force", 2, JobStatus::Queued), false);
        assert_eq!(order(&jobs), ["pp", "force", "high", "top", "n1", "n2", "low"]);
        ins(&mut jobs, job("low2", -1, JobStatus::Queued), false);
        assert_eq!(order(&jobs).last(), Some(&"low2"));
    }

    #[test]
    fn add_request_without_options_or_category() {
        let r: AddRequest = serde_json::from_str(r#"{"token":"t","name":"","destDir":"","password":null,"paused":false,"top":false}"#).unwrap();
        assert!(r.options.is_none() && r.category.is_none() && r.priority.is_none() && r.newznab.is_empty());
        let r: AddRequest = serde_json::from_str(
            r#"{"token":"t","name":"","destDir":"","password":null,"paused":false,"top":false,"options":{"par2":false},"category":"tv","priority":1}"#,
        )
        .unwrap();
        assert!(!r.options.unwrap().par2);
        assert_eq!((r.category.as_deref(), r.priority), (Some("tv"), Some(1)));
    }
}
