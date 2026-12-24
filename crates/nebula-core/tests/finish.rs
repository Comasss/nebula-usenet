// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Apagar al vaciarse la cola: cuándo empieza la cuenta atrás, qué la para y qué queda activado.
#![cfg(unix)]
mod common;

use common::*;
use nebula_core::config::FinishAction;
use nebula_core::{finish, Platform};
use std::sync::Mutex;

/// Un equipo que se puede apagar (y apunta cuándo).
#[derive(Default)]
struct Pc(Mutex<Vec<String>>);

impl Platform for Pc {
    fn supports_power(&self) -> bool {
        true
    }
    fn power_action(&self, mode: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(mode.into());
        Ok(())
    }
}

/// Un motor con «apagar, solo esta vez» y un script de `secs` segundos al acabar cada descarga.
async fn start(dir: &Dir, pc: &Arc<Pc>, secs: u32) -> (Arc<Engine>, String) {
    use std::os::unix::fs::PermissionsExt;
    let (srv, cfg) = server("a").await;
    let post = Post::new(&[("Prueba.mkv".into(), noise(50_000))], PART);
    srv.publish(&post);
    let script = dir.0.join("fin.sh");
    std::fs::write(&script, format!("#!/bin/sh\nsleep {secs}\n")).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let paths = AppPaths::with(dir.0.join("datos"), dir.0.join("datos").join("tools"));
    let off = FinishAction { id: "apagar".into(), kind: "power".into(), power: "shutdown".into(), enabled: true, on_complete: false, on_failed: false, on_queue_empty: true, once: true, ..Default::default() };
    let run = FinishAction { id: "script".into(), kind: "script".into(), path: script.to_string_lossy().into(), enabled: true, on_complete: true, timeout_secs: 30, ..Default::default() };
    let settings = Settings { servers: vec![cfg], download_dir: dir.0.join("bajadas").to_string_lossy().into(), finish_actions: vec![run, off], ..Default::default() };
    let e = Engine::new(pc.clone(), paths, settings);
    e.start();
    (e, post.nzb)
}

fn armed(e: &Engine) -> bool {
    finish::armed(&e.settings.read()).is_some()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waits_for_scripts_and_stops_for_new_downloads() {
    let dir = Dir::new();
    let pc = Arc::new(Pc::default());
    let (e, nzb) = start(&dir, &pc, 4).await;
    add(&e, &nzb, |_| {});
    finished(&e, 20).await;
    let status = || finish::power_status(&e.finish);
    until("la espera al script", 5, || status().is_some_and(|c| c.waiting)).await;
    assert_eq!(status().unwrap().remaining, finish::POWER_SECS, "no cuenta mientras el script sigue");
    assert!(armed(&e), "«Solo esta vez» no se gasta hasta apagar");
    until("la cuenta atrás", 10, || status().is_some_and(|c| !c.waiting && c.remaining < finish::POWER_SECS)).await;
    // Llega otra descarga: no se apaga, pero sigue activado para cuando acabe.
    let id = add(&e, &nzb, |r| (r.paused, r.force) = (true, true));
    assert!(status().is_none());
    assert!(armed(&e));
    // Y vuelve a empezar al vaciarse otra vez. Cancelarla a mano sí la gasta.
    e.resume_job(&id);
    until("la segunda cuenta atrás", 20, || status().is_some()).await;
    assert!(finish::cancel_power(&e));
    assert!(!armed(&e));
    assert!(pc.0.lock().unwrap().is_empty());
}

/// La cuenta entera, hasta apagar. Tarda más de un minuto.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn powers_off_at_the_end() {
    let dir = Dir::new();
    let pc = Arc::new(Pc::default());
    let (e, nzb) = start(&dir, &pc, 0).await;
    add(&e, &nzb, |_| {});
    finished(&e, 20).await;
    until("el apagado", 90, || *pc.0.lock().unwrap() == ["shutdown"]).await;
    assert!(!armed(&e));
}
