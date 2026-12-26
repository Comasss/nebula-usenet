// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! nebula-server: el motor de Nebula sin ventana, con la interfaz en el navegador y las APIs
//! Newznab y SABnzbd en el mismo puerto. Para servidores, NAS y Docker.
#[macro_use]
extern crate nebula_core;

mod auth;
mod http;
mod listen;
mod rpc;

use clap::Parser;
use nebula_core::config::{AppPaths, Settings};
use nebula_core::engine::Engine;
use nebula_core::store::{self, Stored};
use nebula_core::{i18n, logger, Platform};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Parser, Debug)]
#[command(name = "nebula-server", version, about = "Nebula Usenet downloader: web interface, Newznab and SABnzbd APIs")]
struct Args {
    /// Data folder (settings, queue, history, logs). Default: /config in Docker, ~/.config/nebula elsewhere.
    #[arg(long, env = "NEBULA_DATA_DIR")]
    data_dir: Option<PathBuf>,
    /// Port for the web interface and the APIs.
    #[arg(long, env = "NEBULA_PORT", default_value_t = 5080, global = true)]
    port: u16,
    /// Address to listen on (0.0.0.0 = every network interface, :: = IPv6 too, 127.0.0.1 = this machine only).
    #[arg(long, env = "NEBULA_BIND", default_value = "0.0.0.0", global = true)]
    bind: String,
    /// Default download folder (used until another one is chosen in Settings → Folders).
    #[arg(long, env = "NEBULA_DOWNLOAD_DIR")]
    download_dir: Option<PathBuf>,
    /// Sites allowed to show Nebula inside a frame, as in the frame-ancestors policy ("'self' https://panel.lan").
    #[arg(long, env = "NEBULA_FRAME_ANCESTORS", default_value = "'self'")]
    frame_ancestors: String,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(clap::Subcommand, Debug)]
enum Command {
    /// Exit with 0 if the server on --port/--bind answers /health (Docker HEALTHCHECK, monitors).
    Healthcheck,
    /// Print the code needed to create the web user, while there isn't one yet.
    SetupCode,
}

/// El servidor no tiene ventana, y sirve las APIs en su propio puerto.
struct Web;

impl Platform for Web {
    fn serves_api(&self) -> bool {
        true
    }
}

