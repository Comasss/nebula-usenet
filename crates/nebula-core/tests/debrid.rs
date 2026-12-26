// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Descargas por debrid contra un TorBox y un Premiumize simulados que fallan a propósito.
mod common;

use common::*;
use nebula_core::config::DebridConfig;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;
use std::sync::{Mutex, OnceLock};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Req {
    path: String,
    query: HashMap<String, String>,
    range: Option<(usize, usize)>,
    body: Vec<u8>,
}

impl Req {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_default()
    }

    /// Un campo de un formulario, venga como venga.
    fn field(&self, name: &str) -> Option<String> {
        let text = String::from_utf8_lossy(&self.body).to_string();
        if let Some(at) = text.find(&format!("name=\"{name}\"\r\n")) {
            let rest = &text[at..];
            let value = &rest[rest.find("\r\n\r\n")? + 4..];
            return Some(value[..value.find("\r\n--")?].to_string());
        }
        text.split('&').find_map(|p| p.strip_prefix(&format!("{name}="))).map(|v| v.replace('+', " ").replace("%5B", "[").replace("%5D", "]"))
    }
}

struct Resp {
    status: u16,
    headers: String,
    body: Vec<u8>,
}

fn reply(status: u16, v: Value) -> Resp {
    Resp { status, headers: "Content-Type: application/json\r\n".into(), body: v.to_string().into_bytes() }
}

fn tb(data: Value) -> Resp {
    reply(200, json!({ "success": true, "error": null, "detail": "", "data": data }))
}

fn tb_error(status: u16, code: &str, detail: &str) -> Resp {
    reply(status, json!({ "success": false, "error": code, "detail": detail, "data": null }))
}

fn pm(mut v: Value) -> Resp {
    v["status"] = json!("success");
    reply(200, v)
}

fn pm_error(code: &str, message: &str) -> Resp {
    reply(200, json!({ "status": "error", "code": code, "message": message }))
}

type Hook = Box<dyn Fn(&Account, &Req) -> Option<Resp> + Send + Sync>;

