// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! `nebula get`: descarga un NZB sin servidor. Arranca el motor dentro del programa con una carpeta de datos
//! propia, lo descarga (con reparación y extracción) y sale con un código que dice cómo fue.
//!
//! Esa carpeta está junto a la descarga (`.nebula-get-<huella del NZB>`) y se borra al terminar bien. Si se
//! corta o falla se queda, y la misma orden sigue desde ahí en vez de empezar otra vez.
use crate::{Fail, Res, EXIT_DOWNLOAD, EXIT_ERROR, EXIT_EXTRACT, EXIT_INTERRUPTED, EXIT_REPAIR};
use indicatif::{ProgressBar, ProgressStyle};
use nebula_core::config::{AppPaths, ServerConfig, Settings};
use nebula_core::engine::{AddRequest, Engine, HistoryEntry, JobOptions, JobStatus};
use nebula_core::{logger, Headless};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Las opciones de `nebula get`.
pub struct Get {
    pub nzb: PathBuf,
    pub output: PathBuf,
    pub servers: Vec<String>,
    pub password: Option<String>,
    pub no_pp: bool,
    /// Empezar de cero aunque haya una descarga a medias.
    pub fresh: bool,
    /// Segundos sin recibir nada antes de rendirse (0 = nunca).
    pub timeout: u64,
    pub verbose: bool,
    pub json: bool,
}

/// `nntps://usuario:contraseña@host:563?conns=20&pipeline=4&verify=0` → servidor. `nntp://` sin cifrar.
pub fn parse_server(s: &str, priority: u32) -> Result<ServerConfig, String> {
    let bad = || t!("cli.badServer", value = s);
    let s = if s.contains("://") { s.to_string() } else { format!("nntps://{}", s) };
    let u = reqwest::Url::parse(&s).map_err(|_| bad())?;
    let ssl = match u.scheme() {
        "nntps" | "snews" | "ssl" => true,
        "nntp" | "news" => false,
        _ => return Err(bad()),
    };
    let host = u.host_str().filter(|h| !h.is_empty()).ok_or_else(bad)?.to_string();
    let mut srv = ServerConfig {
        name: host.clone(),
        host,
        port: u.port().unwrap_or(if ssl { 563 } else { 119 }),
        ssl,
        username: nebula_core::util::percent_decode(u.username()),
        password: nebula_core::util::percent_decode(u.password().unwrap_or("")),
        priority,
        enabled: true,
        ..Default::default()
    };
    for (k, v) in u.query_pairs() {
        match k.as_ref() {
            "conns" | "connections" => srv.connections = v.parse().map_err(|_| bad())?,
            "pipeline" => srv.pipelining = v.parse().map_err(|_| bad())?,
            "verify" => srv.verify_cert = !matches!(v.as_ref(), "0" | "false" | "no"),
            "name" => srv.name = v.to_string(),
            _ => {}
        }
    }
    Ok(srv)
}

/// Carpetas de datos de Nebula en esta máquina (la variable, la app de escritorio y el servidor).
fn local_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(d) = std::env::var_os("NEBULA_DATA_DIR") {
        v.push(PathBuf::from(d));
    }
    if let Some(c) = dirs::config_dir() {
        v.push(c.join("Nebula"));
        v.push(c.join(if cfg!(windows) { "Nebula Server" } else { "nebula" }));
    }
    v.push(PathBuf::from("/config"));
    v
}

/// par2 y 7-Zip que dejó la app de escritorio, si existen (en Windows van con la app).
fn desktop_tool(names: &[&str]) -> Option<String> {
    let dir = dirs::data_local_dir()?.join("Nebula").join("tools").join(env!("CARGO_PKG_VERSION"));
    names.iter().map(|n| dir.join(n)).find(|p| p.is_file()).map(|p| p.to_string_lossy().to_string())
}

/// La carpeta de datos de esta descarga. La huella es del contenido: da igual cómo se llame el archivo.
fn state_dir(output: &Path, nzb: &[u8]) -> PathBuf {
    let hash: String = Sha256::digest(nzb).iter().take(6).map(|b| format!("{b:02x}")).collect();
    output.join(format!(".nebula-get-{hash}"))
}

