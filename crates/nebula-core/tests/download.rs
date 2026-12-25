// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Descargas de extremo a extremo contra un servidor NNTP simulado (`dev/nntp-bench`) que puede
//! fallar a propósito: el motor de verdad, sin interfaz, desde el NZB hasta el archivo en su carpeta.
mod common;

use common::*;
#[cfg(target_os = "linux")]
use nebula_core::categories::PRIO_FORCE;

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

/// El principal se cae un rato y al de respaldo le faltan artículos: que no conteste no es que no los
/// tenga. Se le espera, y al volver los pone él.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_outage_of_the_main_server_loses_nothing() {
    for (optional, minutes, status) in [(false, 0, "completed"), (true, 0, "failed"), (false, 11, "failed")] {
        let dir = Dir::new();
        let (main, cfg) = server("principal").await;
        let (backup, cfg2) = server("respaldo").await;
        let data = noise(6_000_000);
        let post = Post::new(&[("a.mkv".into(), data.clone())], PART);
        main.publish(&post);
        backup.publish(&post);
        backup.missing.lock().unwrap().extend(post.data_ids[90..].iter().cloned());
        main.delay_ms.store(40, SeqCst);
        let e = engine(&dir, vec![ServerConfig { optional, ..cfg }, ServerConfig { priority: 1, ..cfg2 }], |s| s.abort_hopeless = false);
        add(&e, &post.nzb, |_| {});
        until("los primeros artículos", 10, || main.bodies.load(SeqCst) > 10).await;
        main.down.store(true, SeqCst);
        until("la caída", 20, || e.st.lock().servers[0].down_since.is_some()).await;
        if minutes > 0 {
            // Lleva caído más de lo que se le espera.
            let mut st = e.st.lock();
            st.servers[0].down_since = Instant::now().checked_sub(Duration::from_secs(minutes * 60));
        }
        if status == "failed" {
            assert_eq!(finished(&e, 30).await.status, "failed");
            continue;
        }
        until("lo que tiene el respaldo", 20, || e.st.lock().jobs[0].done_bytes > post.nzb.len() as u64 && backup.active.load(SeqCst) > 0 && e.st.lock().jobs[0].fresh.is_empty()).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(e.st.lock().jobs[0].failed_segs, 0);
        main.down.store(false, SeqCst);
        e.st.lock().servers[0].down_until = Some(Instant::now());
        assert_eq!(finished(&e, 40).await.status, status);
        assert!(read(&dir, "a.mkv") == data);
    }
}

/// Cambiar los servidores con artículos en vuelo no los da por perdidos.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn editing_the_servers_keeps_what_is_in_flight() {
    let dir = Dir::new();
    let (_empty, cfg) = server("vacio").await;
    let (backup, cfg2) = server("respaldo").await;
    let data = noise(4_000_000);
    let post = Post::new(&[("a.mkv".into(), data.clone())], PART);
    backup.publish(&post);
    backup.delay_ms.store(400, SeqCst);
    let cfg2 = ServerConfig { priority: 1, ..cfg2 };
    let e = engine(&dir, vec![cfg, cfg2.clone()], |s| s.abort_hopeless = false);
    add(&e, &post.nzb, |_| {});
    until("el respaldo descargando", 15, || backup.bodies.load(SeqCst) >= 20).await;
    let mut s = e.settings.read().clone();
    s.servers = vec![cfg2];
    e.apply_settings(s).unwrap();
    let h = finished(&e, 60).await;
    assert_eq!((h.status.as_str(), h.error.as_deref()), ("completed", None));
    assert!(read(&dir, "a.mkv") == data);
}

