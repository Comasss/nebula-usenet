// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Lo que pasa con una descarga cuando algo falta, llega mal o se corta: que se repare lo que se pueda
//! reparar, que lo dañado no salga como completado y que nunca se pierda ni se sustituya un archivo.
mod common;

use common::*;

/// Deja en `src` los archivos con sus PAR2 (30 % de recuperación) y los publica.
fn with_par2(src: &Path, name: &str, data: &[u8]) {
    std::fs::write(src.join(name), data).unwrap();
    let base = name.rsplit_once('.').unwrap().0;
    run(src, "par2", &["c", "-q", "-r30", "-s40000", &format!("{}.par2", base), name]);
}

fn lose(srv: &Server, post: &Post, name: &str, from: usize, n: usize) {
    let ids: Vec<String> = post.data_ids.iter().filter(|i| i.starts_with(name)).skip(from).take(n).cloned().collect();
    assert_eq!(ids.len(), n);
    srv.missing.lock().unwrap().extend(ids);
}

/// El recorrido entero: faltan artículos, se repara con par2, se extrae y se limpia.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repairs_and_extracts() {
    let Some(zip) = tools() else { return };
    let dir = Dir::new();
    let src = dir.sub("origen");
    let movie = noise(3_000_000);
    std::fs::write(src.join("Peli.mkv"), &movie).unwrap();
    run(&src, zip, &["a", "-mx0", "-v1000000b", "-pclave", "Peli.7z", "Peli.mkv"]);
    std::fs::remove_file(src.join("Peli.mkv")).unwrap();
    run(&src, "par2", &["c", "-q", "-r30", "-s40000", "Peli.par2", "Peli.7z.001", "Peli.7z.002", "Peli.7z.003", "Peli.7z.004"]);
    let post = Post::from_dir(&src, PART).unwrap();
    let (srv, cfg) = server("a").await;
    srv.publish(&post);
    *srv.missing.lock().unwrap() = post.pick(5);
    let e = engine(&dir, vec![cfg], |_| {});
    add(&e, &post.nzb, |r| r.password = Some("clave".into()));
    let h = finished(&e, 120).await;
    assert_eq!((h.status.as_str(), h.error.as_deref()), ("completed", None));
    assert!(read(&dir, "Peli.mkv") == movie);
    // Solo queda la película: ni comprimidos, ni PAR2, ni carpetas temporales.
    assert_eq!(dir.downloads(), ["Prueba/Peli.mkv"]);
    assert!(!dir.0.join("bajadas/_incompleto").exists());
    assert_eq!((h.dest.as_str(), h.output.as_deref()), (dir.0.join("bajadas").join("Prueba").to_str().unwrap(), Some(h.dest.as_str())));
}

/// Un NZB con un juego PAR2 por capítulo: se comprueban todos, no solo el primero.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_par2_set_is_checked() {
    if tools().is_none() {
        return;
    }
    let dir = Dir::new();
    let src = dir.sub("origen");
    let episodes: Vec<(String, Vec<u8>)> = (1..=3).map(|i| (format!("Serie.S01E0{}.mkv", i), noise(2_000_000 + i))).collect();
    for (name, data) in &episodes {
        with_par2(&src, name, data);
    }
    let post = Post::from_dir(&src, PART).unwrap();
    let (srv, cfg) = server("a").await;
    srv.publish(&post);
    lose(&srv, &post, "Serie.S01E02", 5, 3);
    lose(&srv, &post, "Serie.S01E03", 0, 2);
    let e = engine(&dir, vec![cfg], |_| {});
    add(&e, &post.nzb, |_| {});
    let h = finished(&e, 60).await;
    assert_eq!((h.status.as_str(), h.error.as_deref(), h.warning.as_deref()), ("completed", None, None));
    for (name, data) in &episodes {
        assert!(read(&dir, name) == *data, "{}", name);
    }
    assert_eq!(dir.downloads().len(), 3);
}

