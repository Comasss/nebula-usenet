// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Los ajustes se cambian desde varios sitios a la vez (la app, el navegador, el móvil, el propio
//! motor): nadie pisa lo que no ha tocado y todos se enteran.
use nebula_core::bus::{self, Event};
use nebula_core::config::{AppPaths, ServerConfig, Settings};
use nebula_core::engine::Engine;
use nebula_core::store::Stored;
use nebula_core::Headless;
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::sync::Arc;

fn engine() -> (Arc<Engine>, AppPaths, PathBuf) {
    let dir = std::env::temp_dir().join(format!("nebula-settings-{}", nebula_core::util::new_id()));
    let paths = AppPaths::with(dir.clone(), dir.join("tools"));
    let mut s = Settings { download_dir: dir.join("dl").to_string_lossy().into(), ..Default::default() };
    s.servers.push(ServerConfig { id: "a".into(), host: "news.example".into(), password: "secreta".into(), enabled: false, ..Default::default() });
    (Engine::new(Arc::new(Headless), paths.clone(), s), paths, dir)
}

fn patch(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

fn saved(paths: &AppPaths) -> Settings {
    match Settings::load(paths) {
        Stored::Ok(s) => s,
        other => panic!("{:?}", other),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn simultaneous_changes_do_not_overwrite_each_other() {
    let (e, paths, dir) = engine();
    let change = |name: &'static str| {
        let e = e.clone();
        std::thread::spawn(move || {
            for n in 1..=25 {
                e.patch_settings(patch(json!({ name: n }))).unwrap();
            }
        })
    };
    let running = [change("historyLimit"), change("searchLimit"), change("maxRetries")];
    for n in 1..=25 {
        e.set_speed_limit(n * 100).unwrap();
    }
    for t in running {
        t.join().unwrap();
    }
    for s in [e.settings.read().clone(), saved(&paths)] {
        assert_eq!((s.history_limit, s.search_limit, s.max_retries, s.speed_limit_kbps), (25, 25, 25, 2500));
        assert_eq!(s.servers[0].password, "secreta");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_reaches_every_window_and_a_bad_one_changes_nothing() {
    let (e, paths, dir) = engine();
    let mut events = bus::subscribe();
    let s = e.patch_settings(patch(json!({ "accent": "ocean", "servers": [] }))).unwrap();
    assert_eq!((s.accent.as_str(), s.servers.len()), ("ocean", 0));
    let mut seen = false;
    while let Ok(ev) = events.try_recv() {
        seen |= matches!(ev, Event::Settings(s) if s.accent == "ocean" && s.servers.is_empty());
    }
    assert!(seen);
    let before = serde_json::to_value(&*e.settings.read()).unwrap();
    for bad in [json!({ "accent": "x", "noExiste": 1 }), json!({ "accent": "x", "apiPort": "ochenta" }), json!({ "servers": [{ "id": "b", "enabled": true }] })] {
        assert!(e.patch_settings(patch(bad.clone())).is_err(), "{}", bad);
        assert_eq!(serde_json::to_value(&*e.settings.read()).unwrap(), before);
    }
    assert_eq!(saved(&paths).accent, "ocean");
    let _ = std::fs::remove_dir_all(dir);
}