/// Pide las contraseñas que falten: en la orden quedarían a la vista en la lista de procesos.
fn ask_passwords(servers: &mut [ServerConfig]) -> Res {
    for s in servers.iter_mut().filter(|s| !s.username.is_empty() && s.password.is_empty()) {
        if let Ok(p) = std::env::var("NEBULA_SERVER_PASSWORD") {
            s.password = p;
        } else if std::io::stdin().is_terminal() {
            eprint!("{} ", t!("cli.get.askPassword", user = s.username, host = s.host));
            let _ = std::io::stderr().flush();
            s.password = rpassword::read_password().map_err(|e| Fail::new(e.to_string()))?;
        } else {
            return Err(Fail::code(2, t!("cli.get.noPassword", user = s.username, host = s.host)));
        }
    }
    Ok(())
}

/// Los servidores del Nebula de esta máquina.
fn local_servers(local: Option<&Settings>) -> Res<Vec<ServerConfig>> {
    let list: Vec<ServerConfig> = local.map(|s| s.servers.iter().filter(|s| s.enabled).cloned().collect()).unwrap_or_default();
    // Cifradas con una clave que no se ha podido leer (el llavero del sistema): sin ellas, el servidor diría que la
    // contraseña está mal.
    if list.iter().any(|s| s.password.is_empty() && !s.password_enc.is_empty()) {
        return Err(Fail::new(t!("cli.get.lockedPasswords")));
    }
    if list.is_empty() {
        return Err(Fail::new(t!("cli.get.noServers")));
    }
    Ok(list)
}

fn exit_for(h: &HistoryEntry) -> i32 {
    match h.failed_stage.as_deref() {
        _ if h.disk_full => EXIT_ERROR,
        Some("download" | "debrid") => EXIT_DOWNLOAD,
        Some("verify" | "repair") => EXIT_REPAIR,
        Some("extract") => EXIT_EXTRACT,
        _ => EXIT_ERROR,
    }
}

pub async fn run(g: Get) -> Res {
    let raw = std::fs::read(&g.nzb).map_err(|e| Fail::new(t!("cli.readFailed", path = g.nzb.display(), error = e)))?;
    // Servidores: los de --server o los del Nebula de esta máquina.
    crate::config::borrow_passwords();
    let local = crate::config::local_settings(&local_dirs());
    let servers: Vec<ServerConfig> = if g.servers.is_empty() {
        local_servers(local.as_ref())?
    } else {
        let mut list = g.servers.iter().enumerate().map(|(i, s)| parse_server(s, i as u32)).collect::<Result<Vec<_>, _>>()?;
        ask_passwords(&mut list)?;
        list
    };
    std::fs::create_dir_all(&g.output).map_err(|e| Fail::new(t!("cli.writeFailed", path = g.output.display(), error = e)))?;
    let output = std::fs::canonicalize(&g.output).unwrap_or(g.output.clone());

    let data = state_dir(&output, &raw);
    // Lo que haya de otra vez no se borra porque ahora falte algo para seguir.
    let had_state = data.is_dir();
    let paths = AppPaths::with(data.clone(), data.join("tools"));
    let lock = nebula_core::store::lock_dir(&data).map_err(Fail::new)?;
    logger::init(&paths.logs);
    logger::echo(g.verbose && !g.json);

    let mut settings = Settings {
        servers,
        download_dir: output.to_string_lossy().to_string(),
        ask_destination: false,
        features_chosen: true,
        first_run_done: true,
        feature_nntp: true,
        update_check: false,
        notify_complete: false,
        notify_failed: false,
        language: nebula_core::i18n::system_language().to_string(),
        ..Default::default()
    };
    if let Some(l) = &local {
        settings.par2_path = l.par2_path.clone();
        settings.seven_zip_path = l.seven_zip_path.clone();
    }
    if settings.par2_path.is_empty() {
        settings.par2_path = desktop_tool(&["par2.exe", "par2"]).unwrap_or_default();
    }
    if settings.seven_zip_path.is_empty() {
        settings.seven_zip_path = desktop_tool(&["7z.exe", "7zz"]).unwrap_or_default();
    }

    let engine = Engine::new(Arc::new(Headless), paths, settings);
    let ended = download(&g, &engine, raw, &output).await;
    engine.shutdown();
    drop(lock);
    let keep = match &ended {
        Ok(Ended::Done(h, _)) => h.status != "completed",
        Ok(_) => true,
        Err(_) => had_state,
    };
    if !keep {
        logger::close();
        let _ = std::fs::remove_dir_all(&data);
    }
    report(&g, ended?)
}

