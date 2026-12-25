// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Los comandos que hablan con nebula-server.
use crate::client::Client;
use crate::fmt::{self, num, str};
use crate::{Cli, Command, Fail, Res};
use serde_json::{json, Value};
use std::sync::Arc;

const EXIT_USAGE: i32 = 2;

pub async fn run(cli: &Cli, c: Client) -> Res {
    let json = cli.json;
    match &cli.command {
        Command::Add { sources, cat, priority, via, name, paused, force } => {
            let with = Adding { cat: cat.as_deref(), via: via.as_deref(), name: name.as_deref(), paused: *paused, force: *force, ..Default::default() };
            add(&c, json, sources, priority.as_deref(), with).await
        }
        Command::Queue => queue(&c, json).await,
        Command::Import { file, dry_run, replace } => import(&c, json, file, *dry_run, *replace).await,
        Command::History { limit, failed } => history(&c, json, *limit, *failed).await,
        Command::Pause { id } => pause(&c, json, id.as_deref(), true).await,
        Command::Resume { id } => pause(&c, json, id.as_deref(), false).await,
        Command::Rm { ids, delete_files } => remove(&c, json, ids, *delete_files).await,
        Command::Speed { limit } => speed(&c, json, limit.as_deref()).await,
        Command::Search { query, indexer, newznab, grab, cat, limit } => {
            search(&c, json, &query.join(" "), indexer, newznab.as_deref(), *grab, cat, *limit).await
        }
        Command::Status => status(&c, json).await,
        _ => unreachable!(),
    }
}

fn done(json: bool, v: Value) {
    if json {
        fmt::print_json(&v);
    }
}

// ---- add ----

/// Cómo se añade un NZB.
#[derive(Default, Clone)]
struct Adding<'a> {
    cat: Option<&'a str>,
    prio: Option<i32>,
    via: Option<&'a str>,
    name: Option<&'a str>,
    paused: bool,
    /// Aunque parezca repetido.
    force: bool,
    newznab: Vec<u64>,
}

async fn add(c: &Client, json: bool, sources: &[String], priority: Option<&str>, mut with: Adding<'_>) -> Res {
    if let Some(p) = priority {
        with.prio = Some(fmt::parse_priority(p).ok_or_else(|| Fail::code(EXIT_USAGE, t!("cli.badPriority", value = p)))?);
    }
    if with.name.is_some() && sources.len() > 1 {
        return Err(Fail::code(EXIT_USAGE, t!("cli.nameOne")));
    }
    let via;
    if with.cat.is_some() || with.via.is_some() {
        let settings = c.invoke("get_settings", Value::Null).await?;
        if let Some(cat) = with.cat {
            check_category(&settings, cat);
        }
        via = with.via.map(|v| find_method(&settings, v)).transpose()?;
        with.via = via.as_deref();
    }
    let mut added = Vec::new();
    let mut failed = 0;
    for src in sources {
        match add_source(c, Source::guess(src), &with).await {
            Ok((id, n)) => {
                if !json {
                    println!("{}", t!("cli.added", name = n));
                }
                added.push(json!({ "source": src, "id": id, "name": n }));
            }
            Err(e) => {
                failed += 1;
                eprintln!("{} {}: {}", t!("cli.error"), src, e.msg);
                added.push(json!({ "source": src, "error": e.msg }));
            }
        }
    }
    done(json, json!({ "added": added }));
    if failed > 0 {
        return Err(Fail::new(t!("cli.someFailed", n = failed)));
    }
    Ok(())
}

/// Avisa (sin fallar) si la categoría no existe: Nebula la mandaría a Default, como SABnzbd.
fn check_category(settings: &Value, cat: &str) {
    let known: Vec<&str> = list(settings, "categories").map(|x| str(x, "name")).collect();
    if !cat.is_empty() && cat != "*" && !known.iter().any(|k| k.eq_ignore_ascii_case(cat)) {
        eprintln!("{}", t!("cli.unknownCategory", category = cat, known = if known.is_empty() { "—".to_string() } else { known.join(", ") }));
    }
}

fn list<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key).and_then(Value::as_array).into_iter().flatten()
}