/// Con un nombre aleatorio para cada archivo, también los PAR2: los volúmenes se usan igual, y del vídeo
/// dañado no queda una segunda copia con el nombre raro.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repairs_with_random_names() {
    if tools().is_none() {
        return;
    }
    let dir = Dir::new();
    let src = dir.sub("origen");
    let data = noise(12_000_000);
    std::fs::write(src.join("Peli.mkv"), &data).unwrap();
    run(&src, "par2", &["c", "-q", "-r30", "-n1", "-s40000", "Peli.par2", "Peli.mkv"]);
    let vol = files(&src).into_iter().find(|f| f.contains(".vol")).unwrap();
    for (from, to) in [("Peli.mkv", "5b1c9e0f7a5b1c9e0f7a5b1c9e0f7a.mkv"), ("Peli.par2", "0a77d1c2e4.par2"), (&vol, "c93f20b8aa.par2")] {
        std::fs::rename(src.join(from), src.join(to)).unwrap();
    }
    let post = Post::from_dir(&src, PART).unwrap();
    let (srv, cfg) = server("a").await;
    srv.publish(&post);
    // El primero incluido: sin él no se puede saber a qué archivo corresponde hasta que par2 lo mira.
    lose(&srv, &post, "5b1c", 0, 3);
    lose(&srv, &post, "5b1c", 50, 4);
    let e = engine(&dir, vec![cfg], |_| {});
    add(&e, &post.nzb, |_| {});
    let h = finished(&e, 90).await;
    assert_eq!((h.status.as_str(), h.error.as_deref(), h.warning.as_deref()), ("completed", None, None));
    assert_eq!(dir.downloads(), ["Prueba/Peli.mkv"]);
    assert!(read(&dir, "Peli.mkv") == data);
}

/// Se pierde el índice PAR2 entero: sirve cualquier volumen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_par2_index_is_replaced_by_a_volume() {
    if tools().is_none() {
        return;
    }
    let dir = Dir::new();
    let src = dir.sub("origen");
    let data = noise(4_000_000);
    with_par2(&src, "Peli.mkv", &data);
    let post = Post::from_dir(&src, PART).unwrap();
    let (srv, cfg) = server("a").await;
    srv.publish(&post);
    lose(&srv, &post, "Peli.mkv", 50, 3);
    srv.missing.lock().unwrap().extend(post.articles.keys().filter(|k| k.starts_with("Peli.par2.")).cloned());
    let e = engine(&dir, vec![cfg], |_| {});
    add(&e, &post.nzb, |_| {});
    let h = finished(&e, 60).await;
    assert_eq!((h.status.as_str(), h.error.as_deref()), ("completed", None));
    assert!(read(&dir, "Peli.mkv") == data);
}

/// Sin PAR2, un hueco es un archivo dañado: ni «completado» para el usuario ni para Sonarr. Lo bajado se
/// conserva y se puede pedir igualmente.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_damaged_file_is_not_completed() {
    for corrupt in [false, true] {
        let dir = Dir::new();
        let (srv, cfg) = server("a").await;
        let data = noise(4_000_000);
        let post = Post::new(&[("Peli.2026.mkv".into(), data.clone()), ("Peli.2026.nfo".into(), noise(3_000))], PART);
        srv.publish(&post);
        let bad = post.data_ids[40].clone();
        if corrupt {
            srv.corrupt.lock().unwrap().insert(bad);
        } else {
            srv.missing.lock().unwrap().insert(bad);
        }
        let e = engine(&dir, vec![cfg], |s| {
            s.api_key = "k".into();
            s.api_enabled = true;
        });
        add(&e, &post.nzb, |_| {});
        let h = finished(&e, 60).await;
        assert_eq!((h.status.as_str(), h.failed_stage.as_deref(), h.can_retry_extract), ("failed", Some("download"), true));
        assert!(h.error.as_deref().unwrap().contains("Peli.2026.mkv"), "{:?}", h.error);
        let r = nebula_core::api::handle_http(&e, "GET", "/api", "mode=history&apikey=k&output=json", vec![], &[], "127.0.0.1".parse().unwrap()).await;
        let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(v["history"]["slots"][0]["status"], "Failed");
        // En el destino no aparece nada hasta que el usuario lo pide.
        assert!(dir.downloads().iter().all(|f| f.starts_with("_incompleto/")), "{:?}", dir.downloads());
        e.retry_extract(&h.id, None).unwrap();
        until("la entrega", 20, || e.history().first().is_some_and(|x| x.id != h.id)).await;
        let h = e.history()[0].clone();
        assert_eq!(h.status, "completed");
        assert!(h.warning.is_some());
        assert_eq!(dir.downloads(), ["Prueba/Peli.2026.mkv", "Prueba/Peli.2026.nfo"]);
        let got = read(&dir, "Peli.2026.mkv");
        assert!(got.len() == data.len() && got != data);
    }
}

