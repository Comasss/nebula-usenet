// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Fachada del motor: lo que piden las interfaces (la app Tauri, el servidor web, la CLI) y no
//! es una llamada directa a la cola. Así la lógica vive en un solo sitio y los comandos de cada
//! interfaz se quedan en envoltorios de una línea.
use crate::config::{DebridConfig, FinishAction, Settings};
use crate::engine::{Engine, NzbPreview};
use crate::stats::IndexerEvent;
use crate::{debrid, fetch, indexer, nzb};
use serde::Serialize;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub version: String,
    pub data_dir: String,
    pub tools_dir: String,
    pub log_dir: String,
    /// "windows", "android", "linux"…
    pub platform: String,
    /// En un contenedor con su propia red: el móvil no llega a los puertos que se abran sobre la marcha.
    pub private_network: bool,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct DirList {
    pub path: String,
    pub parent: Option<String>,
    pub dirs: Vec<String>,
}

/// Subcarpetas de una carpeta (sin las ocultas), para el selector de carpetas propio.
pub fn list_dirs(path: &str) -> Result<DirList, String> {
    let p = std::path::PathBuf::from(path);
    let rd = std::fs::read_dir(&p).map_err(|err| err.to_string())?;
    let mut dirs: Vec<String> = rd
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| !n.starts_with('.'))
        .collect();
    dirs.sort_by_key(|n| n.to_lowercase());
    Ok(DirList {
        path: p.to_string_lossy().to_string(),
        parent: p.parent().map(|x| x.to_string_lossy().to_string()),
        dirs,
    })
}

/// Crea una carpeta (botón "Nueva carpeta" del selector de carpetas).
pub fn make_dir(path: &str) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|err| err.to_string())
}

/// Docker o Podman sin la red del equipo: ninguna de las que ve es de una tarjeta de verdad.
fn private_network() -> bool {
    let container = ["/.dockerenv", "/run/.containerenv"].iter().any(|p| Path::new(p).exists());
    container && !std::fs::read_dir("/sys/class/net").is_ok_and(|d| d.flatten().any(|i| i.path().join("device").exists()))
}

impl Engine {
    pub fn app_info(&self) -> AppInfo {
        AppInfo {
            version: crate::VERSION.into(),
            data_dir: self.paths.data.to_string_lossy().to_string(),
            tools_dir: self.paths.tools.to_string_lossy().to_string(),
            log_dir: self.paths.logs.to_string_lossy().to_string(),
            platform: std::env::consts::OS.into(),
            private_network: private_network(),
        }
    }

    /// La interfaz está lista: devuelve si es la primera vez y entrega (por el bus) los .nzb y
    /// enlaces que llegaron antes.
    pub fn ui_ready(&self) -> bool {
        let first = !self.ui_ready.swap(true, Ordering::SeqCst);
        let pending: Vec<_> = self.pending_open.lock().drain(..).collect();
        if !pending.is_empty() {
            crate::bus::emit(crate::bus::Event::OpenItems(pending));
        }
        for msg in crate::store::take_notices() {
            self.toast("error", msg);
        }
        first
    }

    /// Enlaces a NZB en un texto, con los patrones del portapapeles.
    pub fn detect_nzb_urls(&self, text: &str) -> Vec<String> {
        let patterns = self.settings.read().clipboard_patterns.clone();
        crate::util::detect_nzb_urls(text, &patterns)
    }

    /// Analiza un .nzb del disco y lo deja pendiente para añadirlo (vista previa).
    pub async fn inspect_nzb_file(self: &Arc<Self>, path: String) -> Result<NzbPreview, String> {
        let data = tokio::fs::read(&path).await.map_err(|err| t!("err.readFile", error = err))?;
        let file = PathBuf::from(&path);
        let name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let found = self.inspect_nzb_bytes(data, name, true, path).await;
        if found.is_ok() {
            self.forget_received(&file);
        }
        found
    }

    /// Dónde quedan los .nzb que llegan como datos: los de `import_nzb` y, en Android, los de Inbox.kt.
    fn inboxes(&self) -> [PathBuf; 2] {
        [self.paths.data.join("incoming"), self.paths.data.join("files").join("incoming")]
    }

