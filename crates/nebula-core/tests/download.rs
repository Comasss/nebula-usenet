// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Descargas de extremo a extremo contra un servidor NNTP simulado (`dev/nntp-bench`) que puede
//! fallar a propósito: el motor de verdad, sin interfaz, desde el NZB hasta el archivo en su carpeta.
use nebula_core::categories::PRIO_FORCE;
use nebula_core::config::{AppPaths, ServerConfig, Settings};
use nebula_core::engine::{AddRequest, Engine, HistoryEntry, JobStatus};
use nebula_core::Headless;
use nntp_bench::{Post, Server};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::SeqCst;
use std::sync::Arc;
use std::time::{Duration, Instant};

const PART: usize = 40_000;

/// Contenido que no se comprime ni se repite, siempre el mismo para el mismo tamaño.
fn noise(len: usize) -> Vec<u8> {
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

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let d = std::env::temp_dir().join(format!("nebula-e2e-{}", nebula_core::util::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Un servidor simulado escuchando y su configuración.
async fn server(id: &str) -> (Arc<Server>, ServerConfig) {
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

fn engine(dir: &Dir, servers: Vec<ServerConfig>, tune: impl FnOnce(&mut Settings)) -> Arc<Engine> {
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

fn add(e: &Arc<Engine>, nzb: &str, tune: impl FnOnce(&mut AddRequest)) -> String {
    let p = e.register_pending(nzb.as_bytes().to_vec(), "Prueba.nzb", true, "prueba".into()).unwrap();
    let mut req = AddRequest::with_defaults(&p, false);
    tune(&mut req);
    e.add_job(req).unwrap()
}

async fn until(what: &str, secs: u64, mut ok: impl FnMut() -> bool) {
    let limit = Instant::now() + Duration::from_secs(secs);
    while !ok() {
        assert!(Instant::now() < limit, "no llega: {}", what);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Espera a que acabe (bien o mal) y devuelve su entrada del historial.
async fn finished(e: &Arc<Engine>, secs: u64) -> HistoryEntry {
    until("el final de la descarga", secs, || !e.history().is_empty()).await;
    e.history()[0].clone()
}

fn read(dir: &Dir, file: &str) -> Vec<u8> {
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn downloads_with_requests_in_flight() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let data = noise(4_000_000);
    let post = Post::new(&[("película.bin".into(), data.clone())], PART);
    srv.publish(&post);
    srv.delay_ms.store(20, SeqCst);
    let e = engine(&dir, vec![ServerConfig { pipelining: 4, ..cfg }], |_| {});
    add(&e, &post.nzb, |_| {});
    let h = finished(&e, 30).await;
    assert_eq!((h.status.as_str(), h.error.as_deref()), ("completed", None));
    assert!(read(&dir, "película.bin") == data);
    // Se piden varios por conexión sin esperar, sin pasar de lo configurado ni pedir nada dos veces.
    assert_eq!(srv.queued.load(SeqCst), 4);
    assert_eq!(srv.bodies.load(SeqCst), 100);
    assert!(srv.peak.load(SeqCst) <= 5 && srv.refused.load(SeqCst) == 0);
    assert!(srv.strange.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_request_at_a_time_if_so_configured() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let data = noise(1_000_000);
    let post = Post::new(&[("a.bin".into(), data.clone())], PART);
    srv.publish(&post);
    let e = engine(&dir, vec![ServerConfig { pipelining: 1, ..cfg }], |_| {});
    add(&e, &post.nzb, |_| {});
    assert_eq!(finished(&e, 30).await.status, "completed");
    assert!(read(&dir, "a.bin") == data);
    assert_eq!(srv.queued.load(SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_ignores_requests_in_flight() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let data = noise(1_000_000);
    let post = Post::new(&[("a.bin".into(), data.clone())], PART);
    srv.publish(&post);
    srv.deaf_while_busy.store(true, SeqCst);
    srv.delay_ms.store(20, SeqCst);
    let e = engine(&dir, vec![ServerConfig { pipelining: 3, ..cfg }], |_| {});
    add(&e, &post.nzb, |_| {});
    // En cuanto se ve que se salta peticiones, se pide de uno en uno; y nunca se toma la respuesta
    // de un artículo por la de otro.
    assert_eq!(finished(&e, 40).await.status, "completed");
    assert!(read(&dir, "a.bin") == data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fewer_connections_than_configured() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let data = noise(4_000_000);
    let post = Post::new(&[("a.bin".into(), data.clone())], PART);
    srv.publish(&post);
    srv.max_conns.store(3, SeqCst);
    srv.delay_ms.store(10, SeqCst);
    let e = engine(&dir, vec![ServerConfig { connections: 12, ..cfg }], |_| {});
    add(&e, &post.nzb, |_| {});
    until("las conexiones que admite", 10, || srv.active.load(SeqCst) == 3).await;
    assert_eq!(finished(&e, 30).await.status, "completed");
    assert!(read(&dir, "a.bin") == data);
    // Se queda con las 3 que admite, sin insistir con las demás.
    assert_eq!(srv.peak.load(SeqCst), 3);
    assert!(srv.refused.load(SeqCst) <= 9, "{} rechazos", srv.refused.load(SeqCst));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rejected_login_is_one_attempt_and_is_retried_later() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let data = noise(500_000);
    let post = Post::new(&[("a.bin".into(), data.clone())], PART);
    srv.publish(&post);
    srv.deny_login.store(true, SeqCst);
    let e = engine(&dir, vec![ServerConfig { connections: 20, ..cfg }], |_| {});
    add(&e, &post.nzb, |_| {});
    let rejected = || e.st.lock().servers[0].auth_failed;
    until("el rechazo", 10, rejected).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    // Un intento, no veinte: a algunos proveedores les bastan unos pocos para bloquear la cuenta.
    assert_eq!(srv.logins.load(SeqCst), 1);
    assert!(e.history().is_empty());
    // Era algo pasajero. Al cumplirse la espera (aquí se adelanta) vuelve a entrar solo.
    srv.deny_login.store(false, SeqCst);
    e.st.lock().servers[0].down_until = Some(Instant::now());
    assert_eq!(finished(&e, 30).await.status, "completed");
    assert!(!rejected() && read(&dir, "a.bin") == data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changing_a_server_never_exceeds_its_connections() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let data = noise(12_000_000);
    let post = Post::new(&[("a.bin".into(), data.clone())], PART);
    srv.publish(&post);
    // La cuenta admite justo las configuradas: una de más se rechaza.
    srv.max_conns.store(5, SeqCst);
    srv.delay_ms.store(100, SeqCst);
    let e = engine(&dir, vec![cfg], |_| {});
    add(&e, &post.nzb, |_| {});
    for n in 0..4 {
        until("conexiones abiertas", 10, || srv.active.load(SeqCst) >= 3).await;
        let mut s = e.settings.read().clone();
        s.servers[0].name = format!("Servidor {}", n);
        e.apply_settings(s).unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert!(e.history().is_empty(), "ha acabado antes de los cambios");
    assert_eq!(finished(&e, 40).await.status, "completed");
    assert!(read(&dir, "a.bin") == data);
    // Alguna suelta puede llegar antes de que el servidor vea cerrarse las otras; una tanda, no.
    assert!(srv.refused.load(SeqCst) <= 2, "{} rechazos", srv.refused.load(SeqCst));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_and_removed_articles_come_from_the_backup() {
    let dir = Dir::new();
    let (main, cfg) = server("principal").await;
    let (backup, cfg2) = server("respaldo").await;
    let data = noise(3_000_000);
    let post = Post::new(&[("a.bin".into(), data.clone())], PART);
    main.publish(&post);
    backup.publish(&post);
    // Unos no los tiene (430) y otros los ha retirado (451).
    let gone: Vec<String> = post.pick(12).into_iter().collect();
    main.missing.lock().unwrap().extend(gone[..6].iter().cloned());
    main.removed.lock().unwrap().extend(gone[6..].iter().cloned());
    let e = engine(&dir, vec![cfg, ServerConfig { priority: 1, ..cfg2 }], |_| {});
    add(&e, &post.nzb, |_| {});
    assert_eq!(finished(&e, 30).await.status, "completed");
    assert!(read(&dir, "a.bin") == data);
    assert_eq!((main.bodies.load(SeqCst), backup.bodies.load(SeqCst)), (75 - 12, 12));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cut_connections_are_reopened() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let data = noise(3_000_000);
    let post = Post::new(&[("a.bin".into(), data.clone())], PART);
    srv.publish(&post);
    let e = engine(&dir, vec![cfg], |_| {});
    // Que ya haya funcionado alguna conexión, y después se corten unas cuantas a medias.
    srv.delay_ms.store(10, SeqCst);
    add(&e, &post.nzb, |_| {});
    until("los primeros artículos", 10, || srv.bodies.load(SeqCst) > 10).await;
    srv.cut_bodies.store(8, SeqCst);
    assert_eq!(finished(&e, 30).await.status, "completed");
    assert_eq!(srv.cut_bodies.load(SeqCst), 0);
    assert!(read(&dir, "a.bin") == data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn precheck_asks_for_many_at_once() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let data = noise(3_000_000);
    let post = Post::new(&[("a.bin".into(), data.clone())], PART);
    srv.publish(&post);
    srv.delay_ms.store(20, SeqCst);
    let e = engine(&dir, vec![ServerConfig { connections: 2, ..cfg }], |s| s.precheck = true);
    add(&e, &post.nzb, |_| {});
    assert_eq!(finished(&e, 30).await.status, "completed");
    assert!(read(&dir, "a.bin") == data);
    assert_eq!((srv.stats.load(SeqCst), srv.bodies.load(SeqCst)), (75, 75));
    assert!(srv.queued.load(SeqCst) > 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_nzb_cannot_send_its_own_commands() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let data = noise(200_000);
    let post = Post::new(&[("a.bin".into(), data.clone())], PART);
    srv.publish(&post);
    let e = engine(&dir, vec![cfg], |s| s.abort_hopeless = false);
    let nzb = post.nzb.replacen(&post.data_ids[0], "x@y&gt;&#13;&#10;POST&#13;&#10;STAT &lt;z", 1);
    assert_ne!(nzb, post.nzb);
    add(&e, &nzb, |_| {});
    finished(&e, 30).await;
    assert_eq!(*srv.strange.lock().unwrap(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_queue_survives_a_restart() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let data = noise(4_000_000);
    let post = Post::new(&[("a.bin".into(), data.clone())], PART);
    srv.publish(&post);
    srv.delay_ms.store(30, SeqCst);
    let e = engine(&dir, vec![cfg.clone()], |_| {});
    add(&e, &post.nzb, |_| {});
    until("la mitad", 20, || srv.bodies.load(SeqCst) > 40).await;
    e.shutdown();
    // Las conexiones se cierran al salir: si no, el servidor las contaría al volver.
    until("el cierre de las conexiones", 5, || srv.active.load(SeqCst) == 0).await;
    let before = srv.bodies.load(SeqCst);
    assert!(before < 100 && e.history().is_empty());
    let e = engine(&dir, vec![cfg], |_| {});
    assert_eq!(finished(&e, 30).await.status, "completed");
    assert!(read(&dir, "a.bin") == data);
    // Solo se vuelve a bajar lo que estaba en vuelo.
    assert!(srv.bodies.load(SeqCst) <= 100 + 20, "{} artículos", srv.bodies.load(SeqCst));
}

/// `/dev/full` devuelve «no queda espacio» a cualquier escritura: un disco lleno sin llenar ninguno.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_disk_pauses_the_queue() {
    for priority in [None, Some(PRIO_FORCE)] {
        let dir = Dir::new();
        let (srv, cfg) = server("a").await;
        let data = noise(2_000_000);
        let post = Post::new(&[("a.bin".into(), data.clone())], PART);
        srv.publish(&post);
        let mut events = nebula_core::bus::subscribe();
        let e = engine(&dir, vec![cfg], |_| {});
        let id = add(&e, &post.nzb, |r| {
            r.paused = true;
            r.priority = priority;
        });
        let file = {
            let st = e.st.lock();
            std::fs::create_dir_all(&st.jobs[0].work_dir).unwrap();
            st.jobs[0].work_dir.join(&st.jobs[0].files[0].name)
        };
        std::os::unix::fs::symlink("/dev/full", &file).unwrap();
        e.resume_job(&id);
        until("la pausa", 10, || e.st.lock().paused).await;
        tokio::time::sleep(Duration::from_millis(800)).await;
        // Nada se da por bajado ni por perdido, y no se sigue pidiendo lo que no cabe.
        {
            let st = e.st.lock();
            assert_eq!((st.jobs[0].done_bytes, st.jobs[0].failed_segs), (0, 0));
            assert_eq!(st.jobs[0].status == JobStatus::Paused, priority.is_some());
        }
        let asked = srv.bodies.load(SeqCst);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(srv.bodies.load(SeqCst), asked);
        // Un solo aviso, no uno por conexión.
        let full = nebula_core::t!("toast.diskFull");
        let mut toasts = 0;
        while let Ok(ev) = events.try_recv() {
            if let nebula_core::bus::Event::Toast(t) = ev {
                toasts += (t.message == full) as u32;
            }
        }
        assert_eq!(toasts, 1);
        // Al hacer sitio y reanudar, termina.
        std::fs::remove_file(&file).unwrap();
        for f in e.st.lock().jobs[0].files.iter_mut() {
            f.handle = None;
        }
        e.set_paused(false);
        e.resume_job(&id);
        assert_eq!(finished(&e, 30).await.status, "completed");
        assert!(read(&dir, "a.bin") == data);
    }
}

fn has(tool: &str) -> bool {
    std::process::Command::new(tool).arg("--help").output().is_ok()
}

/// El recorrido entero: faltan artículos, se repara con par2, se extrae y se limpia.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repairs_and_extracts() {
    let Some(zip) = ["7zz", "7z", "7za"].into_iter().find(|t| has(t)) else { return eprintln!("sin 7-Zip: no se prueba") };
    if !has("par2") {
        return eprintln!("sin par2: no se prueba");
    }
    let dir = Dir::new();
    let src = dir.0.join("origen");
    std::fs::create_dir_all(&src).unwrap();
    let movie = noise(3_000_000);
    std::fs::write(src.join("Peli.mkv"), &movie).unwrap();
    let run = |cmd: &str, args: &[&str]| {
        let out = std::process::Command::new(cmd).args(args).current_dir(&src).output().unwrap();
        assert!(out.status.success(), "{} {:?}: {}", cmd, args, String::from_utf8_lossy(&out.stdout));
    };
    run(zip, &["a", "-mx0", "-v1000000b", "-pclave", "Peli.7z", "Peli.mkv"]);
    std::fs::remove_file(src.join("Peli.mkv")).unwrap();
    run("par2", &["c", "-q", "-r30", "-s40000", "Peli.par2", "Peli.7z.001", "Peli.7z.002", "Peli.7z.003", "Peli.7z.004"]);
    let post = Post::from_dir(&src, PART).unwrap();
    let (srv, cfg) = server("a").await;
    srv.publish(&post);
    *srv.missing.lock().unwrap() = post.pick(5);
    let e = engine(&dir, vec![cfg], |_| {});
    add(&e, &post.nzb, |r| r.password = Some("clave".into()));
    let h = finished(&e, 120).await;
    assert_eq!((h.status.as_str(), h.error.as_deref()), ("completed", None));
    assert!(read(&dir, "Peli.mkv") == movie);
    let left: Vec<String> = std::fs::read_dir(&h.dest).unwrap().flatten().map(|f| f.file_name().to_string_lossy().to_string()).collect();
    assert_eq!(left, ["Peli.mkv"]);
}