/// Lo descarga y espera a que acabe.
async fn download(g: &Get, engine: &Arc<Engine>, raw: Vec<u8>, output: &Path) -> Res<Ended> {
    let file = g.nzb.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let preview = engine.inspect_nzb_bytes(raw, file, true, g.nzb.to_string_lossy().to_string()).await.map_err(Fail::new)?;
    // Mejor saberlo ahora que después de bajarlo todo.
    for tl in engine.tools_status().iter().filter(|t| !g.no_pp && !t.found) {
        let needed = if tl.tool == "par2" { preview.par2_bytes > 0 } else { preview.has_archives };
        if needed {
            return Err(Fail::new(t!("cli.get.toolNeeded", tool = tl.tool)));
        }
        eprintln!("{} {}", t!("cli.warning"), t!("cli.toolMissing", tool = tl.tool));
    }

    engine.start();
    let options = match g.no_pp {
        true => JobOptions { par2: false, extract: false, delete_archives: false, delete_par2: false, create_folder: true },
        false => JobOptions::default(),
    };
    let name = preview.name.clone();
    let id = match resume(engine, g.fresh, &options, g.password.as_deref()) {
        Some(id) => {
            if !g.json {
                eprintln!("{}", t!("cli.get.resuming", name = name));
            }
            id
        }
        None => {
            let mut req = AddRequest::with_defaults(&preview, false);
            req.dest_dir = output.to_string_lossy().to_string();
            req.options = Some(options);
            if g.password.is_some() {
                req.password = g.password.clone();
            }
            engine.add_job(req).map_err(Fail::new)?
        }
    };

    let bar = if g.json || g.verbose {
        ProgressBar::hidden()
    } else {
        let b = ProgressBar::new(preview.total_bytes.max(1));
        b.set_style(
            ProgressStyle::with_template("{msg:12} [{bar:32.cyan/blue}] {bytes}/{total_bytes} {binary_bytes_per_sec} {eta}")
                .unwrap()
                .progress_chars("━╸─"),
        );
        b.enable_steady_tick(Duration::from_millis(200));
        b
    };
    if !g.json {
        eprintln!("{}", t!("cli.get.downloading", name = name, path = output.display()));
    }
    let mut stop = std::pin::pin!(interrupted());
    let mut ended = wait(engine, &id, &bar, g.timeout, stop.as_mut()).await;
    // Sin reparar, lo que está incompleto se entrega igual: el motor lo deja apartado, esperando a que alguien decida.
    let lost = match &ended {
        Ended::Done(h, _) if g.no_pp && h.failed_stage.as_deref() == Some("download") && h.can_retry_extract => Some((h.id.clone(), h.missing)),
        _ => None,
    };
    if let Some((id, missing)) = lost {
        if let Ok(id) = engine.retry_extract(&id, None) {
            ended = match wait(engine, &id, &bar, g.timeout, stop.as_mut()).await {
                Ended::Done(h, _) => Ended::Done(h, missing),
                other => other,
            };
        }
    }
    bar.finish_and_clear();
    Ok(ended)
}

/// Cómo acabó. `Done`: su entrada del historial y los artículos que faltan.
enum Ended {
    Done(Box<HistoryEntry>, u32),
    Interrupted(i32),
    GaveUp(i32, String),
}

/// Ctrl+C o, en Unix, `kill`: el código con el que hay que salir.
async fn interrupted() -> i32 {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        return tokio::select! {
            _ = tokio::signal::ctrl_c() => EXIT_INTERRUPTED,
            _ = term.recv() => crate::EXIT_TERMINATED,
        };
    }
    let _ = tokio::signal::ctrl_c().await;
    EXIT_INTERRUPTED
}

