// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Servidor NNTP simulado para medir el rendimiento (dev/bench.py).
//!
//! Lee todos los archivos de una carpeta, los parte en artículos yEnc de `--part` bytes, los
//! guarda codificados en memoria y escribe el .nzb. Después los sirve en `--port`, sin límite de
//! velocidad, de forma que el cliente sea el cuello de botella. Con `--delay` simula un servidor
//! lejano: cada respuesta tarda esos milisegundos en llegar.
//!
//! Uso: nntp-bench --src CARPETA --nzb salida.nzb [--port 1119] [--part 768000]
//!                 [--max-conns 100] [--missing 0] [--delay 0] [--user test --password test]
use nntp_bench::{Post, Server};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use tokio::net::TcpListener;

struct Args {
    src: PathBuf,
    nzb: PathBuf,
    port: u16,
    part: usize,
    max_conns: usize,
    missing: usize,
    delay: u64,
    user: String,
    password: String,
}

fn args() -> Args {
    let mut a = Args { src: PathBuf::new(), nzb: PathBuf::new(), port: 1119, part: 768_000, max_conns: 100, missing: 0, delay: 0, user: "test".into(), password: "test".into() };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let v = it.next().unwrap_or_else(|| panic!("falta el valor de {k}"));
        match k.as_str() {
            "--src" => a.src = v.into(),
            "--nzb" => a.nzb = v.into(),
            "--port" => a.port = v.parse().expect("--port"),
            "--part" => a.part = v.parse().expect("--part"),
            "--max-conns" => a.max_conns = v.parse().expect("--max-conns"),
            "--missing" => a.missing = v.parse().expect("--missing"),
            "--delay" => a.delay = v.parse().expect("--delay"),
            "--user" => a.user = v,
            "--password" => a.password = v,
            _ => panic!("opción desconocida: {k}"),
        }
    }
    assert!(!a.src.as_os_str().is_empty() && !a.nzb.as_os_str().is_empty(), "uso: nntp-bench --src CARPETA --nzb salida.nzb");
    a
}

#[tokio::main]
async fn main() {
    let a = args();
    let post = Post::from_dir(&a.src, a.part).expect("--src");
    std::fs::write(&a.nzb, &post.nzb).expect("escribir el NZB");
    let server = Server::new(&a.user, &a.password);
    server.publish(&post);
    *server.missing.lock().unwrap() = post.pick(a.missing);
    server.max_conns.store(a.max_conns, Ordering::SeqCst);
    server.delay_ms.store(a.delay, Ordering::Relaxed);
    let listener = TcpListener::bind(("127.0.0.1", a.port)).await.expect("puerto ocupado");
    // dev/bench.py espera esta línea para empezar.
    println!("READY {} articles on 127.0.0.1:{}", post.articles.len(), a.port);
    drop(post);
    let start = std::time::Instant::now();
    // Milisegundos desde READY y bytes enviados, para que dev/bench.py mida la velocidad por el
    // lado del servidor (con la hora del servidor, que no se retrasa si el script va cargado).
    {
        let server = server.clone();
        tokio::spawn(async move {
            let mut last = 0;
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                let now = server.sent.load(Ordering::Relaxed);
                if now != last {
                    last = now;
                    println!("SENT {} {now}", start.elapsed().as_millis());
                }
            }
        });
    }
    {
        let server = server.clone();
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            eprintln!("{} BODY, {} MB enviados", server.bodies.load(Ordering::Relaxed), server.sent.load(Ordering::Relaxed) / 1_000_000);
            std::process::exit(0);
        });
    }
    server.serve(listener).await;
}