/// Una cuenta en los servicios simulados: cada prueba, la suya. `hook` puede contestar otra cosa.
struct Account {
    key: String,
    files: Vec<(&'static str, Vec<u8>)>,
    /// Ids de las descargas que hay en la cuenta, y las carpetas (id, carpeta que la contiene, nombre).
    items: Mutex<Vec<u32>>,
    folders: Mutex<Vec<(String, String, String)>>,
    /// Carpeta en la que ha acabado cada archivo de una transferencia de Premiumize.
    placed: Mutex<String>,
    next: AtomicUsize,
    asked: Mutex<Vec<String>>,
    hook: Hook,
}

static ACCOUNTS: OnceLock<Mutex<HashMap<String, Arc<Account>>>> = OnceLock::new();
static PORT: tokio::sync::OnceCell<u16> = tokio::sync::OnceCell::const_new();

impl Account {
    async fn open(key: &str, files: Vec<(&'static str, Vec<u8>)>, hook: Hook) -> Arc<Self> {
        let port = *PORT.get_or_init(listen).await;
        std::env::set_var("NEBULA_TORBOX_URL", format!("http://127.0.0.1:{port}/tb"));
        std::env::set_var("NEBULA_PREMIUMIZE_URL", format!("http://127.0.0.1:{port}/pm"));
        let a = Arc::new(Account {
            key: key.into(),
            files,
            items: Mutex::default(),
            folders: Mutex::default(),
            placed: Mutex::default(),
            next: AtomicUsize::new(1),
            asked: Mutex::default(),
            hook,
        });
        ACCOUNTS.get_or_init(Mutex::default).lock().unwrap().insert(key.into(), a.clone());
        a
    }

    fn count(&self, what: &str) -> usize {
        self.asked.lock().unwrap().iter().filter(|a| a.starts_with(what)).count()
    }

    fn cfg(&self, kind: &str) -> DebridConfig {
        DebridConfig { id: self.key.clone(), kind: kind.into(), api_key: self.key.clone(), ..Default::default() }
    }

    fn new_item(&self) -> u32 {
        let id = self.next.fetch_add(1, SeqCst) as u32;
        self.items.lock().unwrap().push(id);
        id
    }

    fn answer(&self, r: &Req) -> Resp {
        self.asked.lock().unwrap().push(format!("{} {}", r.path, r.query.get("id").cloned().unwrap_or_default()));
        if let Some(x) = (self.hook)(self, r) {
            return x;
        }
        let has = |id: u32| self.items.lock().unwrap().contains(&id);
        let files: Vec<Value> = self.files.iter().enumerate().map(|(i, (n, d))| json!({ "id": i, "name": format!("Prueba/{n}"), "size": d.len() })).collect();
        let hash = || self.items.lock().unwrap().first().map(|_| "").unwrap_or_default().to_string();
        match r.path.as_str() {
            "/tb/usenet/createusenetdownload" => tb(json!({ "usenetdownload_id": self.new_item(), "hash": hash() })),
            "/tb/usenet/myitem" => {
                let id = r.query["id"].parse().unwrap();
                if !has(id) {
                    return reply(404, json!({ "success": true, "error": null, "detail": "", "data": null }));
                }
                tb(json!({ "id": id, "download_state": "completed", "progress": 1, "download_finished": true, "download_present": true, "files": files }))
            }
            "/tb/usenet/requestdl" => match r.query["usenet_id"].parse().is_ok_and(has) {
                true => tb(json!(format!("http://127.0.0.1:{}/cdn/{}/{}", PORT.get().unwrap(), self.key, r.query["file_id"]))),
                false => tb_error(404, "ITEM_NOT_FOUND", "Not found."),
            },
            "/tb/usenet/mylist" | "/tb/queued/getqueued" => tb_error(404, "ITEM_NOT_FOUND", "No Usenet downloads found for this user."),
            "/tb/usenet/controlusenetdownload" => {
                let id = r.json()["usenet_id"].as_u64().unwrap() as u32;
                self.items.lock().unwrap().retain(|i| *i != id);
                tb(Value::Null)
            }
            "/tb/user/me" => tb(json!({ "plan": 2 })),
            "/pm/folder/create" => {
                let id = format!("f{}", self.next.fetch_add(1, SeqCst));
                self.folders.lock().unwrap().push((id.clone(), r.field("parent_id").unwrap_or_default(), r.field("name").unwrap()));
                pm(json!({ "id": id }))
            }
            "/pm/folder/list" => {
                let id = &r.query["id"];
                let folders = self.folders.lock().unwrap();
                let me = folders.iter().find(|f| f.0 == *id).unwrap();
                let mut content: Vec<Value> = folders.iter().filter(|f| f.1 == *id).map(|f| json!({ "id": f.0, "name": f.2, "type": "folder" })).collect();
                if *self.placed.lock().unwrap() == *id {
                    content.extend(self.files.iter().enumerate().map(|(i, (n, d))| json!({ "id": format!("i{i}"), "name": n, "type": "file", "size": d.len() })));
                }
                pm(json!({ "name": me.2, "folder_id": id, "content": content }))
            }
            "/pm/item/details" => {
                let i: usize = r.query["id"][1..].parse().unwrap();
                let link = format!("http://127.0.0.1:{}/cdn/{}/{}", PORT.get().unwrap(), self.key, i);
                pm(json!({ "id": r.query["id"], "name": self.files[i].0, "size": self.files[i].1.len(), "link": link }))
            }
            "/pm/transfer/delete" | "/pm/item/delete" => pm(json!({})),
            "/pm/folder/delete" => {
                let id = r.field("id").unwrap();
                self.folders.lock().unwrap().retain(|f| f.0 != id);
                pm(json!({}))
            }
            p if p.starts_with("/cdn/") => {
                let data = &self.files[p.rsplit('/').next().unwrap().parse::<usize>().unwrap()].1;
                file(data, r.range, data.len())
            }
            p => panic!("petición no prevista: {p}"),
        }
    }
}

/// Un trozo de un archivo, con el tamaño total que se quiera decir.
fn file(data: &[u8], range: Option<(usize, usize)>, total: usize) -> Resp {
    let (a, b) = range.unwrap_or((0, data.len().max(1) - 1));
    let b = b.min(data.len().max(1) - 1);
    Resp {
        status: if range.is_some() { 206 } else { 200 },
        headers: format!("Content-Type: video/x-matroska\r\nContent-Range: bytes {a}-{b}/{total}\r\n"),
        body: data[a..(b + 1).min(data.len())].to_vec(),
    }
}

/// Atiende a todas las cuentas, en un hilo con su propio runtime: el de cada prueba se cierra con ella.
async fn listen() -> u16 {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap().block_on(async move {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(l.local_addr().unwrap().port()).unwrap();
            loop {
                let Ok((mut s, _)) = l.accept().await else { continue };
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = vec![0u8; 65_536];
                    let (head, len) = loop {
                        let n = s.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&buf[..at]).to_string();
                            let len = header(&head, "content-length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
                            buf.drain(..at + 4);
                            break (head, len);
                        }
                    };
                    while buf.len() < len {
                        let n = s.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    let target = head.split_whitespace().nth(1).unwrap_or("").to_string();
                    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
                    let query: HashMap<String, String> = query.split('&').filter_map(|p| p.split_once('=')).map(|(k, v)| (k.into(), v.into())).collect();
                    let range = header(&head, "range").and_then(|v| {
                        let (a, b) = v.strip_prefix("bytes=")?.split_once('-')?;
                        Some((a.parse().ok()?, b.parse().ok()?))
                    });
                    let key = header(&head, "authorization")
                        .and_then(|v| v.strip_prefix("Bearer ").map(String::from))
                        .or_else(|| query.get("apikey").cloned())
                        .or_else(|| path.strip_prefix("/cdn/").and_then(|p| p.split('/').next()).map(String::from))
                        .unwrap_or_default();
                    let account = ACCOUNTS.get().unwrap().lock().unwrap().get(&key).cloned().expect("cuenta desconocida");
                    let r = account.answer(&Req { path: path.into(), query, range, body: buf });
                    let head = format!("HTTP/1.1 {} X\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n", r.status, r.headers, r.body.len());
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(&r.body).await;
                });
            }
        });
    });
    rx.await.unwrap()
}