/// Que falte el .nfo no estropea la película.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_text_file_is_only_a_warning() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let data = noise(2_000_000);
    let post = Post::new(&[("Peli.mkv".into(), data.clone()), ("Peli.nfo".into(), noise(3_000))], PART);
    srv.publish(&post);
    lose(&srv, &post, "Peli.nfo", 0, 1);
    let e = engine(&dir, vec![cfg], |_| {});
    add(&e, &post.nzb, |_| {});
    let h = finished(&e, 30).await;
    assert_eq!(h.status, "completed");
    assert!(h.warning.is_some());
    assert!(read(&dir, "Peli.mkv") == data);
}

/// Sin PAR2 y con mucho perdido, no se sigue bajando.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn too_much_lost_without_par2_stops_early() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let post = Post::new(&[("Peli.mkv".into(), noise(8_000_000))], PART);
    srv.publish(&post);
    lose(&srv, &post, "Peli.mkv", 10, 60);
    srv.delay_ms.store(20, SeqCst);
    let e = engine(&dir, vec![cfg], |_| {});
    add(&e, &post.nzb, |_| {});
    let h = finished(&e, 30).await;
    assert_eq!((h.status.as_str(), h.can_retry_extract), ("failed", false));
    assert!(srv.bodies.load(SeqCst) < 60, "{} artículos", srv.bodies.load(SeqCst));
}

/// Dos descargas con el mismo nombre no se pisan, ni en el destino ni mientras se bajan.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_same_name_twice() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let (one, two) = (noise(3_000_000), noise(3_100_000));
    let (p1, p2) = (Post::new(&[("video.mkv".into(), one.clone())], PART), Post::new(&[("video.mkv".into(), two.clone())], PART));
    srv.publish(&p1);
    srv.publish(&p2);
    srv.delay_ms.store(20, SeqCst);
    let e = engine(&dir, vec![cfg], |_| {});
    add(&e, &p1.nzb, |_| {});
    let second = add(&e, &p2.nzb, |_| {});
    let folders: Vec<PathBuf> = e.st.lock().jobs.iter().map(|j| j.work_dir.clone()).collect();
    assert_ne!(folders[0], folders[1]);
    until("las dos", 60, || e.history().len() == 2).await;
    assert!(e.history().iter().all(|h| h.status == "completed"));
    assert_eq!(dir.downloads(), ["Prueba/video.mkv", "Prueba (2)/video.mkv"]);
    let of = |h: &HistoryEntry| std::fs::read(Path::new(&h.dest).join("video.mkv")).unwrap();
    for h in e.history() {
        assert!(of(&h) == if h.id == second { two.clone() } else { one.clone() });
    }
}

/// Sin subcarpeta, lo que el usuario ya tenía con ese nombre se queda como está; y a Sonarr se le da el
/// archivo, nunca la carpeta compartida, que la borraría entera al importar.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_folder_is_never_overwritten_nor_handed_to_sonarr() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let data = noise(500_000);
    let post = Post::new(&[("video.mkv".into(), data.clone())], PART);
    srv.publish(&post);
    let mine = dir.sub("mias");
    std::fs::write(mine.join("video.mkv"), b"un archivo mio").unwrap();
    let e = engine(&dir, vec![cfg], |s| {
        s.api_key = "k".into();
        s.api_enabled = true;
        s.create_job_folder = false;
    });
    add(&e, &post.nzb, |r| r.dest_dir = mine.to_string_lossy().into());
    let h = finished(&e, 30).await;
    assert_eq!(h.status, "completed");
    assert_eq!(files(&mine), ["video (2).mkv", "video.mkv"]);
    assert_eq!(std::fs::read(mine.join("video.mkv")).unwrap(), b"un archivo mio");
    assert!(std::fs::read(mine.join("video (2).mkv")).unwrap() == data);
    let r = nebula_core::api::handle_http(&e, "GET", "/api", "mode=history&apikey=k", vec![], &[], "127.0.0.1".parse().unwrap()).await;
    let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(v["history"]["slots"][0]["storage"], mine.join("video (2).mkv").to_str().unwrap());
}