    /// Borra uno de esos .nzb: ya se ha leído (o mandado a otro equipo) y no hace falta. Los demás archivos no
    /// se tocan.
    pub fn forget_received(&self, file: &Path) {
        for dir in self.inboxes() {
            let Ok(inside) = file.strip_prefix(&dir) else { continue };
            if inside.components().all(|c| matches!(c, Component::Normal(_))) && std::fs::remove_file(file).is_ok() {
                if let Some(own) = file.parent().filter(|p| *p != dir) {
                    let _ = std::fs::remove_dir(own);
                }
            }
        }
    }

    /// Los que se quedaron sin añadir otras veces.
    pub(crate) fn sweep_received(&self) {
        let old = |p: &Path| p.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e.as_secs() > 86_400));
        for dir in self.inboxes() {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if old(&path) {
                    let _ = if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
                }
            }
        }
    }

    /// Analiza un NZB ya leído (subido desde el navegador, recibido por la API…).
    pub async fn inspect_nzb_bytes(self: &Arc<Self>, data: Vec<u8>, name: String, strong: bool, source: String) -> Result<NzbPreview, String> {
        let engine = self.clone();
        tokio::task::spawn_blocking(move || engine.register_pending(data, &name, strong, source))
            .await
            .map_err(|_| t!("err.internal"))?
    }

    /// Descarga un NZB de un enlace y devuelve sus datos y nombre. Si viene de un indexador,
    /// anota en las estadísticas si se pudo obtener y cuánto tardó.
    pub async fn grab_nzb(&self, url: &str, indexer_id: Option<&str>) -> Result<(Vec<u8>, fetch::Fetched), String> {
        let start = std::time::Instant::now();
        let res = async {
            let f = fetch::fetch(url).await?;
            let data = nzb::maybe_gunzip(&f.data)?;
            if !nzb::looks_like_nzb(&data) {
                return Err(fetch::explain_not_nzb(&data));
            }
            Ok((data, f))
        }
        .await;
        if let Some(id) = indexer_id {
            self.record_indexer(IndexerEvent {
                at: crate::util::now_secs(),
                id: id.to_string(),
                name: self.indexer_label(id),
                kind: "grab".into(),
                ms: start.elapsed().as_millis() as u64,
                ok: res.is_ok(),
                ..Default::default()
            });
        }
        res
    }

    fn indexer_label(&self, id: &str) -> String {
        self.settings.read().indexers.iter().find(|i| i.id == id).map(|i| i.label()).unwrap_or_default()
    }

    /// Descarga el NZB de un enlace y lo deja pendiente para añadirlo (vista previa).
    pub async fn inspect_nzb_url(self: &Arc<Self>, url: String, indexer_id: Option<String>) -> Result<NzbPreview, String> {
        let (data, f) = self.grab_nzb(&url, indexer_id.as_deref()).await?;
        let preview = self.inspect_nzb_bytes(data, f.filename.unwrap_or_default(), f.strong, url).await?;
        if let Some(id) = indexer_id {
            self.set_pending_indexer(&preview.token, id);
        }
        Ok(preview)
    }

    /// Busca en un indexador y lo anota en sus estadísticas.
    pub async fn search_indexer(
        &self,
        id: &str,
        query: &str,
        category: Option<&str>,
        offset: u32,
        search_id: Option<String>,
    ) -> Result<indexer::SearchResult, String> {
        let (ix, limit) = {
            let s = self.settings.read();
            let ix = s.indexers.iter().find(|i| i.id == id).cloned().ok_or_else(|| t!("err.indexerNotFound"))?;
            (ix, s.search_limit)
        };
        let start = std::time::Instant::now();
        let res = indexer::search(&ix, query, category, offset, limit).await;
        self.record_indexer(IndexerEvent {
            at: crate::util::now_secs(),
            id: ix.id.clone(),
            name: ix.label(),
            kind: "search".into(),
            ms: res.as_ref().map(|r| r.ms).unwrap_or_else(|_| start.elapsed().as_millis() as u64),
            ok: res.is_ok(),
            results: res.as_ref().map(|r| r.items.len() as u64).unwrap_or(0),
            offset,
            search: search_id,
        });
        res.map_err(|err| {
            crate::lwarn!("{}: {}", ix.label(), err);
            err
        })
    }

    /// Descarga un NZB desde un enlace y lo guarda en una carpeta.
    pub async fn save_nzb_url(&self, url: &str, dir: &str, name: &str, indexer_id: Option<&str>) -> Result<String, String> {
        let (data, f) = self.grab_nzb(url, indexer_id).await?;
        let name = if name.trim().is_empty() { f.filename.unwrap_or_default() } else { name.to_string() };
        fetch::save_nzb_file(&data, dir, &name)
    }

    /// Guarda el NZB de una vista previa ya analizada (sin volver a pedirlo al indexador).
    pub fn save_pending_nzb(&self, token: &str, dir: &str, name: &str) -> Result<String, String> {
        let (raw, pending_name) = self.pending_nzb(token).ok_or_else(|| t!("err.previewExpiredRetry"))?;
        let data = nzb::maybe_gunzip(&raw)?;
        let path = fetch::save_nzb_file(&data, dir, if name.trim().is_empty() { &pending_name } else { name })?;
        self.discard_pending(token);
        Ok(path)
    }

    /// Guarda un .nzb recibido como datos (selector de archivos del móvil, subida desde el
    /// navegador) en `incoming` y devuelve su ruta.
    pub fn import_nzb(&self, name: &str, data: &[u8]) -> Result<String, String> {
        let name = crate::util::sanitize_filename(name);
        let name = if name.trim().is_empty() { "nebula.nzb".to_string() } else { name };
        // Cada uno en su carpeta: puede haber dos con el mismo nombre.
        let dir = self.paths.data.join("incoming").join(crate::util::new_id());
        std::fs::create_dir_all(&dir).map_err(|err| t!("err.writeFile", path = dir.display(), error = err))?;
        let path = dir.join(&name);
        std::fs::write(&path, data).map_err(|err| t!("err.writeFile", path = path.display(), error = err))?;
        Ok(path.to_string_lossy().to_string())
    }

    /// Servicios debrid que ya tienen en caché el NZB de una vista previa (descarga instantánea).
    pub async fn debrid_cached(&self, token: &str) -> Result<Vec<String>, String> {
        let providers: Vec<DebridConfig> = self.settings.read().debrid.iter().filter(|d| d.usable()).cloned().collect();
        if !providers.iter().any(|p| p.kind == "torbox") {
            return Ok(Vec::new());
        }
        let (raw, _) = self.pending_nzb(token).ok_or_else(|| t!("err.previewExpired"))?;
        let hash = debrid::nzb_hash(&nzb::maybe_gunzip(&raw)?);
        let mut out = Vec::new();
        for p in providers {
            if let Ok(true) = debrid::cached(&p, &hash).await {
                out.push(p.id);
            }
        }
        Ok(out)
    }

    /// Importa un código de ajustes de otro dispositivo y devuelve los ajustes resultantes.
    pub fn transfer_import(self: &Arc<Self>, code: &str) -> Result<Settings, String> {
        let next = self.update_settings(|s| {
            *s = crate::transfer::merge(s, code)?;
            Ok(())
        })?;
        crate::linfo!("{}", t!("log.transferImported"));
        Ok(next)
    }

    /// Botón "Probar" de una acción al terminar: la ejecuta con una descarga de ejemplo. La de
    /// energía solo hace una cuenta atrás corta, sin apagar nada.
    pub async fn finish_test(&self, action: FinishAction) -> Result<(), String> {
        if action.kind == "power" {
            if !self.platform.supports_power() {
                return Err(t!("finish.windowsOnly"));
            }
            crate::finish::start_power(self, &action.power, true, None);
            return Ok(());
        }
        let res = crate::finish::run(&action, &crate::finish::sample_event()).await;
        match &res {
            Ok(()) => crate::linfo!("{}", t!("finish.testOk", action = crate::finish::label(&action))),
            Err(err) => crate::lerror!("{}", t!("finish.error", action = crate::finish::label(&action), error = err)),
        }
        res
    }

    /// Apagado rápido: `mode` = "shutdown" / "sleep" / "hibernate", o nada para desactivarlo.
    pub fn power_quick(&self, mode: Option<&str>) -> Settings {
        crate::finish::quick_power(self, mode);
        self.settings.read().clone()
    }

    pub fn power_cancel(&self) -> bool {
        crate::finish::cancel_power(self)
    }

    /// Cambia todos los ajustes. La interfaz usa `patch_settings`, que no pisa lo que no toca.
    pub fn save_settings(self: &Arc<Self>, settings: Settings) -> Result<(), String> {
        self.apply_settings(settings)
    }

    /// Cambia solo los ajustes de `patch` (sus nombres en el JSON) y devuelve cómo quedan todos.
    pub fn patch_settings(self: &Arc<Self>, patch: serde_json::Map<String, serde_json::Value>) -> Result<Settings, String> {
        self.update_settings(|s| s.patch(patch))
    }

    /// Lee un `sabnzbd.ini` o `nzbget.conf` sin cambiar nada. `kind`: "sabnzbd", "nzbget" o vacío.
    pub fn import_preview(&self, kind: &str, text: &str) -> Result<crate::import::Imported, String> {
        Ok(crate::import::review(&self.settings.read(), crate::import::parse(kind, text)?))
    }

    /// Añade a los ajustes lo elegido de una importación y los guarda.
    pub fn import_apply(self: &Arc<Self>, imported: &crate::import::Imported, choice: &crate::import::Choice) -> Result<crate::import::Applied, String> {
        let mut done = None;
        self.update_settings(|s| {
            let (settings, applied) = crate::import::apply(s, imported, choice)?;
            *s = settings;
            done = Some(applied);
            Ok(())
        })?;
        let done = done.ok_or_else(|| t!("err.internal"))?;
        crate::linfo!("{}", t!("imp.applied", servers = done.servers, categories = done.categories, settings = done.settings, schedule = done.schedule));
        Ok(done)
    }

    /// par2 y 7-Zip que se usarán y si existen.
    pub fn tools_status(&self) -> Vec<crate::tools::ToolStatus> {
        crate::tools::status(&self.settings.read(), &self.paths.tools)
    }

    /// Cambia el idioma del motor. Devuelve si se cambió.
    pub fn set_language(&self, lang: &str) -> bool {
        crate::i18n::set(lang)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppPaths;

    #[tokio::test]
    async fn received_files_do_not_pile_up() {
        let dir = std::env::temp_dir().join(format!("nebula-inbox-{}", crate::util::new_id()));
        let e = Engine::new(Arc::new(crate::Headless), AppPaths::with(dir.clone(), dir.join("tools")), Settings::default());
        const NZB: &str = r#"<?xml version="1.0"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><file poster="a" date="1" subject="&quot;a.bin&quot; yEnc (1/1)"><groups><group>a.b.c</group></groups><segments><segment bytes="10" number="1">x@y</segment></segments></file></nzb>"#;
        // Dos con el mismo nombre: cada uno, en su sitio.
        let (a, b) = (e.import_nzb("Serie.nzb", NZB.as_bytes()).unwrap(), e.import_nzb("Serie.nzb", b"no es un NZB").unwrap());
        assert_ne!(a, b);
        // Leído, sobra; si no vale, se queda para poder volver a intentarlo.
        e.inspect_nzb_file(a.clone()).await.unwrap();
        assert!(!Path::new(&a).exists() && !Path::new(&a).parent().unwrap().exists());
        assert!(e.inspect_nzb_file(b.clone()).await.is_err());
        assert!(Path::new(&b).exists());
        // Los archivos del usuario no se tocan, aunque la ruta dé un rodeo por ahí.
        let mine = dir.join("mio.nzb");
        std::fs::write(&mine, NZB).unwrap();
        for p in [mine.clone(), dir.join("incoming").join("..").join("mio.nzb")] {
            e.inspect_nzb_file(p.to_string_lossy().to_string()).await.unwrap();
        }
        assert!(mine.exists());
        // Al arrancar se quitan los viejos, no los de ahora.
        e.sweep_received();
        assert!(Path::new(&b).exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