fn header(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string()))
}

fn setup(dir: &Dir, a: &Account, kind: &str, tune: impl FnOnce(&mut Settings)) -> Arc<Engine> {
    engine(dir, Vec::new(), |s| {
        s.debrid = vec![a.cfg(kind)];
        s.debrid_delete_after = true;
        tune(s);
    })
}

/// Un NZB cualquiera: el servicio simulado no lo mira.
fn nzb(name: &str) -> String {
    Post::new(&[(format!("{name}.mkv"), noise(1000))], PART).nzb
}

/// Premiumize con un resultado de un solo archivo: `folder_id` es la carpeta donde lo ha dejado, y no hay
/// que borrarla ni con la opción de borrar al terminar.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn premiumize_never_deletes_a_folder_it_did_not_create() {
    let dir = Dir::new();
    let film = noise(300_000);
    // La cuenta manda lo que llega a una carpeta con más cosas y no hace caso de la que se le pide.
    let hook: Hook = Box::new(|a, r| match r.path.as_str() {
        "/pm/transfer/create" => {
            *a.placed.lock().unwrap() = "mias".into();
            Some(pm(json!({ "id": "t1" })))
        }
        "/pm/transfer/list" => Some(pm(json!({ "transfers": [{ "id": "t1", "name": "Prueba.nzb", "status": "finished", "progress": 1.0, "folder_id": "mias", "file_id": "i0" }] }))),
        _ => None,
    });
    let a = Account::open("pm-ajena", vec![("Prueba.mkv", film.clone())], hook).await;
    a.folders.lock().unwrap().push(("mias".into(), String::new(), "Mis películas".into()));
    let e = setup(&dir, &a, "premiumize", |_| {});
    add(&e, &nzb("Prueba"), |_| {});
    let h = finished(&e, 40).await;
    assert_eq!(h.status, "completed", "{:?}", h.error);
    assert_eq!(read(&dir, "Prueba.mkv"), film);
    until("el borrado del archivo", 10, || a.count("/pm/item/delete") == 1).await;
    let left: Vec<String> = a.folders.lock().unwrap().iter().map(|f| f.0.clone()).collect();
    assert_eq!(left, vec!["mias".to_string()], "solo se borra la carpeta creada para la descarga");
}

/// Lo normal: va a una carpeta creada para esa descarga, con su contraseña, y al acabar se borra entera.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn premiumize_uses_its_own_folder_and_the_password() {
    let dir = Dir::new();
    let files = vec![("Prueba.mkv", noise(300_000)), ("Prueba.srt", noise(900))];
    let hook: Hook = Box::new(|a, r| match r.path.as_str() {
        "/pm/transfer/create" => {
            assert_eq!(r.field("password").as_deref(), Some("abretesesamo"));
            // Varios archivos: Premiumize hace dentro una carpeta con el nombre.
            a.folders.lock().unwrap().push(("dentro".into(), r.field("folder_id").unwrap(), "Prueba".into()));
            *a.placed.lock().unwrap() = "dentro".into();
            Some(pm(json!({ "id": "t1" })))
        }
        // El primer intento de preguntar tropieza: no es motivo para rendirse.
        "/pm/transfer/list" if a.count("/pm/transfer/list") == 1 => Some(pm_error("transient_error", "Something went wrong")),
        "/pm/transfer/list" => Some(pm(json!({ "transfers": [{ "id": "t1", "name": "Prueba", "status": "finished", "progress": 1.0, "folder_id": "dentro", "file_id": null }] }))),
        _ => None,
    });
    let a = Account::open("pm-propia", files.clone(), hook).await;
    let e = setup(&dir, &a, "premiumize", |_| {});
    add(&e, &nzb("Prueba"), |r| r.password = Some("abretesesamo".into()));
    let h = finished(&e, 60).await;
    assert_eq!(h.status, "completed", "{:?}", h.error);
    for (name, data) in &files {
        assert_eq!(&read(&dir, name), data);
    }
    until("el borrado de la carpeta", 10, || a.count("/pm/folder/delete") == 1).await;
    assert_eq!(a.count("/pm/item/delete"), 0);
}