/// Un servidor que se añade a mitad puede tener lo que ya se daba por perdido.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_server_is_asked_for_what_was_lost() {
    let dir = Dir::new();
    let (first, cfg) = server("a").await;
    let (second, cfg2) = server("b").await;
    let data = noise(4_000_000);
    let post = Post::new(&[("a.mkv".into(), data.clone())], PART);
    first.publish(&post);
    second.publish(&post);
    first.missing.lock().unwrap().extend(post.data_ids[..10].iter().cloned());
    first.delay_ms.store(100, SeqCst);
    let e = engine(&dir, vec![cfg.clone()], |s| s.abort_hopeless = false);
    add(&e, &post.nzb, |_| {});
    until("los perdidos", 15, || e.st.lock().jobs[0].failed_segs == 10).await;
    let mut s = e.settings.read().clone();
    s.servers = vec![cfg, ServerConfig { priority: 1, ..cfg2 }];
    e.apply_settings(s).unwrap();
    let h = finished(&e, 60).await;
    assert_eq!((h.status.as_str(), h.error.as_deref()), ("completed", None));
    assert!(read(&dir, "a.mkv") == data);
    assert_eq!(second.bodies.load(SeqCst), 10);
}

/// De ocho conexiones, tres se quedan esperando al abrirse. Las otras cinco siguen a lo suyo.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stuck_connections_do_not_stop_the_rest() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let data = noise(24_000_000);
    let post = Post::new(&[("a.mkv".into(), data.clone())], PART);
    srv.publish(&post);
    srv.answers.store(5, SeqCst);
    srv.delay_ms.store(150, SeqCst);
    let e = engine(&dir, vec![ServerConfig { connections: 8, pipelining: 1, ..cfg }], |_| {});
    add(&e, &post.nzb, |_| {});
    // 600 artículos de 5 en 5 cada 150 ms son 18 s; con la parada de antes, más de un minuto.
    let mut pauses = 0;
    let mut last = 0;
    while e.history().is_empty() {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let now = srv.bodies.load(SeqCst);
        pauses += (now == last && e.history().is_empty()) as u32;
        last = now;
        assert!(pauses < 3, "parada con {} artículos", now);
    }
    assert_eq!(e.history()[0].status, "completed");
    assert!(read(&dir, "a.mkv") == data);
}

/// La posición que trae un artículo no puede estar en cualquier sitio.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_absurd_position_only_costs_that_article() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let data = noise(2_000_000);
    let post = Post::new(&[("a.mkv".into(), data.clone())], PART);
    srv.publish(&post);
    let id = post.data_ids[10].clone();
    let body = String::from_utf8_lossy(&post.articles[&id][..200]).to_string();
    let at = body.find("begin=400001").unwrap();
    let mut bad = post.articles[&id].to_vec();
    bad.splice(at + 6..at + 12, *b"9223372036854775000");
    srv.articles.lock().unwrap().insert(id, Arc::from(bad));
    let e = engine(&dir, vec![cfg], |_| {});
    add(&e, &post.nzb, |_| {});
    // Un artículo perdido, no una descarga en pausa que falla cada vez que se reanuda.
    let h = finished(&e, 20).await;
    assert_eq!((h.status.as_str(), h.can_retry_extract), ("failed", true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_low_speed_limit_is_respected() {
    let l = nebula_core::engine::RateLimiter::default();
    l.set(1_000_000);
    let l = Arc::new(l);
    // 40 conexiones que reciben de golpe 100 KB cada una: son 4 s, y nadie se salta la cola.
    let start = Instant::now();
    let all: Vec<_> = (0..40).map(|_| tokio::spawn({ let l = l.clone(); async move { l.acquire(100_000).await } })).collect();
    for t in all {
        t.await.unwrap();
    }
    let secs = start.elapsed().as_secs_f64();
    assert!((3.0..5.5).contains(&secs), "{} s", secs);
    // Con mucha deuda, cambiar el límite suelta a los que esperan.
    let slow = tokio::spawn({ let l = l.clone(); async move { l.acquire(1_000_000_000).await } });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!slow.is_finished());
    l.set(0);
    tokio::time::timeout(Duration::from_secs(2), slow).await.unwrap().unwrap();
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