/// Dirección en la que escuchar: una IP (las IPv6, con corchetes o sin ellos) o «localhost».
fn bind_ip(bind: &str) -> Option<IpAddr> {
    let b = bind.trim();
    if b.eq_ignore_ascii_case("localhost") {
        return Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    b.strip_prefix('[').and_then(|b| b.strip_suffix(']')).unwrap_or(b).parse().ok()
}

/// Pregunta a /health del servidor que ya está en marcha. Sin curl ni wget en la imagen.
fn healthcheck(bind: &str, port: u16) -> bool {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;
    let ip = match bind_ip(bind) {
        Some(ip) if !ip.is_unspecified() => ip,
        Some(IpAddr::V6(_)) => IpAddr::V6(Ipv6Addr::LOCALHOST),
        _ => IpAddr::V4(Ipv4Addr::LOCALHOST),
    };
    let timeout = Duration::from_secs(4);
    let Ok(mut s) = TcpStream::connect_timeout(&SocketAddr::new(ip, port), timeout) else { return false };
    let _ = s.set_read_timeout(Some(timeout));
    if s.write_all(b"GET /health HTTP/1.0\r\nHost: localhost\r\n\r\n").is_err() {
        return false;
    }
    let mut buf = Vec::new();
    let _ = s.take(4096).read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    text.starts_with("HTTP/1.") && text.split_whitespace().nth(1) == Some("200") && text.contains("\"ok\"")
}

/// /config dentro de Docker; si no, la carpeta de configuración del usuario.
fn default_data_dir() -> PathBuf {
    if std::env::var_os("NEBULA_DOCKER").is_some() || std::path::Path::new("/.dockerenv").exists() {
        return PathBuf::from("/config");
    }
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    if cfg!(windows) {
        base.join("Nebula Server")
    } else {
        base.join("nebula")
    }
}

/// Espera a Ctrl+C o a SIGTERM (docker stop, systemctl stop).
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = term => {},
    }
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    if let Some(Command::Healthcheck) = args.command {
        std::process::exit(if healthcheck(&args.bind, args.port) { 0 } else { 1 });
    }
    nebula_core::rt::set_handle(tokio::runtime::Handle::current());
    let data = args.data_dir.clone().unwrap_or_else(default_data_dir);
    if let Some(Command::SetupCode) = args.command {
        i18n::set(i18n::system_language());
        match auth::peek_setup_code(&data) {
            Some(code) => println!("{}", code),
            None => {
                eprintln!("{}", t!("server.noSetupCode", path = data.display()));
                std::process::exit(1);
            }
        }
        return;
    }
    // Las herramientas propias (si se ponen ahí) van en <datos>/tools; si no, las del sistema.
    let paths = AppPaths::with(data.clone(), data.join("tools"));
    logger::init(&paths.logs);
    logger::echo(true);

    // La carpeta de descargas por defecto (la que se usa si config.json no dice otra).
    if let Some(d) = &args.download_dir {
        std::env::set_var("NEBULA_DOWNLOAD_DIR", d);
    }
    // Unos ajustes o un usuario que no se pueden leer no son un primer arranque: se para aquí, sin
    // tocar nada, en vez de empezar de cero encima de ellos.
    let refuse = |msg: String| -> ! {
        lerror!("{}", msg);
        std::process::exit(1);
    };
    i18n::set(i18n::system_language());
    // Mientras Nebula esté en marcha, la carpeta es suya.
    let _lock = match store::lock_dir(&paths.data) {
        Ok(l) => l,
        Err(e) => refuse(e),
    };
    let mut first_run = false;
    let mut settings = match Settings::load(&paths) {
        Stored::Ok(s) => s,
        Stored::Missing => {
            first_run = true;
            Settings::default()
        }
        Stored::Restored(s, d) => {
            store::notice(store::restored_message(&d));
            s
        }
        Stored::Unreadable(d) => refuse(t!("server.configDamaged", path = d.path.display(), error = d.error)),
    };
    let auth = match auth::Auth::load(&paths.data) {
        Ok(a) => a,
        Err(e) => refuse(e),
    };
    if settings.language.is_empty() || !i18n::set(&settings.language) {
        i18n::set(i18n::system_language());
    }
    // Que siempre haya una API key que copiar en Sonarr y Radarr. La que no se ha podido descifrar no se
    // cambia: puede volver, y con otra dejarían de entrar.
    let locked_key = !settings.api_key_enc.is_empty();
    let new_key = settings.api_key.trim().is_empty() && !locked_key;
    if new_key {
        settings.api_key = uuid::Uuid::new_v4().simple().to_string();
    }
    if locked_key {
        lwarn!("{}", t!("log.server.keyLocked"));
    }
    // Hasta la 1.13.2 «Activar API» no hacía nada aquí: la API contestaba siempre. Desde entonces manda, y
    // al actualizar no se tiene que quedar nadie fuera.
    let old = settings.saved_by.is_empty();
    if old {
        settings.api_enabled = true;
    }
    if first_run || new_key || old {
        if let Err(e) = settings.save(&paths) {
            lerror!("{}", e);
        }
    }

    let addr = match bind_ip(&args.bind) {
        Some(ip) => SocketAddr::new(ip, args.port),
        None => {
            eprintln!("{}", t!("server.badAddress", address = format!("{}:{}", args.bind, args.port)));
            std::process::exit(2);
        }
    };
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("{}", t!("server.bindFailed", address = addr, error = e));
            std::process::exit(1);
        }
    };

    nebula_core::remote::init(&paths.data);
    let engine = Engine::new(Arc::new(Web), paths.clone(), settings);
    engine.start();
    nebula_core::rss::start(engine.clone());
    linfo!("{}", t!("log.server.data", path = paths.data.display()));
    let shown = if addr.ip().is_unspecified() { format!("http://localhost:{}", addr.port()) } else { format!("http://{}", addr) };
    linfo!("{}", t!("log.server.listening", url = shown));
    if auth.needs_setup() {
        // Por la salida y no al registro: el código no tiene por qué quedarse en un archivo.
        println!("\n{}\n", t!("server.setup", code = auth.setup_code(), url = format!("{}/#setup={}", shown, auth.setup_code())));
    }

    let state = Arc::new(http::AppState::new(engine.clone(), auth, &args.frame_ancestors));
    let app = http::router(state).into_make_service_with_connect_info::<http::Peer>();
    // Al recibir la señal se dejan de aceptar conexiones; las que siguen abiertas (eventos de la
    // interfaz) tienen unos segundos antes de cerrarse.
    let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
    let serve = axum::serve(listen::Capped::new(listener), app).with_graceful_shutdown(async move {
        shutdown_signal().await;
        linfo!("{}", t!("log.server.stopping"));
        let _ = stop_tx.send(true);
    });
    tokio::select! {
        r = serve => {
            if let Err(e) = r {
                lerror!("{}", e);
            }
        }
        _ = async {
            let _ = stop_rx.wait_for(|v| *v).await;
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        } => {}
    }
    // Se guarda la cola y el historial antes de salir.
    engine.shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        for ok in ["0.0.0.0", "127.0.0.1", "::", "[::]", "::1", " 192.168.1.5 ", "localhost"] {
            assert!(bind_ip(ok).is_some(), "{ok}");
        }
        assert_eq!(SocketAddr::new(bind_ip("::").unwrap(), 5080).to_string(), "[::]:5080");
        assert!(bind_ip("nas.local").is_none() && bind_ip("").is_none());
    }
}