/// El método de descarga pedido con `--via`: `nntp`, `debrid`, o el nombre o el id de un servidor o de un servicio
/// debrid. Con uno que no existe Nebula usaría el de siempre sin decirlo.
fn find_method(settings: &Value, wanted: &str) -> Result<String, Fail> {
    let wanted = wanted.trim();
    if wanted == "nntp" || wanted == "debrid" {
        return Ok(wanted.to_string());
    }
    let on = |x: &&Value| x.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let label = |x: &Value, other: &str| if str(x, "name").trim().is_empty() { str(x, other).to_string() } else { str(x, "name").to_string() };
    let servers = list(settings, "servers").filter(on).map(|x| (format!("nntp:{}", str(x, "id")), label(x, "host")));
    let all: Vec<(String, String)> = servers.chain(list(settings, "debrid").filter(on).map(|x| (str(x, "id").to_string(), label(x, "kind")))).collect();
    let id = wanted.strip_prefix("nntp:").unwrap_or(wanted);
    let found = all.iter().find(|(v, _)| v.strip_prefix("nntp:").unwrap_or(v) == id).or_else(|| all.iter().find(|(_, name)| name.eq_ignore_ascii_case(wanted)));
    match found {
        Some((v, _)) => Ok(v.clone()),
        None => {
            let known: Vec<&str> = ["nntp", "debrid"].into_iter().chain(all.iter().map(|(_, name)| name.as_str())).collect();
            Err(Fail::code(EXIT_USAGE, t!("cli.unknownMethod", value = wanted, known = known.join(", "))))
        }
    }
}

enum Source<'a> {
    Url(&'a str, Option<&'a str>),
    File(&'a str),
}

impl<'a> Source<'a> {
    fn guess(s: &'a str) -> Self {
        if s.starts_with("http://") || s.starts_with("https://") {
            Source::Url(s, None)
        } else {
            Source::File(s)
        }
    }
}

/// Analiza el NZB en el servidor y lo pone en la cola. Devuelve (id, nombre).
async fn add_source(c: &Client, src: Source<'_>, with: &Adding<'_>) -> Res<(String, String)> {
    let preview = match src {
        Source::Url(url, indexer) => c.invoke("inspect_nzb_url", json!({ "url": url, "indexerId": indexer })).await?,
        Source::File(path) => {
            let data = std::fs::read(path).map_err(|e| Fail::new(t!("cli.readFailed", path = path, error = e)))?;
            let file = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "nebula.nzb".into());
            let remote = c.import(&file, data).await?;
            c.invoke("inspect_nzb_file", json!({ "path": remote })).await?
        }
    };
    let name = with.name.unwrap_or_else(|| str(&preview, "name")).to_string();
    let req = json!({
        "token": str(&preview, "token"),
        "name": name,
        "destDir": "",
        "password": preview.get("password").cloned().unwrap_or(Value::Null),
        "paused": with.paused,
        "top": false,
        "options": Value::Null,
        "via": with.via,
        "category": with.cat,
        "priority": with.prio,
        "newznab": with.newznab,
        "force": with.force,
    });
    let id = c.invoke("add_job", json!({ "req": req })).await?;
    Ok((id.as_str().unwrap_or_default().to_string(), name))
}

// ---- cola e historial ----