/// La descarga desaparece del servicio cuando ya se estaba bajando: se envía otra vez y se sigue con lo que
/// falta, sin volver a pedir lo que ya está en el disco.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_download_that_vanishes_is_sent_again() {
    let dir = Dir::new();
    let files = vec![("a.mkv", noise(300_000)), ("b.mkv", noise(200_000))];
    let hook: Hook = Box::new(|a, r| match r.path.as_str() {
        // En el primer envío, el segundo archivo ya no está cuando le toca.
        "/tb/usenet/requestdl" if r.query["file_id"] == "1" && r.query["usenet_id"] == "1" => {
            a.items.lock().unwrap().clear();
            Some(tb_error(404, "ITEM_NOT_FOUND", "Not found."))
        }
        // Y al preguntar, dice que caducó.
        "/tb/usenet/myitem" if r.query["id"] == "1" && a.items.lock().unwrap().is_empty() => {
            Some(tb(json!({ "id": 1, "download_state": "expired", "download_finished": true, "download_present": false, "files": [] })))
        }
        _ => None,
    });
    let a = Account::open("tb-caduca", files.clone(), hook).await;
    let e = setup(&dir, &a, "torbox", |s| s.debrid_connections = 1);
    add(&e, &nzb("Prueba"), |_| {});
    let h = finished(&e, 60).await;
    assert_eq!(h.status, "completed", "{:?}", h.error);
    for (name, data) in &files {
        assert_eq!(&read(&dir, name), data);
    }
    assert_eq!(a.count("/tb/usenet/createusenetdownload"), 2);
    assert_eq!(a.count("/cdn/tb-caduca/0"), 1, "el primero ya estaba bajado");
}

/// El servidor de archivos manda un trozo que no es, luego una página de error, y dice otro tamaño.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_answers_from_the_file_server_are_not_written() {
    let dir = Dir::new();
    let film = noise(300_000);
    let hook: Hook = Box::new(|a, r| {
        if !r.path.starts_with("/cdn/") {
            return None;
        }
        let data = &a.files[0].1;
        match a.count("/cdn/") {
            1 => Some(Resp { headers: "Content-Range: bytes 5-300004/300000\r\n".into(), ..file(data, r.range, data.len()) }),
            2 => Some(Resp { status: 200, headers: "Content-Type: text/html\r\n".into(), body: b"<html>Link expired</html>".to_vec() }),
            3 => Some(file(data, r.range, 12_345)),
            _ => None,
        }
    });
    let a = Account::open("tb-cdn", vec![("a.mkv", film.clone())], hook).await;
    let e = setup(&dir, &a, "torbox", |s| s.debrid_connections = 1);
    add(&e, &nzb("Prueba"), |_| {});
    let h = finished(&e, 60).await;
    assert_eq!(h.status, "completed", "{:?}", h.error);
    assert_eq!(read(&dir, "a.mkv"), film);
    assert_eq!(a.count("/cdn/"), 4);
}

/// TorBox no admite más de momento: se sube un NZB, no los cinco, y no se insiste cada poco.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_service_gets_one_try_for_the_whole_queue() {
    let dir = Dir::new();
    let hook: Hook = Box::new(|_, r| (r.path == "/tb/usenet/createusenetdownload").then(|| tb_error(429, "ACTIVE_LIMIT", "You have reached your active download limit of 10.")));
    let a = Account::open("tb-llena", vec![("a.mkv", noise(1000))], hook).await;
    let e = setup(&dir, &a, "torbox", |_| {});
    for i in 0..5 {
        add(&e, &nzb(&format!("Prueba {i}")), |_| {});
    }
    until("el primer intento", 10, || a.count("/tb/usenet/create") == 1).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(a.count("/tb/usenet/create"), 1);
    let q = e.snapshot();
    assert!(q.jobs.iter().any(|j| j.warning.as_deref().unwrap_or("").contains("TorBox")), "se dice por qué se espera");
}

