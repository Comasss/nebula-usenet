// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! `nebula get` de verdad, el ejecutable, contra un servidor NNTP simulado: cómo termina y qué deja.
#[path = "../../nebula-core/tests/common/mod.rs"]
mod common;

use common::*;
use serde_json::Value;
use std::process::{Child, Command, Output, Stdio};

/// La orden, sin ver los ajustes ni los programas de esta máquina.
fn get(dir: &Dir, cfg: &ServerConfig, more: &[&str]) -> Command {
    let home = dir.sub("casa");
    let mut c = Command::new(env!("CARGO_BIN_EXE_nebula-cli"));
    c.arg("get").arg(dir.0.join("prueba.nzb")).arg("-o").arg(dir.0.join("bajadas"));
    c.args(["--json", "--server", &format!("nntp://ana@127.0.0.1:{}?conns=2&name=a", cfg.port)]).args(more);
    c.env("HOME", &home).env("XDG_CONFIG_HOME", &home).env("XDG_DATA_HOME", &home).env("NEBULA_DATA_DIR", &home).env("PATH", &home);
    c.env("NEBULA_SERVER_PASSWORD", "secreta");
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    c
}

async fn end(child: Child) -> (i32, Value, String) {
    let out: Output = tokio::task::spawn_blocking(move || child.wait_with_output()).await.unwrap().unwrap();
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    (out.status.code().unwrap_or(-1), serde_json::from_slice(&out.stdout).unwrap_or(Value::Null), err)
}

async fn run(mut c: Command) -> (i32, Value, String) {
    end(c.spawn().unwrap()).await
}

fn publish(dir: &Dir, srv: &Server, files: &[(String, Vec<u8>)]) -> Post {
    let post = Post::new(files, PART);
    srv.publish(&post);
    std::fs::write(dir.0.join("prueba.nzb"), &post.nzb).unwrap();
    post
}

/// Ni la carpeta de datos ni restos de la temporal.
fn clean(dir: &Dir) -> bool {
    std::fs::read_dir(dir.0.join("bajadas")).unwrap().flatten().all(|f| !f.file_name().to_string_lossy().starts_with(['.', '_']))
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn goes_on_where_it_stopped() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let data = noise(4_000_000);
    publish(&dir, &srv, &[("a.bin".into(), data.clone())]);
    srv.delay_ms.store(30, SeqCst);
    let child = get(&dir, &cfg, &[]).spawn().unwrap();
    until("algo descargado", 20, || srv.bodies.load(SeqCst) >= 30).await;
    // Como hace un contenedor al pararse.
    assert!(Command::new("kill").arg(child.id().to_string()).status().unwrap().success());
    let (code, json, _) = end(child).await;
    assert_eq!((code, json["status"].as_str(), json["resumable"].as_bool()), (143, Some("interrupted"), Some(true)));
    let asked = srv.bodies.load(SeqCst);
    assert!(asked < 90 && !clean(&dir));

    srv.delay_ms.store(0, SeqCst);
    let (code, json, err) = run(get(&dir, &cfg, &[])).await;
    assert_eq!((code, json["status"].as_str()), (0, Some("completed")), "{err}");
    assert!(read(&dir, "a.bin") == data);
    // Lo que ya estaba no se vuelve a pedir, salvo lo que iba de camino.
    let again = srv.bodies.load(SeqCst) - 100;
    assert!(again <= 12, "{again} artículos repetidos");
    assert!(clean(&dir), "{:?}", dir.downloads());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn does_not_wait_forever() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let data = noise(400_000);
    publish(&dir, &srv, &[("a.bin".into(), data.clone())]);
    srv.down.store(true, SeqCst);
    let (code, json, err) = run(get(&dir, &cfg, &["--timeout", "3"])).await;
    assert_eq!((code, json["resumable"].as_bool()), (3, Some(true)), "{err}");
    // Cuando vuelve el servidor, la misma orden termina el trabajo.
    srv.down.store(false, SeqCst);
    let (code, _, err) = run(get(&dir, &cfg, &["--timeout", "20"])).await;
    assert_eq!(code, 0, "{err}");
    assert!(read(&dir, "a.bin") == data && clean(&dir));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_password() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    publish(&dir, &srv, &[("a.bin".into(), noise(400_000))]);
    let t = Instant::now();
    let mut c = get(&dir, &cfg, &[]);
    c.env("NEBULA_SERVER_PASSWORD", "otra");
    let (code, json, err) = run(c).await;
    assert_eq!(code, 3, "{err}");
    assert!(json["error"].as_str().is_some_and(|e| e.starts_with("a: ")), "{json}");
    assert!(t.elapsed() < Duration::from_secs(60));
    // Sin contraseña y sin nadie que la escriba, se dice antes de empezar.
    let mut c = get(&dir, &cfg, &[]);
    c.env_remove("NEBULA_SERVER_PASSWORD");
    let (code, _, err) = run(c).await;
    assert!(code == 2 && err.contains("NEBULA_SERVER_PASSWORD"), "{code}: {err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incomplete_without_repairing() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let volumes: Vec<(String, Vec<u8>)> = (1..=4).map(|n| (format!("cosa.part{n}.rar"), noise(200_000 + n))).collect();
    let post = publish(&dir, &srv, &volumes);
    srv.missing.lock().unwrap().insert(post.data_ids[2].clone());
    let (code, json, err) = run(get(&dir, &cfg, &["--no-pp"])).await;
    // Los archivos se entregan, para repararlos con otra cosa, pero el código dice que falta algo.
    assert_eq!((code, json["status"].as_str(), json["missingArticles"].as_u64()), (3, Some("completed"), Some(1)), "{err}");
    assert_eq!(files(Path::new(json["path"].as_str().unwrap())).len(), 4);
    assert!(clean(&dir), "{:?}", dir.downloads());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn says_what_is_missing_before_downloading() {
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    publish(&dir, &srv, &[("cosa.rar".into(), noise(200_000)), ("cosa.par2".into(), noise(2_000)), ("cosa.vol0+1.par2".into(), noise(20_000))]);
    let (code, _, err) = run(get(&dir, &cfg, &[])).await;
    assert!(code == 1 && err.contains("--no-pp"), "{code}: {err}");
    assert_eq!(srv.bodies.load(SeqCst), 0);
    assert!(!dir.0.join("bajadas").exists() || clean(&dir));
}