async fn queue(c: &Client, json: bool) -> Res {
    let q = c.invoke("get_queue", Value::Null).await?;
    if json {
        fmt::print_json(&q);
        return Ok(());
    }
    let jobs = q.get("jobs").and_then(Value::as_array).cloned().unwrap_or_default();
    let state = if q.get("paused").and_then(Value::as_bool).unwrap_or(false) { t!("cli.queuePaused") } else { fmt::speed(num(&q, "speed")) };
    println!("{}", t!("cli.queueHead", count = jobs.len(), remaining = fmt::bytes(num(&q, "remaining")), eta = fmt::eta(num(&q, "eta")), state = state));
    if jobs.is_empty() {
        println!("{}", t!("cli.queueEmpty"));
        return Ok(());
    }
    let head = ["#", "ID", "cli.col.status", "cli.col.priority", "%", "cli.col.size", "cli.col.speed", "cli.col.eta", "cli.col.category", "cli.col.name"].map(col);
    let rows: Vec<Vec<String>> = jobs
        .iter()
        .enumerate()
        .map(|(i, j)| {
            vec![
                (i + 1).to_string(),
                short(str(j, "id")),
                fmt::status(str(j, "status")),
                fmt::priority(j.get("priority").and_then(Value::as_i64).unwrap_or(0)),
                format!("{:.1}", j.get("percent").and_then(Value::as_f64).unwrap_or(0.0)),
                format!("{} / {}", fmt::bytes(num(j, "done")), fmt::bytes(num(j, "total"))),
                fmt::speed(num(j, "speed")),
                fmt::eta(num(j, "eta")),
                cat_label(str(j, "category")),
                fmt::cut(str(j, "name"), 70),
            ]
        })
        .collect();
    fmt::table(&head, &rows);
    Ok(())
}

async fn history(c: &Client, json: bool, limit: usize, failed: bool) -> Res {
    let h = c.invoke("get_history", Value::Null).await?;
    let mut items: Vec<Value> = h.as_array().cloned().unwrap_or_default();
    if failed {
        items.retain(|x| str(x, "status") == "failed");
    }
    items.sort_by_key(|x| std::cmp::Reverse(num(x, "completedAt")));
    items.truncate(limit);
    if json {
        fmt::print_json(&Value::Array(items));
        return Ok(());
    }
    if items.is_empty() {
        println!("{}", t!("cli.historyEmpty"));
        return Ok(());
    }
    let head = ["ID", "cli.col.status", "cli.col.size", "cli.col.date", "cli.col.category", "cli.col.name"].map(col);
    let mut rows = Vec::new();
    for x in &items {
        let mut name = fmt::cut(str(x, "name"), 70);
        if let Some(err) = x.get("error").and_then(Value::as_str) {
            name = format!("{}\n    {}", name, err);
        }
        rows.push(vec![short(str(x, "id")), fmt::status(str(x, "status")), fmt::bytes(num(x, "size")), fmt::date(num(x, "completedAt")), cat_label(str(x, "category")), name]);
    }
    fmt::table(&head, &rows);
    Ok(())
}

fn col(k: &str) -> String {
    if k.starts_with("cli.") {
        nebula_core::i18n::text(k)
    } else {
        k.to_string()
    }
}

fn short(id: &str) -> String {
    id.chars().take(SHOWN).collect()
}

fn cat_label(c: &str) -> String {
    if c.is_empty() || c == "*" {
        "—".into()
    } else {
        c.to_string()
    }
}

/// Letras de un id que enseña `nebula queue`.
const SHOWN: usize = 8;

/// Encuentra una descarga por su posición en la cola (1, 2…), su id o el principio del id. Un número corto es siempre
/// una posición: `rm 3` con dos descargas no puede llevarse la que tenga un id que empiece por 3.
fn find<'a>(items: &'a [Value], key: &str, allow_index: bool) -> Result<Option<&'a Value>, Fail> {
    if let Some(x) = items.iter().find(|x| str(x, "id") == key) {
        return Ok(Some(x));
    }
    if key.len() < SHOWN && !key.is_empty() && key.bytes().all(|b| b.is_ascii_digit()) {
        let at = key.parse::<usize>().ok().and_then(|n| n.checked_sub(1)).filter(|_| allow_index);
        return Ok(at.and_then(|i| items.get(i)));
    }
    if key.len() < 4 {
        return Err(Fail::code(EXIT_USAGE, t!("cli.shortId", id = key)));
    }
    let mut m = items.iter().filter(|x| str(x, "id").starts_with(key));
    match (m.next(), m.next()) {
        (_, Some(_)) => Err(Fail::code(EXIT_USAGE, t!("cli.ambiguous", id = key))),
        (one, None) => Ok(one),
    }
}

async fn jobs(c: &Client) -> Res<Vec<Value>> {
    let q = c.invoke("get_queue", Value::Null).await?;
    Ok(q.get("jobs").and_then(Value::as_array).cloned().unwrap_or_default())
}