/// Con la clave mal puesta no se pierde la cola: queda en pausa con el motivo.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rejected_key_pauses_instead_of_failing() {
    let dir = Dir::new();
    let hook: Hook = Box::new(|_, _| Some(tb_error(403, "BAD_TOKEN", "Invalid API token.")));
    let a = Account::open("tb-clave", vec![("a.mkv", noise(1000))], hook).await;
    let e = setup(&dir, &a, "torbox", |_| {});
    add(&e, &nzb("Prueba"), |_| {});
    until("la pausa", 10, || e.snapshot().jobs.first().is_some_and(|j| j.status == JobStatus::Paused)).await;
    assert!(e.snapshot().jobs[0].error.as_deref().unwrap_or("").contains("API key"));
    assert!(e.history().is_empty());
}

/// Lo que TorBox tiene en su cola todavía no tiene id: al quitarlo aquí hay que buscarlo allí por su hash.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removing_a_queued_job_removes_it_from_the_service() {
    let dir = Dir::new();
    let body = nzb("Prueba");
    let hash = nebula_core::debrid::nzb_hash(body.as_bytes());
    let queued = hash.clone();
    let hook: Hook = Box::new(move |_, r| match r.path.as_str() {
        "/tb/usenet/createusenetdownload" => Some(tb(json!({ "queued_id": 77, "hash": queued }))),
        "/tb/queued/getqueued" => {
            assert_eq!(r.query["type"], "usenet");
            Some(tb(json!([{ "id": 77, "hash": queued, "name": "Prueba", "type": "usenet" }])))
        }
        "/tb/queued/controlqueued" => {
            assert_eq!(r.json(), json!({ "queued_id": 77, "operation": "delete" }));
            Some(tb(Value::Null))
        }
        _ => None,
    });
    let a = Account::open("tb-cola", vec![("a.mkv", noise(1000))], hook).await;
    let e = setup(&dir, &a, "torbox", |_| {});
    let id = add(&e, &body, |_| {});
    until("verlo en la cola del servicio", 20, || a.count("/tb/queued/getqueued") >= 1).await;
    e.remove_job(&id, true);
    until("que se quite allí", 20, || a.count("/tb/queued/controlqueued") == 1).await;
}

/// Forzar una descarga la saca adelante aunque la cola esté en pausa. Las demás esperan.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forced_job_runs_with_the_queue_paused() {
    let dir = Dir::new();
    let film = noise(50_000);
    let a = Account::open("tb-forzada", vec![("a.mkv", film.clone())], Box::new(|_, _| None)).await;
    let e = setup(&dir, &a, "torbox", |_| {});
    e.set_paused(true);
    add(&e, &nzb("Espera"), |_| {});
    let id = add(&e, &nzb("Urgente"), |_| {});
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(a.count("/tb/"), 0);
    assert!(e.set_job_priority(&id, nebula_core::categories::PRIO_FORCE));
    let h = finished(&e, 40).await;
    assert_eq!((h.id.as_str(), h.status.as_str()), (id.as_str(), "completed"), "{:?}", h.error);
    assert_eq!(a.count("/tb/usenet/create"), 1);
    until("que solo quede la otra", 5, || e.snapshot().jobs.len() == 1).await;
}

/// Un intento anterior que falló y sigue en la cuenta no impide volver a probar.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_attempt_already_there_is_replaced() {
    let dir = Dir::new();
    let film = noise(50_000);
    let body = nzb("Prueba");
    let hash = nebula_core::debrid::nzb_hash(body.as_bytes());
    // En la cuenta quedó un intento fallido de este mismo NZB: TorBox contesta que ya lo tiene.
    let hook: Hook = Box::new(move |a, r| {
        let old = a.items.lock().unwrap().contains(&1);
        match r.path.as_str() {
            "/tb/usenet/createusenetdownload" if old => Some(tb_error(400, "DUPLICATE_ITEM", "Already added.")),
            "/tb/usenet/mylist" if old => Some(tb(json!([{ "id": 1, "hash": hash, "download_state": "failed", "download_finished": true, "download_present": false }]))),
            "/tb/usenet/myitem" if r.query["id"] == "1" => Some(tb(json!({ "id": 1, "hash": hash, "download_state": "failed" }))),
            _ => None,
        }
    });
    let a = Account::open("tb-repetida", vec![("a.mkv", film.clone())], hook).await;
    a.new_item();
    let e = setup(&dir, &a, "torbox", |_| {});
    add(&e, &body, |_| {});
    let h = finished(&e, 40).await;
    assert_eq!(h.status, "completed", "{:?}", h.error);
    assert_eq!(read(&dir, "a.mkv"), film);
}
