// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Lo que el post-procesado (`crate::postproc`) consulta y apunta en un trabajo.
use super::Engine;
use super::job::{Job, JobStatus, PostInfo};
use crate::par2::SetId;
use crate::postproc::{Damage, Moving};
use crate::util;
use std::sync::Arc;
use std::sync::atomic::Ordering;

impl Engine {
    pub fn start_pp(self: &Arc<Self>, id: String) {
        {
            let mut st = self.st.lock();
            let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) else { return };
            // Lo que se mira cada poco puede haberlo empezado un momento antes que quien lo ha puesto en la cola.
            if std::mem::replace(&mut j.x.in_pp, true) {
                return;
            }
            if !j.status.is_pp() {
                j.status = JobStatus::Verifying;
            }
            if j.post.is_none() {
                j.post = Some(PostInfo { stage: "waiting".into(), ..Default::default() });
            }
        }
        let e = self.clone();
        crate::rt::spawn(async move { crate::postproc::run(e, id).await });
    }

    pub fn pp_context(&self, id: &str) -> Option<crate::postproc::PpCtx> {
        let (par2, sevenzip, deobfuscate, extra_passwords, unwanted, unwanted_action) = {
            let s = self.settings.read();
            (
                crate::tools::resolve(&s, &self.paths.tools, crate::tools::Tool::Par2),
                crate::tools::resolve(&s, &self.paths.tools, crate::tools::Tool::SevenZip),
                s.deobfuscate,
                s.extra_passwords.clone(),
                s.unwanted_extensions.clone(),
                s.unwanted_action.clone(),
            )
        };
        let st = self.st.lock();
        let j = st.jobs.iter().find(|j| j.id == id)?;
        Some(crate::postproc::PpCtx {
            id: j.id.clone(),
            name: j.name.clone(),
            work_dir: j.work_dir.clone(),
            staging: crate::postproc::staging_dir(&j.dest_dir, &j.work_dir),
            dest_dir: j.dest_dir.clone(),
            password: j.password.clone(),
            options: j.options.clone(),
            pp_only: j.pp_only,
            salvage: j.x.salvage,
            damaged: j.damaged(),
            expected: if j.x.touched { Vec::new() } else { j.files.iter().filter(|f| !f.held && f.done_bytes > 0).map(|f| f.name.clone()).collect() },
            total: j.total_bytes,
            verified: j.x.verified.clone(),
            repair_next: j.x.repair_next.clone(),
            moving: j.x.moving.clone(),
            cancel: j.cancel.clone(),
            par2,
            sevenzip,
            deobfuscate,
            extra_passwords,
            unwanted,
            unwanted_action,
        })
    }

    fn with_job<R>(&self, id: &str, f: impl FnOnce(&mut Job) -> R) -> Option<R> {
        self.st.lock().jobs.iter_mut().find(|j| j.id == id).map(f)
    }

    /// Los juegos PAR2 que ya están comprobados: si hay que volver, no se miran otra vez.
    pub fn set_verified(&self, id: &str, sets: Vec<SetId>) {
        self.with_job(id, |j| {
            j.x.repair_next.retain(|s| !sets.contains(s));
            j.x.verified = sets;
        });
    }

    /// par2 va a reparar: puede cambiar nombres en la carpeta temporal.
    pub fn mark_touched(&self, id: &str) {
        if self.with_job(id, |j| !std::mem::replace(&mut j.x.touched, true)) == Some(true) {
            self.save_queue();
        }
    }

    /// Archivos de la carpeta temporal que han cambiado de nombre (de, a).
    pub fn renamed(&self, id: &str, names: Vec<(String, String)>) {
        if names.is_empty() {
            return;
        }
        self.with_job(id, |j| {
            for f in &mut j.files {
                if let Some((_, to)) = names.iter().find(|(from, _)| *from == f.name) {
                    f.name = to.clone();
                }
            }
        });
        // Ya, y no dentro de unos segundos: con los nombres de antes se darían por desaparecidos.
        self.save_queue();
    }

    /// Archivos descargados que ya no están en la carpeta temporal: se vuelven a pedir. La segunda vez que
    /// pasa se dan por perdidos y los devuelve.
    pub fn redo_files(&self, id: &str, names: &[String]) -> Option<Vec<Damage>> {
        self.with_job(id, |j| {
            let gone: Vec<usize> = (0..j.files.len()).filter(|&i| names.contains(&j.files[i].name)).collect();
            if std::mem::replace(&mut j.x.redone, true) {
                return Some(gone.iter().map(|&i| &j.files[i]).map(|f| Damage { name: f.name.clone(), bytes: f.bytes, articles: f.segments.len() as u32 }).collect());
            }
            for i in gone {
                j.redo_file(i);
            }
            j.recount();
            None
        })
        .unwrap_or_else(|| Some(Vec::new()))
    }

    /// Empieza la entrega al destino. Se guarda antes de mover nada.
    pub fn set_moving(&self, id: &str, m: Moving) {
        self.with_job(id, |j| j.x.moving = Some(m));
        self.save_queue();
    }

    pub fn is_moving(&self, id: &str) -> bool {
        self.with_job(id, |j| j.x.moving.is_some()).unwrap_or(false)
    }

    /// Siguiente archivo comprimido listo para extraer durante la descarga. Si no hay ninguno,
    /// la extracción directa de este trabajo termina.
    pub fn next_unpack(&self, id: &str) -> Option<(crate::postproc::ArchiveSet, crate::postproc::PpCtx)> {
        let set = {
            let mut st = self.st.lock();
            let job = st.jobs.iter_mut().find(|j| j.id == id)?;
            let set = if job.status.is_download() && !job.cancel.is() && job.options.extract { job.ready_archive() } else { None };
            match &set {
                Some(s) => job.x.unpack_tried.push(util::file_name(&s.first)),
                None => job.x.unpacking = false,
            }
            set
        }?;
        match self.pp_context(id) {
            Some(ctx) => Some((set, ctx)),
            None => {
                self.unpack_stop(id);
                None
            }
        }
    }

    fn unpack_stop(&self, id: &str) {
        if let Some(job) = self.st.lock().jobs.iter_mut().find(|j| j.id == id) {
            job.x.unpacking = false;
        }
    }

    pub fn unpack_done(&self, id: &str, first: String) {
        self.with_job(id, |j| j.x.unpacked.push(first));
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn is_unpacking(&self, id: &str) -> bool {
        self.st.lock().jobs.iter().any(|j| j.id == id && j.x.unpacking)
    }

    /// Lo extraído durante la descarga: el primer volumen de cada comprimido.
    pub fn unpacked(&self, id: &str) -> Vec<String> {
        self.with_job(id, |j| j.x.unpacked.clone()).unwrap_or_default()
    }

    pub fn set_stage(&self, id: &str, status: JobStatus, stage: &str, percent: f64, speed: u64, detail: &str) {
        let mut st = self.st.lock();
        if let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) {
            j.status = status;
            j.post = Some(PostInfo {
                stage: stage.to_string(),
                percent: percent.clamp(0.0, 100.0),
                speed,
                detail: detail.to_string(),
            });
        }
    }
}