async fn wait(engine: &Arc<Engine>, id: &str, bar: &ProgressBar, timeout: u64, mut stop: std::pin::Pin<&mut impl std::future::Future<Output = i32>>) -> Ended {
    let mut tick = tokio::time::interval(Duration::from_millis(300));
    let mut patience = Patience::new(timeout);
    loop {
        tokio::select! {
            code = &mut stop => return Ended::Interrupted(code),
            _ = tick.tick() => {}
        }
        let snap = engine.snapshot();
        let Some(j) = snap.jobs.iter().find(|j| j.id == id) else {
            // La foto de la cola se renueva cada medio segundo: al principio puede no estar aún.
            match engine.history().into_iter().find(|h| h.id == id) {
                Some(h) => return Ended::Done(Box::new(h.clone()), h.missing),
                None => continue,
            }
        };
        bar.set_length(j.total.max(1));
        bar.set_position(j.done.min(j.total));
        let st = serde_json::to_value(j.status).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
        bar.set_message(crate::fmt::status(&st));
        // El motor se para si no puede escribir en el disco: aquí no hay nadie que lo reanude. Se mira en la cola de
        // verdad: en la foto puede seguir la pausa de la vez anterior.
        let stuck = {
            let st = engine.st.lock();
            let error = st.jobs.iter().find(|j| j.id == id && j.status == JobStatus::Paused).and_then(|j| j.error.clone());
            error.or_else(|| st.paused.then(|| t!("toast.diskFull")))
        };
        if let Some(why) = stuck {
            return Ended::GaveUp(EXIT_ERROR, why);
        }
        if !j.status.is_download() {
            patience.reset();
            continue;
        }
        let refused = !snap.servers.is_empty() && snap.servers.iter().all(|s| s.state == "auth");
        if patience.lost(j.done + j.failed, refused) {
            let why: Vec<String> = snap.servers.iter().filter_map(|s| Some(format!("{}: {}", s.name, s.last_error.as_ref()?))).collect();
            return Ended::GaveUp(EXIT_DOWNLOAD, if why.is_empty() { t!("cli.get.nothingReceived", secs = timeout) } else { why.join("; ") });
        }
    }
}

fn report(g: &Get, ended: Ended) -> Res {
    let again = |why: &str| if g.json { why.to_string() } else { format!("{} {}", t!("cli.get.failed", error = why), t!("cli.get.canResume")) };
    let (h, missing) = match ended {
        Ended::Done(h, missing) => (h, missing),
        Ended::Interrupted(code) => {
            if g.json {
                crate::fmt::print_json(&json!({ "status": "interrupted", "resumable": true }));
            }
            return Err(Fail::code(code, t!("cli.get.interrupted")));
        }
        Ended::GaveUp(code, why) => {
            if g.json {
                crate::fmt::print_json(&json!({ "status": "failed", "error": why, "stage": "download", "resumable": true }));
            }
            return Err(Fail::code(code, again(&why)));
        }
    };
    let ok = h.status == "completed";
    if g.json {
        crate::fmt::print_json(&json!({
            "name": h.name,
            "status": h.status,
            "path": h.dest,
            "size": h.size,
            "seconds": h.download_secs,
            "error": h.error,
            "stage": h.failed_stage,
            "warning": h.warning,
            "missingArticles": missing,
            "resumable": !ok,
        }));
    }
    if !ok {
        return Err(Fail::code(exit_for(&h), again(h.error.as_deref().unwrap_or(&h.status))));
    }
    if !g.json {
        println!("{}", t!("cli.get.done", path = h.dest));
    }
    // Sin reparar no hay forma de recuperar lo que falta: los archivos están, pero un script tiene que saberlo.
    if g.no_pp && missing > 0 {
        return Err(Fail::code(EXIT_DOWNLOAD, h.warning.unwrap_or_else(|| t!("pp.missingPar2Off", n = missing))));
    }
    if let Some(w) = h.warning.filter(|_| !g.json) {
        eprintln!("{} {}", t!("cli.warning"), w);
    }
    Ok(())
}