/// Un comprimido dentro de otro: se extrae hasta que sale el vídeo.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_archive_inside_an_archive() {
    let Some(zip) = tools() else { return };
    let dir = Dir::new();
    let src = dir.sub("origen");
    let movie = noise(600_000);
    std::fs::write(src.join("Peli.mkv"), &movie).unwrap();
    std::fs::write(src.join("leeme.nfo"), b"texto").unwrap();
    run(&src, zip, &["a", "-mx0", "-v200000b", "dentro.7z", "Peli.mkv"]);
    run(&src, zip, &["a", "-mx0", "fuera.zip", "dentro.7z.001", "dentro.7z.002", "dentro.7z.003", "dentro.7z.004", "leeme.nfo"]);
    // Aquí el comprimido de dentro va junto a otra cosa: es parte de un programa y no se toca.
    std::fs::write(src.join("programa.bin"), noise(500_000)).unwrap();
    run(&src, zip, &["a", "-mx0", "soft.zip", "programa.bin", "dentro.7z.001"]);
    for (post, want) in [("fuera.zip", vec!["Prueba/Peli.mkv", "Prueba/leeme.nfo"]), ("soft.zip", vec!["Prueba/dentro.7z.001", "Prueba/programa.bin"])] {
        let post = Post::new(&[(post.to_string(), std::fs::read(src.join(post)).unwrap())], PART);
        let (srv, cfg) = server("a").await;
        srv.publish(&post);
        let e = engine(&dir, vec![cfg], |_| {});
        add(&e, &post.nzb, |_| {});
        let h = finished(&e, 60).await;
        assert_eq!((h.status.as_str(), h.warning.as_deref()), ("completed", None));
        assert_eq!(dir.downloads(), want);
        let _ = std::fs::remove_dir_all(dir.0.join("bajadas"));
        let _ = std::fs::remove_dir_all(dir.0.join("datos"));
    }
}

/// Falta un trozo de en medio de un archivo partido en .001, .002…: 7-Zip lo da por bueno. Y si la
/// extracción falla, en el destino no quedan archivos cortados.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_extraction_leaves_the_destination_clean() {
    let Some(zip) = tools() else { return };
    let dir = Dir::new();
    let src = dir.sub("origen");
    let movie = noise(3_000_000);
    std::fs::write(src.join("Peli.mkv"), &movie).unwrap();
    run(&src, zip, &["a", "-mx0", "Peli.zip", "Peli.mkv"]);
    let part = |i: usize| (format!("Peli.mkv.00{}", i + 1), movie[i * 1_000_000..(i + 1) * 1_000_000].to_vec());
    let mut broken = std::fs::read(src.join("Peli.zip")).unwrap();
    broken[1_500_000] ^= 0xFF;
    for (post, count) in [(vec![part(0), part(2)], 2), (vec![("Peli.zip".to_string(), broken)], 1)] {
        let post = Post::new(&post, PART);
        let (srv, cfg) = server("a").await;
        srv.publish(&post);
        let e = engine(&dir, vec![cfg], |_| {});
        add(&e, &post.nzb, |_| {});
        let h = finished(&e, 60).await;
        assert_eq!((h.status.as_str(), h.failed_stage.as_deref(), h.bad_data), ("failed", Some("extract"), true));
        // Solo lo descargado, en su carpeta temporal.
        let left = dir.downloads();
        assert!(left.len() == count && left.iter().all(|f| f.starts_with("_incompleto/Prueba.") && !f.contains(".out/")), "{:?}", left);
        // Al borrar la entrada con sus archivos no queda nada.
        e.remove_history(&h.id, true);
        until("el borrado", 10, || dir.downloads().is_empty() && !dir.0.join("bajadas/_incompleto").exists()).await;
        let _ = std::fs::remove_dir_all(dir.0.join("datos"));
    }
}

