// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Lo que comparten las pruebas de extremo a extremo: el motor de verdad, sin interfaz, contra un servidor
//! NNTP simulado (`dev/nntp-bench`) que puede fallar a propósito.
#![allow(dead_code, unused_imports)]
pub use nebula_core::config::{AppPaths, ServerConfig, Settings};
pub use nebula_core::engine::{AddRequest, Engine, HistoryEntry, JobStatus};
pub use nntp_bench::{Post, Server};
use nebula_core::Headless;
pub use std::path::{Path, PathBuf};
pub use std::sync::atomic::Ordering::SeqCst;
pub use std::sync::Arc;
pub use std::time::{Duration, Instant};

pub const PART: usize = 40_000;

/// Contenido que no se comprime ni se repite, siempre el mismo para el mismo tamaño.
pub fn noise(len: usize) -> Vec<u8> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ len as u64;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

pub struct Dir(pub PathBuf);

impl Dir {
    pub fn new() -> Self {
        let d = std::env::temp_dir().join(format!("nebula-e2e-{}", nebula_core::util::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }

    /// Una carpeta dentro de esta, creada.
    pub fn sub(&self, name: &str) -> PathBuf {
        let d = self.0.join(name);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Todo lo que hay en la carpeta de descargas, con rutas relativas y `/`.
    pub fn downloads(&self) -> Vec<String> {
        files(&self.0.join("bajadas"))
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn files(root: &Path) -> Vec<String> {
    nebula_core::util::tree_files(root).iter().map(|(p, _)| p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/")).collect()
}

/// Un servidor simulado escuchando y su configuración.
pub async fn server(id: &str) -> (Arc<Server>, ServerConfig) {
    let s = Server::new("ana", "secreta");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(s.clone().serve(listener));
    let cfg = ServerConfig {
        id: id.into(),
        name: id.into(),
        host: "127.0.0.1".into(),
        port,
        ssl: false,
        username: "ana".into(),
        password: "secreta".into(),
        connections: 5,
        ..Default::default()
    };
    (s, cfg)
}

pub fn engine(dir: &Dir, servers: Vec<ServerConfig>, tune: impl FnOnce(&mut Settings)) -> Arc<Engine> {
    let paths = AppPaths::with(dir.0.join("datos"), dir.0.join("datos").join("tools"));
    let mut settings = Settings {
        servers,
        download_dir: dir.0.join("bajadas").to_string_lossy().into(),
        timeout_secs: 5,
        ..Default::default()
    };
    tune(&mut settings);
    let e = Engine::new(Arc::new(Headless), paths, settings);
    e.start();
    e
}

pub fn add(e: &Arc<Engine>, nzb: &str, tune: impl FnOnce(&mut AddRequest)) -> String {
    let p = e.register_pending(nzb.as_bytes().to_vec(), "Prueba.nzb", true, "prueba".into()).unwrap();
    let mut req = AddRequest::with_defaults(&p, false);
    tune(&mut req);
    e.add_job(req).unwrap()
}

pub async fn until(what: &str, secs: u64, mut ok: impl FnMut() -> bool) {
    let limit = Instant::now() + Duration::from_secs(secs);
    while !ok() {
        assert!(Instant::now() < limit, "no llega: {}", what);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Espera a que acabe (bien o mal) y devuelve su entrada del historial.
/// Cierra Nebula y deja todo como al acabar su proceso. Aquí el proceso sigue, y con él los archivos que tenía
/// abiertos: en Windows, 7-Zip no puede leer los que otro está escribiendo.
pub async fn close(e: &Arc<Engine>, srv: &Server) {
    e.shutdown();
    until("el cierre de las conexiones", 5, || srv.active.load(SeqCst) == 0).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    for f in e.st.lock().jobs.iter().flat_map(|j| &j.files) {
        if let Some(open) = &f.handle {
            open.close();
        }
    }
}

pub async fn finished(e: &Arc<Engine>, secs: u64) -> HistoryEntry {
    until("el final de la descarga", secs, || !e.history().is_empty()).await;
    e.history()[0].clone()
}

pub fn read(dir: &Dir, file: &str) -> Vec<u8> {
    fn find(d: &Path, name: &str) -> Option<PathBuf> {
        for f in std::fs::read_dir(d).ok()?.flatten() {
            let p = f.path();
            if p.is_dir() {
                if let Some(x) = find(&p, name) {
                    return Some(x);
                }
            } else if f.file_name() == name {
                return Some(p);
            }
        }
        None
    }
    std::fs::read(find(&dir.0.join("bajadas"), file).unwrap_or_else(|| panic!("falta {}", file))).unwrap()
}

pub fn has(tool: &str) -> bool {
    std::process::Command::new(tool).arg("--help").output().is_ok()
}

/// 7-Zip y par2 para preparar los archivos de prueba. En la CI de Linux están siempre; en un equipo sin ellos,
/// las pruebas que los necesitan se saltan.
pub fn tools() -> Option<&'static str> {
    let zip = ["7zz", "7z", "7za"].into_iter().find(|t| has(t));
    if zip.is_none() || !has("par2") {
        assert!(std::env::var_os("NEBULA_TEST_TOOLS").is_none(), "faltan par2 o 7-Zip");
        eprintln!("sin par2 o sin 7-Zip: no se prueba");
        return None;
    }
    zip
}

pub fn run(dir: &Path, cmd: &str, args: &[&str]) {
    let out = std::process::Command::new(cmd).args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "{} {:?}: {}{}", cmd, args, String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}