/// Sigue con lo que quedó a medias de este mismo NZB, si hay algo. Las opciones y la contraseña son las de ahora.
fn resume(engine: &Arc<Engine>, fresh: bool, options: &JobOptions, password: Option<&str>) -> Option<String> {
    let first = || engine.st.lock().jobs.first().map(|j| j.id.clone());
    if fresh {
        while let Some(id) = first() {
            engine.remove_job(&id, true);
        }
        for h in engine.history() {
            engine.remove_history(&h.id, true);
        }
        return None;
    }
    if engine.st.lock().paused {
        // Se llenó el disco.
        engine.set_paused(false);
    }
    let password = password.map(str::to_string);
    if let Some(id) = first() {
        if let Some(j) = engine.st.lock().jobs.first_mut() {
            j.options = options.clone();
            j.password = password.or(j.password.take());
        }
        engine.resume_job(&id);
        return Some(id);
    }
    let h = {
        let mut st = engine.st.lock();
        let h = st.history.first_mut()?;
        h.options = options.clone();
        h.password = password.or(h.password.take());
        h.clone()
    };
    // Solo le faltaba extraer: no hay nada que bajar.
    if h.can_retry_extract && h.failed_stage.as_deref() == Some("extract") {
        return engine.retry_extract(&h.id, None).ok();
    }
    engine.retry_history(&h.id).ok()
}

/// Cuánto se espera sin recibir nada.
struct Patience {
    limit: Duration,
    done: u64,
    since: Instant,
    refused: Option<Instant>,
}

impl Patience {
    fn new(secs: u64) -> Self {
        let limit = if secs == 0 { Duration::MAX } else { Duration::from_secs(secs) };
        Self { limit, done: 0, since: Instant::now(), refused: None }
    }

    /// Está con otra cosa (reparando, extrayendo): no se espera nada.
    fn reset(&mut self) {
        self.since = Instant::now();
    }

    /// `done`: bytes recibidos (o dados por perdidos). `refused`: ningún servidor acepta el usuario y la contraseña.
    fn lost(&mut self, done: u64, refused: bool) -> bool {
        if done != self.done {
            (self.done, self.since) = (done, Instant::now());
        }
        match refused {
            true => {
                self.refused.get_or_insert_with(Instant::now);
            }
            false => self.refused = None,
        }
        self.refused.is_some_and(|t| t.elapsed() >= Duration::from_secs(5)) || self.since.elapsed() >= self.limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers() {
        let s = parse_server("nntps://u%40x:p%3Ass@news.example.com?conns=30&verify=0", 0).unwrap();
        assert_eq!((s.host.as_str(), s.port, s.ssl), ("news.example.com", 563, true));
        assert_eq!((s.username.as_str(), s.password.as_str(), s.connections, s.verify_cert), ("u@x", "p:ss", 30, false));
        let s = parse_server("nntp://127.0.0.1:1119", 1).unwrap();
        assert_eq!((s.port, s.ssl, s.priority), (1119, false, 1));
        assert_eq!(parse_server("news.example.com", 0).unwrap().port, 563);
        assert!(parse_server("http://x", 0).is_err());
    }

    #[test]
    fn the_same_nzb_goes_on_where_it_was() {
        let out = Path::new("/descargas");
        assert_eq!(state_dir(out, b"<nzb/>"), state_dir(out, b"<nzb/>"));
        assert_ne!(state_dir(out, b"<nzb/>"), state_dir(out, b"<nzb></nzb>"));
        assert!(state_dir(out, b"x").file_name().unwrap().to_str().unwrap().starts_with(".nebula-get-"));
    }

    #[test]
    fn patience() {
        let mut p = Patience::new(60);
        assert!(!p.lost(0, false) && !p.lost(0, true));
        p.limit = Duration::from_millis(200);
        std::thread::sleep(Duration::from_millis(250));
        // Ha llegado algo: se vuelve a contar.
        assert!(!p.lost(10, false));
        std::thread::sleep(Duration::from_millis(250));
        assert!(p.lost(10, false));
        p.reset();
        assert!(!p.lost(10, false));
        assert_eq!(Patience::new(0).limit, Duration::MAX);
    }

    #[test]
    fn exit_codes() {
        let failed = |stage: &str, disk_full| HistoryEntry { failed_stage: Some(stage.into()), disk_full, ..Default::default() };
        assert_eq!(exit_for(&failed("download", false)), EXIT_DOWNLOAD);
        assert_eq!(exit_for(&failed("repair", false)), EXIT_REPAIR);
        assert_eq!(exit_for(&failed("extract", false)), EXIT_EXTRACT);
        // Que no quepa no es culpa del comprimido.
        assert_eq!(exit_for(&failed("extract", true)), EXIT_ERROR);
    }
}