/// Reintentar solo pide lo que faltaba.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retrying_only_asks_for_what_was_missing() {
    if tools().is_none() {
        return;
    }
    let dir = Dir::new();
    let src = dir.sub("origen");
    let data = noise(4_000_000);
    std::fs::write(src.join("Peli.mkv"), &data).unwrap();
    run(&src, "par2", &["c", "-q", "-r1", "-s40000", "Peli.par2", "Peli.mkv"]);
    let post = Post::from_dir(&src, PART).unwrap();
    let (srv, cfg) = server("a").await;
    srv.publish(&post);
    lose(&srv, &post, "Peli.mkv", 50, 6);
    let e = engine(&dir, vec![cfg.clone()], |s| s.abort_hopeless = false);
    add(&e, &post.nzb, |_| {});
    let h = finished(&e, 60).await;
    assert_eq!((h.status.as_str(), h.failed_stage.as_deref()), ("failed", Some("verify")));
    // También después de cerrar y volver a abrir.
    e.shutdown();
    let e = engine(&dir, vec![cfg], |s| s.abort_hopeless = false);
    let before = srv.bodies.load(SeqCst);
    srv.missing.lock().unwrap().clear();
    e.retry_history(&h.id).unwrap();
    until("el reintento", 60, || e.history().first().is_some_and(|x| x.id != h.id)).await;
    let h = e.history()[0].clone();
    assert_eq!((h.status.as_str(), h.error.as_deref()), ("completed", None));
    assert!(read(&dir, "Peli.mkv") == data);
    assert_eq!(srv.bodies.load(SeqCst) - before, 6);
    assert_eq!(dir.downloads(), ["Prueba/Peli.mkv"]);
}

/// Sin par2 instalado no se pierde lo bajado: al ponerlo, reintentar no descarga nada.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_program_does_not_cost_the_download() {
    if tools().is_none() {
        return;
    }
    let dir = Dir::new();
    let src = dir.sub("origen");
    let data = noise(1_000_000);
    with_par2(&src, "Peli.mkv", &data);
    let post = Post::from_dir(&src, PART).unwrap();
    let (srv, cfg) = server("a").await;
    srv.publish(&post);
    let e = engine(&dir, vec![cfg], |s| s.par2_path = "/no/existe/par2".into());
    add(&e, &post.nzb, |_| {});
    let h = finished(&e, 30).await;
    assert_eq!((h.status.as_str(), h.failed_stage.as_deref()), ("failed", Some("verify")));
    let before = srv.bodies.load(SeqCst);
    let mut s = e.settings.read().clone();
    s.par2_path = String::new();
    e.apply_settings(s).unwrap();
    e.retry_history(&h.id).unwrap();
    until("el reintento", 30, || e.history().first().is_some_and(|x| x.id != h.id)).await;
    assert_eq!(e.history()[0].status, "completed");
    assert_eq!(srv.bodies.load(SeqCst), before);
    assert!(read(&dir, "Peli.mkv") == data);
}

/// Un par2 que falla al reparar no deja pasar por bueno lo que él mismo ha visto dañado, aunque hayan llegado
/// todos los artículos. Y si lo que pasa es que no cabe, no es culpa de la publicación.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_repair_is_not_completed() {
    use std::os::unix::fs::PermissionsExt;
    if tools().is_none() {
        return;
    }
    for (script, full) in [("exit 5", false), ("echo 'Could not write 9 bytes to Peli.mkv at offset 0: No space left on device' >&2; exit 6", true)] {
        let dir = Dir::new();
        let src = dir.sub("origen");
        with_par2(&src, "Peli.mkv", &noise(1_000_000));
        // Ya estaba dañado al publicarlo: cada artículo llega bien.
        let mut bad = std::fs::read(src.join("Peli.mkv")).unwrap();
        bad[500_000..500_100].fill(0);
        std::fs::write(src.join("Peli.mkv"), &bad).unwrap();
        let post = Post::from_dir(&src, PART).unwrap();
        let (srv, cfg) = server("a").await;
        srv.publish(&post);
        let fake = dir.0.join("par2-falso");
        std::fs::write(&fake, format!("#!/bin/sh\nif [ \"$1\" = r ]; then echo 'Target: \"Peli.mkv\" - damaged. Found 24 of 25 data blocks.'; {}; fi\nexec par2 \"$@\"\n", script)).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let e = engine(&dir, vec![cfg], |s| s.par2_path = fake.to_string_lossy().into());
        add(&e, &post.nzb, |_| {});
        let h = finished(&e, 30).await;
        assert_eq!((h.status.as_str(), h.failed_stage.as_deref(), h.can_retry_extract, h.disk_full), ("failed", Some("repair"), true, full), "{:?}", h.error);
        assert!(!full || h.error.as_deref().unwrap().contains("976.6 KB"), "{:?}", h.error);
        // Con un par2 que funciona, sin bajar nada más.
        let before = srv.bodies.load(SeqCst);
        let mut s = e.settings.read().clone();
        s.par2_path = String::new();
        e.apply_settings(s).unwrap();
        e.retry_history(&h.id).unwrap();
        until("el reintento", 30, || e.history().first().is_some_and(|x| x.id != h.id)).await;
        assert_eq!((e.history()[0].status.as_str(), srv.bodies.load(SeqCst)), ("completed", before));
        assert!(read(&dir, "Peli.mkv") == noise(1_000_000));
    }
}