async fn pause(c: &Client, json: bool, id: Option<&str>, pause: bool) -> Res {
    match id {
        None => {
            c.invoke("set_paused", json!({ "paused": pause })).await?;
            if !json {
                println!("{}", if pause { t!("cli.queuePausedNow") } else { t!("cli.queueResumed") });
            }
            done(json, json!({ "paused": pause }));
        }
        Some(key) => {
            let list = jobs(c).await?;
            let j = find(&list, key, true)?.ok_or_else(|| Fail::new(t!("cli.notFound", id = key)))?;
            c.invoke(if pause { "pause_job" } else { "resume_job" }, json!({ "id": str(j, "id") })).await?;
            if !json {
                println!("{}", if pause { t!("cli.jobPaused", name = str(j, "name")) } else { t!("cli.jobResumed", name = str(j, "name")) });
            }
            done(json, json!({ "id": str(j, "id"), "paused": pause }));
        }
    }
    Ok(())
}

async fn remove(c: &Client, json: bool, keys: &[String], delete_files: bool) -> Res {
    let list = jobs(c).await?;
    let hist: Vec<Value> = c.invoke("get_history", Value::Null).await?.as_array().cloned().unwrap_or_default();
    let mut removed = Vec::new();
    // Primero se resuelven todas (las posiciones cambian al borrar).
    let mut targets = Vec::new();
    for key in keys {
        if let Some(j) = find(&list, key, true)? {
            targets.push(("remove_job", str(j, "id").to_string(), str(j, "name").to_string()));
        } else if let Some(h) = find(&hist, key, false)? {
            targets.push(("remove_history", str(h, "id").to_string(), str(h, "name").to_string()));
        } else {
            return Err(Fail::new(t!("cli.notFound", id = key)));
        }
    }
    for (cmd, id, name) in targets {
        c.invoke(cmd, json!({ "id": id, "deleteFiles": delete_files })).await?;
        if !json {
            println!("{}", t!("cli.removed", name = name));
        }
        removed.push(json!({ "id": id, "name": name }));
    }
    done(json, json!({ "removed": removed }));
    Ok(())
}

async fn speed(c: &Client, json: bool, limit: Option<&str>) -> Res {
    let kbps = match limit {
        None => {
            let q = c.invoke("get_queue", Value::Null).await?;
            num(&q, "speedLimit")
        }
        Some(l) => {
            let k = fmt::parse_speed(l).ok_or_else(|| Fail::code(EXIT_USAGE, t!("cli.badSpeed", value = l)))?;
            c.invoke("set_speed_limit", json!({ "kbps": k })).await?;
            k
        }
    };
    if json {
        fmt::print_json(&json!({ "speedLimitKbps": kbps }));
    } else if kbps == 0 {
        println!("{}", t!("cli.noLimit"));
    } else {
        println!("{}", t!("cli.limit", speed = fmt::speed(kbps.saturating_mul(1024))));
    }
    Ok(())
}

// ---- búsqueda ----

async fn search(c: &Client, json: bool, query: &str, only: &[String], newznab: Option<&str>, grab: Option<usize>, cat: &Option<String>, limit: usize) -> Res {
    // Los números de la lista son los de la última búsqueda: buscar otra vez gastaría otra petición a cada indexador, y
    // con un resultado nuevo entre medias el número sería el de otro.
    let wanted = json!({ "server": c.base, "query": query, "indexers": only, "newznab": newznab });
    let last = grab.and_then(|_| last_search(&wanted));
    let items = match last {
        Some(items) => items,
        None => {
            let items = ask_indexers(c, query, only, newznab).await?;
            keep_search(&wanted, &items);
            items
        }
    };
    if let Some(n) = grab {
        // Entre todos: la lista se ha podido ver con otro `--limit`.
        let item = items.get(n.wrapping_sub(1)).ok_or_else(|| Fail::code(EXIT_USAGE, t!("cli.noResultN", n = n)))?;
        let newznab: Vec<u64> = list(item, "categoryIds").filter_map(Value::as_u64).collect();
        let with = Adding { cat: cat.as_deref(), name: Some(str(item, "title")), newznab, ..Default::default() };
        let (id, name) = add_source(c, Source::Url(str(item, "link"), Some(str(item, "indexerId"))), &with).await?;
        if json {
            fmt::print_json(&json!({ "grabbed": { "id": id, "name": name } }));
        } else {
            println!("{}", t!("cli.added", name = name));
        }
        return Ok(());
    }
    let mut items = items;
    items.truncate(limit);
    if json {
        fmt::print_json(&Value::Array(items));
        return Ok(());
    }
    if items.is_empty() {
        println!("{}", t!("cli.noResults"));
        return Ok(());
    }
    let now = nebula_core::util::now_secs();
    let head = ["#", "cli.col.age", "cli.col.size", "cli.col.grabs", "cli.col.indexer", "cli.col.name"].map(col);
    let rows: Vec<Vec<String>> = items
        .iter()
        .enumerate()
        .map(|(i, x)| {
            let age = now.saturating_sub(num(x, "date")) / 86400;
            vec![
                (i + 1).to_string(),
                if num(x, "date") == 0 { "—".into() } else { format!("{}d", age) },
                fmt::bytes(num(x, "size")),
                x.get("grabs").and_then(Value::as_u64).map(|g| g.to_string()).unwrap_or_else(|| "—".into()),
                fmt::cut(str(x, "indexerName"), 16),
                fmt::cut(str(x, "title"), 80),
            ]
        })
        .collect();
    fmt::table(&head, &rows);
    println!("\n{}", t!("cli.grabHint"));
    Ok(())
}

/// Dónde se queda la última búsqueda, para `--grab`: solo la puede leer este usuario (los enlaces llevan su clave del
/// indexador).
fn search_file() -> Option<std::path::PathBuf> {
    Some(dirs::cache_dir()?.join("nebula").join("last-search.json"))
}

const SEARCH_LIFE: u64 = 3600;

fn keep_search(wanted: &Value, items: &[Value]) {
    let Some(path) = search_file() else { return };
    let _ = path.parent().map(std::fs::create_dir_all);
    let kept = json!({ "at": nebula_core::util::now_secs(), "wanted": wanted, "items": items });
    let _ = nebula_core::store::write_atomic(&path, kept.to_string().as_bytes());
}

fn last_search(wanted: &Value) -> Option<Vec<Value>> {
    let kept: Value = nebula_core::store::peek(&search_file()?)?;
    let fresh = nebula_core::util::now_secs().checked_sub(num(&kept, "at")).is_some_and(|age| age < SEARCH_LIFE);
    (fresh && kept.get("wanted") == Some(wanted)).then(|| list(&kept, "items").cloned().collect())
}