/// Se vacía la carpeta temporal con Nebula cerrado: se vuelve a bajar, no se rellena con ceros.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_emptied_temporary_folder_is_downloaded_again() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let (one, two) = (noise(1_000_000), noise(4_000_000));
    let post = Post::new(&[("a.mkv".into(), one.clone()), ("b.mkv".into(), two.clone())], PART);
    srv.publish(&post);
    srv.delay_ms.store(30, SeqCst);
    let e = engine(&dir, vec![cfg.clone()], |_| {});
    add(&e, &post.nzb, |_| {});
    // El primer archivo, entero; el segundo, a medias.
    until("la mitad", 20, || srv.bodies.load(SeqCst) > 75).await;
    close(&e, &srv).await;
    std::fs::remove_dir_all(dir.0.join("bajadas/_incompleto")).unwrap();
    let e = engine(&dir, vec![cfg], |_| {});
    let h = finished(&e, 40).await;
    assert_eq!((h.status.as_str(), h.error.as_deref(), h.warning.as_deref()), ("completed", None, None));
    assert!(read(&dir, "a.mkv") == one && read(&dir, "b.mkv") == two);
}

/// Una entrega que falla (aquí, un archivo donde va la carpeta) se retoma sin bajar ni extraer nada.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delivery_that_fails_is_resumed() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let data = noise(1_000_000);
    let post = Post::new(&[("Peli.mkv".into(), data.clone())], PART);
    srv.publish(&post);
    let e = engine(&dir, vec![cfg.clone()], |s| s.incomplete_dir = dir.0.join("temporal").to_string_lossy().into());
    let id = add(&e, &post.nzb, |r| r.paused = true);
    // La carpeta provisional no se puede crear: hay un archivo con su nombre.
    let obstacle = dir.0.join("bajadas/_incompleto");
    std::fs::write(&obstacle, b"").unwrap();
    e.resume_job(&id);
    let h = finished(&e, 30).await;
    assert_eq!((h.status.as_str(), h.failed_stage.as_deref()), ("failed", Some("move")));
    let before = srv.bodies.load(SeqCst);
    e.shutdown();
    std::fs::remove_file(&obstacle).unwrap();
    let e = engine(&dir, vec![cfg], |s| s.incomplete_dir = dir.0.join("temporal").to_string_lossy().into());
    e.retry_history(&h.id).unwrap();
    until("el reintento", 20, || e.history().first().is_some_and(|x| x.id != h.id)).await;
    assert_eq!(e.history()[0].status, "completed");
    assert_eq!(srv.bodies.load(SeqCst), before);
    assert!(read(&dir, "Peli.mkv") == data);
    assert_eq!((dir.downloads(), files(&dir.0.join("temporal"))), (vec!["Prueba/Peli.mkv".to_string()], vec![]));
}