/// Pregunta a todos los indexadores a la vez y junta los resultados, los más nuevos primero.
async fn ask_indexers(c: &Client, query: &str, only: &[String], newznab: Option<&str>) -> Res<Vec<Value>> {
    let settings = c.invoke("get_settings", Value::Null).await?;
    let indexers: Vec<Value> = settings
        .get("indexers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|ix| ix.get("enabled").and_then(Value::as_bool).unwrap_or(true))
        .filter(|ix| only.is_empty() || only.iter().any(|o| str(ix, "id") == o || str(ix, "name").eq_ignore_ascii_case(o)))
        .collect();
    if indexers.is_empty() {
        return Err(Fail::new(t!("cli.noIndexers")));
    }
    let c = Arc::new(c.clone());
    let mut set = tokio::task::JoinSet::new();
    for ix in &indexers {
        let (c, id, q, cat) = (c.clone(), str(ix, "id").to_string(), query.to_string(), newznab.map(str::to_string));
        let label = if str(ix, "name").is_empty() { str(ix, "url").to_string() } else { str(ix, "name").to_string() };
        set.spawn(async move { (label, c.invoke("search_indexer", json!({ "id": id, "query": q, "category": cat, "offset": 0, "searchId": Value::Null })).await) });
    }
    let mut items: Vec<Value> = Vec::new();
    while let Some(r) = set.join_next().await {
        let Ok((label, r)) = r else { continue };
        match r {
            Ok(v) => items.extend(list(&v, "items").cloned()),
            Err(e) => eprintln!("{} {}: {}", t!("cli.warning"), label, e.msg),
        }
    }
    items.sort_by_key(|x| std::cmp::Reverse(num(x, "date")));
    Ok(items)
}

// ---- estado ----

async fn status(c: &Client, json: bool) -> Res {
    let info = c.invoke("app_info", Value::Null).await?;
    let q = c.invoke("get_queue", Value::Null).await?;
    let s = c.invoke("get_settings", Value::Null).await?;
    let disk = c.invoke("disk_free", json!({ "path": str(&s, "downloadDir") })).await.unwrap_or(Value::Null);
    let tools = c.invoke("tools_status", Value::Null).await.unwrap_or(Value::Null);
    if json {
        fmt::print_json(&json!({
            "url": c.base,
            "version": info.get("version"),
            "platform": info.get("platform"),
            "paused": q.get("paused"),
            "speed": q.get("speed"),
            "speedLimitKbps": q.get("speedLimit"),
            "remaining": q.get("remaining"),
            "eta": q.get("eta"),
            "jobs": q.get("jobs").and_then(Value::as_array).map(|a| a.len()).unwrap_or(0),
            "activeConnections": q.get("activeConns"),
            "servers": q.get("servers"),
            "downloadDir": s.get("downloadDir"),
            "diskFree": disk,
            "tools": tools,
        }));
        return Ok(());
    }
    let jobs = q.get("jobs").and_then(Value::as_array).map(|a| a.len()).unwrap_or(0);
    println!("Nebula {} · {}", str(&info, "version"), c.base);
    let state = if q.get("paused").and_then(Value::as_bool).unwrap_or(false) { t!("cli.queuePaused") } else { fmt::speed(num(&q, "speed")) };
    println!("{}", t!("cli.queueHead", count = jobs, remaining = fmt::bytes(num(&q, "remaining")), eta = fmt::eta(num(&q, "eta")), state = state));
    let limit = num(&q, "speedLimit");
    println!("{}", if limit == 0 { t!("cli.noLimit") } else { t!("cli.limit", speed = fmt::speed(limit * 1024)) });
    let free = disk.as_u64().map(fmt::bytes).unwrap_or_else(|| "—".into());
    println!("{}", t!("cli.downloadsAt", path = str(&s, "downloadDir"), free = free));
    if let Some(servers) = q.get("servers").and_then(Value::as_array) {
        for sv in servers {
            let err = sv.get("lastError").and_then(Value::as_str).map(|e| format!(" · {}", e)).unwrap_or_default();
            println!("  {} {}  {}/{}  {}{}", t!("cli.server"), str(sv, "name"), num(sv, "active"), num(sv, "maxConns"), str(sv, "state"), err);
        }
    }
    if let Some(tools) = tools.as_array() {
        for tl in tools.iter().filter(|t| !t.get("found").and_then(Value::as_bool).unwrap_or(true)) {
            println!("  {}", t!("cli.toolMissing", tool = str(tl, "tool")));
        }
    }
    Ok(())
}

/// `nebula import`: lee el archivo, enseña lo que hay y lo añade todo (salvo con --dry-run).
async fn import(c: &Client, json: bool, file: &std::path::Path, dry_run: bool, replace: bool) -> Res {
    let bytes = std::fs::read(file).map_err(|e| Fail::new(format!("{}: {}", file.display(), e)))?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let imp = c.invoke("import_preview", json!({ "text": text })).await?;
    let names = |key: &str, f: &dyn Fn(&Value) -> String| -> Vec<String> {
        imp[key].as_array().map(|a| a.iter().map(f).collect()).unwrap_or_default()
    };
    let servers = names("servers", &|s| format!("{}:{}", str(s, "host"), num(s, "port")));
    let categories = names("categories", &|c| str(c, "name").to_string());
    // Lo que el usuario ya ha cambiado en Nebula se queda como está si no se pide lo contrario.
    let keep = |k: &String| !replace && imp["kept"].get(k).is_some();
    let (kept, settings): (Vec<String>, Vec<String>) = imp["settings"].as_object().map(|m| m.keys().cloned().partition(keep)).unwrap_or_default();
    let schedule = imp["schedule"].as_array().map_or(0, |a| a.len());
    let applied = if dry_run {
        None
    } else {
        let choice = json!({
            "servers": imp["servers"].as_array().map(|a| a.iter().map(|s| s["id"].clone()).collect::<Vec<_>>()).unwrap_or_default(),
            "categories": categories,
            "settings": settings,
            "schedule": true,
        });
        Some(c.invoke("import_apply", json!({ "imported": imp, "choice": choice })).await?)
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&json!({ "preview": imp, "applied": applied })).unwrap_or_default());
        return Ok(());
    }
    println!("{}", t!("cli.imp.source", source = str(&imp, "source")));
    if !servers.is_empty() {
        println!("{}", t!("cli.imp.servers", n = servers.len(), list = servers.join(", ")));
    }
    if !categories.is_empty() {
        println!("{}", t!("cli.imp.categories", n = categories.len(), list = categories.join(", ")));
    }
    if !settings.is_empty() {
        println!("{}", t!("cli.imp.settings", n = settings.len(), list = settings.join(", ")));
    }
    if !kept.is_empty() {
        println!("{}", t!("cli.imp.kept", list = kept.join(", ")));
    }
    if schedule > 0 {
        println!("{}", t!("cli.imp.schedule", n = schedule));
    }
    for w in imp["warnings"].as_array().into_iter().flatten() {
        println!("{}", t!("cli.imp.warning", text = w.as_str().unwrap_or_default()));
    }
    match applied {
        None => println!("{}", t!("cli.imp.dryRun")),
        Some(a) => {
            let n = |k: &str| a[k].as_u64().unwrap_or(0);
            println!("{}", t!("imp.applied", servers = n("servers"), categories = n("categories"), settings = n("settings"), schedule = n("schedule")));
            if n("skipped") > 0 {
                println!("{}", t!("cli.imp.skipped", n = n("skipped")));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_jobs() {
        let items = vec![json!({"id": "abc123de-1", "name": "A"}), json!({"id": "abc199f0-2", "name": "B"}), json!({"id": "30412345-3", "name": "C"})];
        let name = |key: &str, index| find(&items, key, index).map(|x| x.map(|x| str(x, "name").to_string()));
        assert_eq!(name("2", true).unwrap().as_deref(), Some("B"));
        assert_eq!(name("abc19", true).unwrap().as_deref(), Some("B"));
        assert!(name("abc1", true).is_err());
        assert!(name("zzzz", true).unwrap().is_none());
        // Un número corto es una posición, nunca el principio de un id: en el historial no hay posiciones.
        assert!(name("30", true).unwrap().is_none() && name("3041", true).unwrap().is_none() && name("0", true).unwrap().is_none());
        assert!(name("3", false).unwrap().is_none());
        assert_eq!(name("30412345", false).unwrap().as_deref(), Some("C"));
        // Con una o dos letras es muy fácil equivocarse de descarga.
        assert!(name("ab", true).is_err() && name("", true).is_err());
    }

    #[test]
    fn methods_by_name_or_id() {
        let s = json!({
            "servers": [{"id": "s1", "name": "Principal", "host": "news.a", "enabled": true}, {"id": "s2", "name": "", "host": "news.b", "enabled": true}, {"id": "s3", "name": "Apagado", "enabled": false}],
            "debrid": [{"id": "d1", "name": "", "kind": "torbox", "enabled": true}],
        });
        let m = |v: &str| find_method(&s, v).ok();
        assert_eq!((m("nntp").as_deref(), m("debrid").as_deref()), (Some("nntp"), Some("debrid")));
        assert_eq!((m("principal").as_deref(), m("s1").as_deref(), m("nntp:s1").as_deref()), (Some("nntp:s1"), Some("nntp:s1"), Some("nntp:s1")));
        assert_eq!((m("news.b").as_deref(), m("TorBox").as_deref(), m("d1").as_deref()), (Some("nntp:s2"), Some("d1"), Some("d1")));
        assert!(m("Apagado").is_none() && m("otro").is_none());
    }
}