/// Extraer mientras se descarga da el mismo resultado, también si se cierra Nebula en medio.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extracting_while_downloading() {
    let Some(zip) = tools() else { return };
    let dir = Dir::new();
    let src = dir.sub("origen");
    let (one, two) = (noise(2_000_000), noise(2_500_000));
    std::fs::write(src.join("a.mkv"), &one).unwrap();
    std::fs::write(src.join("b.mkv"), &two).unwrap();
    run(&src, zip, &["a", "-mx0", "-v700000b", "a.7z", "a.mkv"]);
    run(&src, zip, &["a", "-mx0", "b.zip", "b.mkv"]);
    std::fs::remove_file(src.join("a.mkv")).unwrap();
    std::fs::remove_file(src.join("b.mkv")).unwrap();
    let post = Post::from_dir(&src, PART).unwrap();
    for restart in [false, true] {
        let (srv, cfg) = server("a").await;
        srv.publish(&post);
        srv.delay_ms.store(60, SeqCst);
        let mut e = engine(&dir, vec![cfg.clone()], |s| s.direct_unpack = true);
        add(&e, &post.nzb, |_| {});
        until("el primero extraído", 30, || e.st.lock().jobs.first().is_some_and(|j| j.x.unpacked.len() == 1)).await;
        // Todavía no hay nada a la vista en el destino.
        assert!(dir.downloads().iter().all(|f| f.starts_with("_incompleto/")));
        if restart {
            close(&e, &srv).await;
            e = engine(&dir, vec![cfg], |s| s.direct_unpack = true);
        }
        let h = finished(&e, 60).await;
        assert_eq!((h.status.as_str(), h.error.as_deref()), ("completed", None));
        assert!(read(&dir, "a.mkv") == one && read(&dir, "b.mkv") == two);
        assert_eq!(dir.downloads(), ["Prueba/a.mkv", "Prueba/b.mkv"]);
        let _ = std::fs::remove_dir_all(dir.0.join("bajadas"));
        let _ = std::fs::remove_dir_all(dir.0.join("datos"));
    }
}

/// «No deseado: rechazar» se decide antes de que llegue nada al destino.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unwanted_files_never_reach_the_destination() {
    let Some(zip) = tools() else { return };
    let dir = Dir::new();
    let src = dir.sub("origen");
    let deep = dir.sub("origen/uno/dos/tres");
    std::fs::write(deep.join("virus.exe"), b"MZ").unwrap();
    std::fs::write(src.join("Peli.mkv"), noise(300_000)).unwrap();
    run(&src, zip, &["a", "-mx0", "Peli.zip", "uno", "Peli.mkv"]);
    let post = Post::new(&[("Peli.zip".into(), std::fs::read(src.join("Peli.zip")).unwrap())], PART);
    for action in ["fail", "skip"] {
        let (srv, cfg) = server("a").await;
        srv.publish(&post);
        let e = engine(&dir, vec![cfg], |s| s.unwanted_action = action.into());
        add(&e, &post.nzb, |_| {});
        let h = finished(&e, 30).await;
        if action == "fail" {
            assert_eq!(h.status, "failed");
            assert!(dir.downloads().iter().all(|f| f.starts_with("_incompleto/") && f.ends_with(".zip")), "{:?}", dir.downloads());
        } else {
            assert_eq!((h.status.as_str(), h.warning.is_some()), ("completed", true));
            assert_eq!(dir.downloads(), ["Prueba/Peli.mkv"]);
        }
        let _ = std::fs::remove_dir_all(dir.0.join("bajadas"));
        let _ = std::fs::remove_dir_all(dir.0.join("datos"));
    }
}

/// Un trabajo cuyo NZB guardado se ha perdido no desaparece sin más.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_without_its_nzb_ends_in_the_history() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let post = Post::new(&[("a.mkv".into(), noise(500_000))], PART);
    srv.publish(&post);
    let e = engine(&dir, vec![cfg.clone()], |_| {});
    let id = add(&e, &post.nzb, |r| r.paused = true);
    e.shutdown();
    std::fs::remove_file(dir.0.join("datos/nzb").join(format!("{}.nzb", id))).unwrap();
    let e = engine(&dir, vec![cfg], |_| {});
    let h = finished(&e, 5).await;
    assert_eq!((h.name.as_str(), h.status.as_str()), ("Prueba", "failed"));
    assert!(e.st.lock().jobs.is_empty());
}
