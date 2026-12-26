// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Acciones al terminar: lo que se ejecuta cuando una descarga termina, cuando falla o cuando la
//! cola se queda vacía. Cada acción elige con cuáles de esos tres casos se dispara.
//! - Notificaciones (Discord, Telegram, ntfy y webhook genérico): en todas las plataformas.
//! - Script o programa: solo en el escritorio, con un tiempo límite y los datos en variables NEBULA_*.
//! - Energía (apagar, suspender, hibernar): solo con la cola vacía, cuando han acabado las demás acciones
//!   y tras una cuenta atrás de 60 s que se puede cancelar desde una ventana, la notificación o la bandeja.
//!
//! Nada de esto bloquea las descargas: cada acción va en su propia tarea y sus errores van al Log.
use crate::config::{FinishAction, Settings};
use crate::engine::{Engine, HistoryEntry, Job};
use crate::util::fmt_bytes;
use crate::{lerror, linfo, lwarn};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::json;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use crate::bus;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Trigger {
    Complete,
    Failed,
    QueueEmpty,
}

impl Trigger {
    fn id(self) -> &'static str {
        match self {
            Trigger::Complete => "completed",
            Trigger::Failed => "failed",
            Trigger::QueueEmpty => "queueEmpty",
        }
    }
}

/// Lo que se cuenta de una descarga (o de la cola, al vaciarse).
#[derive(Clone, Serialize, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub event: String,
    pub name: String,
    /// "completed", "failed" o "queueEmpty".
    pub status: String,
    pub path: String,
    pub size: u64,
    pub duration_secs: u64,
    /// Bytes por segundo.
    pub avg_speed: u64,
    /// Servidor NNTP o servicio debrid usado.
    pub via: String,
    pub error: Option<String>,
    /// Fase en la que falló (vacía si terminó bien).
    pub stage: String,
    /// Con la cola vacía: descargas terminadas y fallidas desde la última vez que se vació.
    pub completed: u32,
    pub failed: u32,
}

/// Recuento de la cola desde la última vez que se vació.
#[derive(Default)]
pub struct Runtime {
    totals: Mutex<Totals>,
    power: Mutex<Option<Countdown>>,
    power_gen: AtomicU64,
    /// Scripts y avisos en marcha: hasta que acaben no se apaga el equipo.
    running: Arc<AtomicUsize>,
}

/// Una acción en marcha: cuenta mientras no se suelte.
struct Running(Arc<AtomicUsize>);

impl Running {
    fn new(rt: &Runtime) -> Self {
        rt.running.fetch_add(1, Ordering::SeqCst);
        Running(rt.running.clone())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct Totals {
    completed: u32,
    failed: u32,
    bytes: u64,
    secs: u64,
}

#[derive(Clone, Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Countdown {
    #[serde(skip)]
    gen: u64,
    /// "shutdown", "sleep" o "hibernate".
    pub mode: String,
    pub remaining: u32,
    /// Prueba desde Ajustes: al terminar la cuenta atrás no se apaga nada.
    pub test: bool,
    /// Parada hasta que acabe algún script o aviso.
    pub waiting: bool,
    /// Acción que se desactiva al apagar («Solo esta vez»).
    #[serde(skip)]
    once: Option<String>,
}

/// Segundos de la cuenta atrás antes de apagar, suspender o hibernar.
pub const POWER_SECS: u32 = 60;
/// Cuenta atrás de la prueba (no se apaga nada al terminar).
const POWER_TEST_SECS: u32 = 10;

fn via_label(job: &Job, entry: &HistoryEntry) -> String {
    if let Some(v) = entry.via_name.as_ref().filter(|v| !v.trim().is_empty()) {
        return v.clone();
    }
    let used: Vec<&str> = job.server_use.iter().filter(|u| u.ok > 0).map(|u| u.name.as_str()).collect();
    if used.is_empty() {
        "Usenet".into()
    } else {
        used.join(", ")
    }
}

fn event_from(job: &Job, entry: &HistoryEntry, trigger: Trigger) -> Event {
    Event {
        event: trigger.id().into(),
        name: entry.name.clone(),
        status: entry.status.clone(),
        path: entry.dest.clone(),
        size: entry.size,
        duration_secs: entry.download_secs,
        avg_speed: entry.avg_speed,
        via: via_label(job, entry),
        error: entry.error.clone(),
        stage: entry.failed_stage.clone().unwrap_or_default(),
        completed: 0,
        failed: 0,
    }
}

fn matches(a: &FinishAction, trigger: Trigger) -> bool {
    a.enabled
        && match trigger {
            Trigger::Complete => a.on_complete && a.kind != "power",
            Trigger::Failed => a.on_failed && a.kind != "power",
            Trigger::QueueEmpty => a.on_queue_empty,
        }
}

/// Una descarga ha terminado o fallado (ya fuera de la cola). Lanza sus acciones y, si no queda
/// ningún trabajo (ni en pausa ni en espera), las de la cola vacía.
pub fn on_job(e: &Engine, job: &Job, entry: &HistoryEntry, ok: bool) {
    let trigger = if ok { Trigger::Complete } else { Trigger::Failed };
    {
        let mut t = e.finish.totals.lock();
        if ok {
            t.completed += 1;
        } else {
            t.failed += 1;
        }
        t.bytes += entry.size;
        t.secs += entry.download_secs;
    }
    dispatch(e, event_from(job, entry, trigger), trigger);
    if e.st.lock().jobs.is_empty() {
        let t = std::mem::take(&mut *e.finish.totals.lock());
        let ev = Event {
            event: Trigger::QueueEmpty.id().into(),
            status: Trigger::QueueEmpty.id().into(),
            size: t.bytes,
            duration_secs: t.secs,
            avg_speed: t.bytes.checked_div(t.secs).unwrap_or(0),
            completed: t.completed,
            failed: t.failed,
            ..Default::default()
        };
        dispatch(e, ev, Trigger::QueueEmpty);
    }
}

/// Se añadió algo a la cola: si había una cuenta atrás de apagado, se cancela. La acción sigue activada, y
/// volverá a dispararse cuando se vacíe otra vez.
pub fn on_job_added(e: &Engine) {
    stop_power(e);
}

fn dispatch(e: &Engine, ev: Event, trigger: Trigger) {
    let actions: Vec<FinishAction> = e.settings.read().finish_actions.iter().filter(|a| matches(a, trigger)).cloned().collect();
    for a in actions {
        if a.kind == "power" {
            if trigger == Trigger::QueueEmpty && e.platform.supports_power() {
                start_power(e, &a.power, false, a.once.then(|| a.id.clone()));
            }
            continue;
        }
        let ev = ev.clone();
        let running = Running::new(&e.finish);
        crate::rt::spawn(async move {
            let _running = running;
            if let Err(err) = run_insisting(&a, &ev).await {
                lerror!("{}", t!("finish.error", action = label(&a), error = err));
            }
        });
    }
}

/// "Solo esta vez": la acción se desactiva al apagar, o si se cancela a mano la cuenta atrás.
fn disarm_once(e: &Engine, id: &str) {
    change(e, |s| {
        if let Some(a) = s.finish_actions.iter_mut().find(|a| a.id == id) {
            a.enabled = false;
        }
    });
}

fn change(e: &Engine, f: impl FnOnce(&mut Settings)) {
    let Some(e) = e.arc() else { return };
    let done = e.update_settings(|s| {
        f(s);
        Ok(())
    });
    if let Err(err) = done {
        lerror!("{}", err);
    }
}

/// Nombre de la acción para el Log y la interfaz.
pub fn label(a: &FinishAction) -> String {
    if !a.name.trim().is_empty() {
        return a.name.trim().to_string();
    }
    match a.kind.as_str() {
        "discord" => "Discord".into(),
        "telegram" => "Telegram".into(),
        "ntfy" => "ntfy".into(),
        "webhook" => "Webhook".into(),
        "script" => {
            let file = std::path::Path::new(a.path.trim()).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
            if file.is_empty() {
                t!("finish.kind.script")
            } else {
                file
            }
        }
        "power" => power_name(&a.power),
        other => other.to_string(),
    }
}

fn power_name(mode: &str) -> String {
    match mode {
        "sleep" => t!("finish.power.sleep"),
        "hibernate" => t!("finish.power.hibernate"),
        _ => t!("finish.power.shutdown"),
    }
}

/// Ejecuta una acción (no la de energía) con el evento dado.
pub async fn run(a: &FinishAction, ev: &Event) -> Result<(), String> {
    match a.kind.as_str() {
        "discord" | "telegram" | "ntfy" | "webhook" => notify(a, ev).await.map_err(|e| e.0),
        "script" => run_script(a, ev).await,
        other => Err(t!("finish.unknownKind", kind = other)),
    }
}

/// Como `run`, pero vuelve a intentar los avisos que no han salido por algo pasajero: al acabar una descarga
/// de madrugada no hay nadie para mandarlos otra vez.
async fn run_insisting(a: &FinishAction, ev: &Event) -> Result<(), String> {
    if a.kind == "script" {
        return run(a, ev).await;
    }
    for wait in [5, 30, 120] {
        match notify(a, ev).await {
            Err(Unsent(_, Some(asked))) => tokio::time::sleep(asked.max(Duration::from_secs(wait)).min(Duration::from_secs(300))).await,
            r => return r.map_err(|e| e.0),
        }
    }
    notify(a, ev).await.map_err(|e| e.0)
}

// ---------------------------------------------------------------------------
// Texto del mensaje
// ---------------------------------------------------------------------------

pub fn fmt_duration(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs % 3600 / 60, secs % 60);
    if h > 0 {
        format!("{} h {} min", h, m)
    } else if m > 0 {
        format!("{} min {} s", m, s)
    } else {
        format!("{} s", s)
    }
}

fn title(ev: &Event) -> String {
    match ev.event.as_str() {
        "completed" => t!("finish.msg.completed"),
        "failed" => t!("finish.msg.failed"),
        _ => t!("finish.msg.queueEmpty"),
    }
}

fn status_text(ev: &Event) -> String {
    match ev.event.as_str() {
        "completed" => t!("finish.status.completed"),
        "failed" => t!("finish.status.failed"),
        _ => t!("finish.status.queueEmpty"),
    }
}

/// Líneas "Campo: valor" del mensaje.
fn lines(ev: &Event) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if ev.event == "queueEmpty" {
        out.push((t!("finish.field.status"), status_text(ev)));
        out.push((t!("finish.field.completed"), ev.completed.to_string()));
        if ev.failed > 0 {
            out.push((t!("finish.field.failed"), ev.failed.to_string()));
        }
    } else {
        out.push((t!("finish.field.name"), ev.name.clone()));
        out.push((t!("finish.field.status"), status_text(ev)));
    }
    out.push((t!("finish.field.size"), fmt_bytes(ev.size)));
    if ev.duration_secs > 0 {
        out.push((t!("finish.field.duration"), fmt_duration(ev.duration_secs)));
    }
    if ev.avg_speed > 0 {
        out.push((t!("finish.field.speed"), format!("{}/s", fmt_bytes(ev.avg_speed))));
    }
    if !ev.via.is_empty() {
        out.push((t!("finish.field.via"), ev.via.clone()));
    }
    if let Some(err) = ev.error.as_ref().filter(|e| !e.is_empty()) {
        out.push((t!("finish.field.error"), err.clone()));
    }
    out
}

pub fn message(ev: &Event) -> (String, String) {
    let body = lines(ev).into_iter().map(|(k, v)| format!("{}: {}", k, v)).collect::<Vec<_>>().join("\n");
    (title(ev), body)
}

/// Evento de ejemplo para el botón "Probar".
pub fn sample_event() -> Event {
    Event {
        event: "completed".into(),
        name: t!("finish.testName"),
        status: "completed".into(),
        path: std::env::temp_dir().to_string_lossy().to_string(),
        size: 3 * 1024 * 1024 * 1024 / 2,
        duration_secs: 95,
        avg_speed: 3 * 1024 * 1024 * 1024 / 2 / 95,
        via: "Nebula".into(),
        error: None,
        stage: String::new(),
        completed: 0,
        failed: 0,
    }
}

// ---------------------------------------------------------------------------
// Notificaciones
// ---------------------------------------------------------------------------

static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .user_agent(concat!("Nebula/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30))
        .build()
        .expect("cliente HTTP")
});

fn http_url(raw: &str) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(raw.trim()).map_err(|_| t!("finish.badUrl"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(t!("finish.badUrl"));
    }
    Ok(url)
}

/// URL y cuerpo de la petición de cada servicio.
pub fn request(a: &FinishAction, ev: &Event) -> Result<(reqwest::Url, serde_json::Value), String> {
    let (title, body) = message(ev);
    let color = match ev.event.as_str() {
        "completed" => 0x22c55e,
        "failed" => 0xef4444,
        _ => 0x7c5cff,
    };
    match a.kind.as_str() {
        "discord" => {
            if a.url.trim().is_empty() {
                return Err(t!("finish.missing.url"));
            }
            let fields: Vec<_> = lines(ev)
                .into_iter()
                .map(|(k, v)| json!({ "name": k, "value": truncate(&v, 1000), "inline": v.chars().count() < 40 }))
                .collect();
            Ok((http_url(&a.url)?, json!({ "username": "Nebula", "embeds": [{ "title": title, "color": color, "fields": fields }] })))
        }
        "telegram" => {
            let token = a.token.trim();
            if token.is_empty() {
                return Err(t!("finish.missing.token"));
            }
            if a.chat_id.trim().is_empty() {
                return Err(t!("finish.missing.chat"));
            }
            let url = http_url(&format!("https://api.telegram.org/bot{}/sendMessage", token))?;
            Ok((url, json!({ "chat_id": a.chat_id.trim(), "text": format!("{}\n\n{}", title, body), "disable_web_page_preview": true })))
        }
        "ntfy" => {
            if a.topic.trim().is_empty() {
                return Err(t!("finish.missing.topic"));
            }
            let server = if a.url.trim().is_empty() { "https://ntfy.sh" } else { a.url.trim() };
            let tag = match ev.event.as_str() {
                "completed" => "white_check_mark",
                "failed" => "x",
                _ => "inbox_tray",
            };
            // Publicar en JSON en la raíz del servidor admite tildes y emojis en el título.
            Ok((
                http_url(server)?,
                json!({ "topic": a.topic.trim(), "title": title, "message": body, "tags": [tag], "priority": if ev.event == "failed" { 4 } else { 3 } }),
            ))
        }
        "webhook" => {
            if a.url.trim().is_empty() {
                return Err(t!("finish.missing.url"));
            }
            let mut v = serde_json::to_value(ev).map_err(|e| e.to_string())?;
            if let Some(m) = v.as_object_mut() {
                m.insert("app".into(), json!("Nebula"));
                m.insert("version".into(), json!(env!("CARGO_PKG_VERSION")));
                m.insert("title".into(), json!(title));
                m.insert("message".into(), json!(body));
            }
            Ok((http_url(&a.url)?, v))
        }
        other => Err(t!("finish.unknownKind", kind = other)),
    }
}

/// Mensaje de error de la respuesta: el campo de texto si es JSON (Telegram: "description";
/// Discord y ntfy: "message"/"error"), o el cuerpo tal cual.
fn error_detail(raw: &str) -> String {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) {
        for k in ["description", "message", "error"] {
            if let Some(s) = v.get(k).and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty()) {
                return s.trim().to_string();
            }
        }
    }
    raw.trim().to_string()
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

/// Un aviso que no ha salido: por qué, y cuánto esperar para repetirlo si merece la pena (cero si no lo dicen).
struct Unsent(String, Option<Duration>);

impl From<String> for Unsent {
    fn from(e: String) -> Self {
        Unsent(e, None)
    }
}

async fn notify(a: &FinishAction, ev: &Event) -> Result<(), Unsent> {
    let (url, body) = request(a, ev)?;
    let mut req = HTTP
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_vec(&body).map_err(|e| e.to_string())?);
    if a.kind == "ntfy" && !a.token.trim().is_empty() {
        req = req.bearer_auth(a.token.trim());
    }
    // Sin la URL en el error: lleva el token de Telegram o el secreto del webhook.
    let res = req.send().await.map_err(|e| Unsent(t!("finish.netError", error = crate::util::error_chain(&e.without_url())), Some(Duration::ZERO)))?;
    let status = res.status();
    if status.is_success() {
        return Ok(());
    }
    let header = res.headers().get(reqwest::header::RETRY_AFTER).and_then(|v| v.to_str().ok()?.trim().parse::<f64>().ok());
    let raw = res.text().await.unwrap_or_default();
    let again = (status.as_u16() == 429 || status.is_server_error()).then(|| Duration::from_secs_f64(header.or_else(|| asked_wait(&raw)).filter(|s| s.is_finite()).unwrap_or(0.0).clamp(0.0, 3600.0)));
    let detail = truncate(&error_detail(&raw), 200);
    let msg = if detail.is_empty() {
        t!("finish.httpStatus", status = status.as_u16())
    } else {
        t!("finish.httpDetail", status = status.as_u16(), detail = detail)
    };
    Err(Unsent(msg, again))
}

/// Segundos que piden esperar Discord («retry_after») o Telegram («parameters.retry_after») en la respuesta.
fn asked_wait(raw: &str) -> Option<f64> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    v.get("retry_after").or_else(|| v.get("parameters")?.get("retry_after"))?.as_f64()
}

// ---------------------------------------------------------------------------
// Script o programa
// ---------------------------------------------------------------------------

/// Variables de entorno que recibe el script.
pub fn script_env(ev: &Event) -> Vec<(&'static str, String)> {
    vec![
        ("NEBULA_EVENT", ev.event.clone()),
        ("NEBULA_NAME", ev.name.clone()),
        ("NEBULA_STATUS", ev.status.clone()),
        ("NEBULA_PATH", ev.path.clone()),
        ("NEBULA_SIZE", ev.size.to_string()),
        ("NEBULA_ERROR", ev.error.clone().unwrap_or_default()),
        ("NEBULA_STAGE", ev.stage.clone()),
    ]
}

#[cfg(target_os = "android")]
async fn run_script(_a: &FinishAction, _ev: &Event) -> Result<(), String> {
    Err(t!("finish.desktopOnly"))
}

#[cfg(not(target_os = "android"))]
async fn run_script(a: &FinishAction, ev: &Event) -> Result<(), String> {
    let path = std::path::PathBuf::from(a.path.trim());
    if a.path.trim().is_empty() {
        return Err(t!("finish.missing.script"));
    }
    if !path.is_file() {
        return Err(t!("finish.scriptNotFound", path = path.display()));
    }
    let ext = path.extension().map(|x| x.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let mut cmd = if ext == "ps1" {
        let mut c = tokio::process::Command::new("powershell.exe");
        c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]).arg(&path);
        c
    } else {
        tokio::process::Command::new(&path)
    };
    if let Some(dir) = path.parent() {
        cmd.current_dir(dir);
    }
    for (k, v) in crate::sys::outside_env() {
        match v {
            Some(v) => cmd.env(k, v),
            None => cmd.env_remove(k),
        };
    }
    cmd.envs(script_env(ev))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    // Un grupo para él y lo que lance, para poder pararlo todo junto.
    #[cfg(unix)]
    cmd.process_group(0);
    let secs = a.timeout_secs.clamp(1, 3600);
    let mut child = cmd.spawn().map_err(|e| t!("finish.scriptStart", error = e))?;
    let family = Family::of(&child);
    let (stdout, stderr) = (Tail::read(child.stdout.take()), Tail::read(child.stderr.take()));
    let status = match tokio::time::timeout(Duration::from_secs(secs as u64), child.wait()).await {
        Err(_) => {
            family.stop(&mut child).await;
            return Err(t!("finish.scriptTimeout", secs = secs));
        }
        Ok(r) => r.map_err(|e| e.to_string())?,
    };
    if status.success() {
        linfo!("{}", t!("finish.scriptDone", action = label(a)));
        return Ok(());
    }
    let last = |text: String| text.trim().lines().last().unwrap_or("").trim().to_string();
    let mut tail = last(stderr.finish().await);
    if tail.is_empty() {
        tail = last(stdout.finish().await);
    }
    let code = status.code().map(|c| c.to_string()).unwrap_or_else(|| "?".into());
    Err(if tail.is_empty() {
        t!("finish.scriptExit", code = code)
    } else {
        t!("finish.scriptExitDetail", code = code, detail = truncate(&tail, 200))
    })
}

/// El final de lo que escribe un script. Se lee aparte: si deja algo en marcha con la salida abierta, no
/// hay que esperar a que la cierre.
#[cfg(not(target_os = "android"))]
struct Tail {
    text: Arc<Mutex<Vec<u8>>>,
    task: tokio::task::JoinHandle<()>,
}

#[cfg(not(target_os = "android"))]
impl Tail {
    const KEEP: usize = 16 * 1024;

    fn read(from: Option<impl tokio::io::AsyncRead + Unpin + Send + 'static>) -> Self {
        use tokio::io::AsyncReadExt;
        let text = Arc::new(Mutex::new(Vec::new()));
        let into = text.clone();
        let task = tokio::spawn(async move {
            let Some(mut from) = from else { return };
            let mut buf = vec![0u8; 8192];
            while let Ok(n) = from.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let mut t = into.lock();
                t.extend_from_slice(&buf[..n]);
                let extra = t.len().saturating_sub(Self::KEEP);
                t.drain(..extra);
            }
        });
        Tail { text, task }
    }

    async fn finish(mut self) -> String {
        let _ = tokio::time::timeout(Duration::from_secs(2), &mut self.task).await;
        self.task.abort();
        let text = self.text.lock();
        String::from_utf8_lossy(&text).to_string()
    }
}

/// Un script y todo lo que haya lanzado. Al pasarse del tiempo hay que pararlo entero: si no, sigue lo que
/// estuviera haciendo (un rsync, un ffmpeg) aunque el script ya no esté.
#[cfg(unix)]
#[cfg(not(target_os = "android"))]
struct Family(Option<i32>);

#[cfg(unix)]
#[cfg(not(target_os = "android"))]
impl Family {
    fn of(child: &tokio::process::Child) -> Self {
        Family(child.id().map(|p| p as i32))
    }

    async fn stop(&self, child: &mut tokio::process::Child) {
        let signal = |s: i32| {
            if let Some(group) = self.0 {
                unsafe { libc::killpg(group, s) };
            }
        };
        // Primero por las buenas, por si tiene algo que recoger.
        signal(libc::SIGTERM);
        let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
        signal(libc::SIGKILL);
        let _ = child.kill().await;
    }
}

#[cfg(windows)]
struct Family(usize);

#[cfg(windows)]
impl Family {
    fn of(child: &tokio::process::Child) -> Self {
        use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};
        // No se cierran solos al soltarlo: un script puede dejar algo en marcha a propósito.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if let (false, Some(handle)) = (job.is_null(), child.raw_handle()) {
            unsafe { AssignProcessToJobObject(job, handle as _) };
        }
        Family(job as usize)
    }

    async fn stop(&self, child: &mut tokio::process::Child) {
        if self.0 != 0 {
            unsafe { windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0 as _, 1) };
        }
        let _ = child.kill().await;
    }
}

#[cfg(windows)]
impl Drop for Family {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0 as _) };
        }
    }
}

// ---------------------------------------------------------------------------
// Energía
// ---------------------------------------------------------------------------

/// Cuenta atrás en curso, si la hay.
pub fn power_status(rt: &Runtime) -> Option<Countdown> {
    rt.power.lock().clone()
}

/// Empieza la cuenta atrás (sustituye a la que hubiera). Muestra la ventana y la notificación. `once` es la
/// acción que hay que desactivar al apagar, si era «Solo esta vez».
pub fn start_power(e: &Engine, mode: &str, test: bool, once: Option<String>) {
    let rt = &e.finish;
    let mode = match mode {
        "sleep" | "hibernate" => mode.to_string(),
        _ => "shutdown".to_string(),
    };
    let gen = rt.power_gen.fetch_add(1, Ordering::SeqCst) + 1;
    let secs = if test { POWER_TEST_SECS } else { POWER_SECS };
    let cd = Countdown { gen, mode: mode.clone(), remaining: secs, test, waiting: false, once: once.clone() };
    *rt.power.lock() = Some(cd.clone());
    linfo!("{}", t!("finish.powerStarted", action = power_name(&mode), secs = secs));
    bus::emit(bus::Event::PowerCountdown(cd));
    e.platform.refresh_power();
    e.platform.power_window(true);
    e.platform.notify_power(&power_name(&mode), &t!("finish.powerBody", secs = secs), &t!("finish.cancel"));
    let Some(e) = e.arc() else { return };
    crate::rt::spawn(async move {
        let mut left = secs;
        while left > 0 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            // Lo que se ha lanzado al acabar (copiar a otro disco, avisar) tiene que terminar antes.
            let waiting = !test && e.finish.running.load(Ordering::SeqCst) > 0;
            let mut cur = e.finish.power.lock();
            let Some(c) = cur.as_mut().filter(|c| c.gen == gen) else { return };
            if waiting && c.waiting {
                continue;
            }
            c.waiting = waiting;
            if !waiting {
                left -= 1;
                c.remaining = left;
            }
            bus::emit(bus::Event::PowerCountdown(c.clone()));
        }
        // Lo último antes de apagar, por si en este segundo ha entrado algo en la cola.
        if !test && !e.st.lock().jobs.is_empty() {
            stop_power(&e);
            return;
        }
        *e.finish.power.lock() = None;
        e.platform.power_window(false);
        e.platform.refresh_power();
        if test {
            linfo!("{}", t!("finish.powerTestDone", action = power_name(&mode)));
            return;
        }
        if let Some(id) = once {
            disarm_once(&e, &id);
        }
        linfo!("{}", t!("finish.powerNow", action = power_name(&mode)));
        e.save_queue();
        e.save_history();
        if let Err(err) = e.platform.power_action(&mode) {
            lerror!("{}", t!("finish.error", action = power_name(&mode), error = err));
        }
    });
}

/// Cancela la cuenta atrás porque lo ha pedido el usuario. Devuelve si había una. Si era «Solo esta vez»,
/// se da por gastada.
pub fn cancel_power(e: &Engine) -> bool {
    let Some(cd) = stop_power(e) else { return false };
    if let Some(id) = cd.once {
        disarm_once(e, &id);
    }
    true
}

fn stop_power(e: &Engine) -> Option<Countdown> {
    let cd = e.finish.power.lock().take()?;
    lwarn!("{}", t!("finish.powerCancelled", action = power_name(&cd.mode)));
    bus::emit(bus::Event::PowerCancelled);
    e.platform.power_window(false);
    e.platform.refresh_power();
    Some(cd)
}

/// Acción de energía que se dispara con la cola vacía, si hay una activa.
pub fn armed(s: &Settings) -> Option<&FinishAction> {
    s.finish_actions.iter().find(|a| a.kind == "power" && a.enabled && a.on_queue_empty)
}

/// Activa ("solo esta vez" si no lo estaba) o desactiva el apagado al vaciarse la cola: desde el
/// panel de velocidad y la bandeja.
pub fn set_quick_power(s: &mut Settings, mode: Option<&str>) {
    match mode {
        None => {
            for a in s.finish_actions.iter_mut().filter(|a| a.kind == "power") {
                a.enabled = false;
            }
        }
        Some(mode) => {
            let idx = s
                .finish_actions
                .iter()
                .position(|a| a.kind == "power" && a.enabled)
                .or_else(|| s.finish_actions.iter().position(|a| a.kind == "power" && a.once))
                .or_else(|| s.finish_actions.iter().position(|a| a.kind == "power"));
            let a = match idx {
                Some(i) => &mut s.finish_actions[i],
                None => {
                    s.finish_actions.push(FinishAction {
                        kind: "power".into(),
                        enabled: false,
                        on_complete: false,
                        on_failed: false,
                        ..Default::default()
                    });
                    s.finish_actions.last_mut().expect("acción")
                }
            };
            if !a.enabled {
                a.once = true;
            }
            a.enabled = true;
            a.on_queue_empty = true;
            a.power = mode.to_string();
        }
    }
}

/// Cambia el apagado rápido y lo guarda.
pub fn quick_power(e: &Engine, mode: Option<&str>) {
    change(e, |s| set_quick_power(s, mode));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn action(kind: &str) -> FinishAction {
        FinishAction { kind: kind.into(), ..Default::default() }
    }

    #[test]
    fn requests_for_each_service() {
        let ev = sample_event();
        let mut d = action("discord");
        assert!(request(&d, &ev).is_err());
        d.url = "https://discord.com/api/webhooks/1/abc".into();
        let (url, body) = request(&d, &ev).unwrap();
        assert_eq!(url.as_str(), "https://discord.com/api/webhooks/1/abc");
        assert_eq!(body["embeds"][0]["fields"][0]["value"], ev.name);

        let mut tg = action("telegram");
        tg.token = "123:abc".into();
        assert!(request(&tg, &ev).is_err());
        tg.chat_id = "-1001".into();
        let (url, body) = request(&tg, &ev).unwrap();
        assert_eq!(url.as_str(), "https://api.telegram.org/bot123:abc/sendMessage");
        assert_eq!(body["chat_id"], "-1001");
        assert!(body["text"].as_str().unwrap().contains(&ev.name));

        let mut n = action("ntfy");
        n.topic = "descargas".into();
        let (url, body) = request(&n, &ev).unwrap();
        assert_eq!(url.as_str(), "https://ntfy.sh/");
        assert_eq!(body["topic"], "descargas");

        let mut w = action("webhook");
        w.url = "ftp://x".into();
        assert!(request(&w, &ev).is_err());
        w.url = "http://127.0.0.1:9000/hook".into();
        let (_, body) = request(&w, &ev).unwrap();
        assert_eq!(body["event"], "completed");
        assert_eq!(body["size"], ev.size);
        assert_eq!(body["app"], "Nebula");
    }

    #[test]
    fn message_has_every_field() {
        let mut ev = sample_event();
        ev.event = "failed".into();
        ev.status = "failed".into();
        ev.error = Some("Faltan artículos".into());
        let (_, body) = message(&ev);
        assert_eq!(body.lines().count(), 7, "{}", body);
        assert!(body.contains("Faltan artículos"));
        assert!(body.contains("1 min 35 s"));
        assert_eq!(fmt_duration(3720), "1 h 2 min");
    }

    #[test]
    fn error_details() {
        assert_eq!(error_detail(r#"{"ok":false,"error_code":401,"description":"Unauthorized"}"#), "Unauthorized");
        assert_eq!(error_detail(r#"{"message": "Unknown Webhook", "code": 10015}"#), "Unknown Webhook");
        assert_eq!(error_detail(" texto "), "texto");
    }

    #[test]
    fn waits_asked_by_the_service() {
        assert_eq!(asked_wait(r#"{"message":"You are being rate limited.","retry_after":1.5}"#), Some(1.5));
        assert_eq!(asked_wait(r#"{"ok":false,"error_code":429,"parameters":{"retry_after":14}}"#), Some(14.0));
        assert_eq!(asked_wait("<html>"), None);
    }

    /// Un aviso que no sale por algo pasajero se repite, y el error dice la causa.
    #[tokio::test]
    async fn notifications_say_why_they_fail() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let mut a = action("webhook");
        a.url = format!("http://127.0.0.1:{port}/hook");
        tokio::spawn(async move {
            for answer in ["503 Service Unavailable", "404 Not Found", "200 OK"] {
                let (mut s, _) = l.accept().await.unwrap();
                let mut b = vec![0u8; 8192];
                let _ = s.read(&mut b).await;
                let _ = s.write_all(format!("HTTP/1.1 {answer}\r\nRetry-After: 7\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await;
            }
        });
        let ev = sample_event();
        let Err(Unsent(msg, again)) = notify(&a, &ev).await else { panic!("debería fallar") };
        assert!(msg.contains("503"), "{msg}");
        assert_eq!(again, Some(Duration::from_secs(7)));
        // Un 404 no se arregla solo.
        assert!(matches!(notify(&a, &ev).await, Err(Unsent(_, None))));
        assert!(notify(&a, &ev).await.is_ok());
        let Err(Unsent(msg, again)) = notify(&a, &ev).await else { panic!("ya no escucha nadie") };
        assert!(msg.to_lowercase().contains("refused") || msg.contains("111") || msg.contains("61") || msg.contains("10061"), "{msg}");
        assert_eq!(again, Some(Duration::ZERO));
    }

    #[test]
    fn triggers() {
        let mut a = action("discord");
        a.on_complete = true;
        a.on_failed = false;
        assert!(matches(&a, Trigger::Complete));
        assert!(!matches(&a, Trigger::Failed));
        assert!(!matches(&a, Trigger::QueueEmpty));
        a.enabled = false;
        assert!(!matches(&a, Trigger::Complete));
        // La energía solo con la cola vacía.
        let mut p = action("power");
        p.on_complete = true;
        p.on_queue_empty = true;
        assert!(!matches(&p, Trigger::Complete));
        assert!(matches(&p, Trigger::QueueEmpty));
    }

    #[test]
    fn quick_power_toggle() {
        let mut s = Settings::default();
        set_quick_power(&mut s, Some("hibernate"));
        let a = armed(&s).unwrap();
        assert!(a.once && a.power == "hibernate" && !a.on_complete);
        set_quick_power(&mut s, Some("sleep"));
        assert_eq!(s.finish_actions.len(), 1);
        assert_eq!(armed(&s).unwrap().power, "sleep");
        set_quick_power(&mut s, None);
        assert!(armed(&s).is_none());
        // Una acción fija (no "solo esta vez") que ya estaba activa se queda así.
        s.finish_actions[0].once = false;
        s.finish_actions[0].enabled = true;
        set_quick_power(&mut s, Some("shutdown"));
        assert!(!armed(&s).unwrap().once);
    }

    #[test]
    fn secrets_are_encrypted_on_disk() {
        let dir = std::env::temp_dir().join(format!("nebula-finish-{}", crate::util::new_id()));
        let paths = crate::config::AppPaths { data: dir.clone(), nzb: dir.join("nzb"), logs: dir.join("logs"), tools: dir.join("tools") };
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = Settings::default();
        let mut tg = action("telegram");
        tg.token = "123:secreto".into();
        let mut d = action("discord");
        d.url = "https://discord.com/api/webhooks/1/secreto".into();
        s.finish_actions = vec![tg, d];
        s.save(&paths).unwrap();
        let raw = std::fs::read_to_string(paths.config_file()).unwrap();
        assert!(!raw.contains("secreto"), "{}", raw);
        let crate::store::Stored::Ok(back) = Settings::load(&paths) else { panic!("no se lee") };
        assert_eq!(back.finish_actions[0].token, "123:secreto");
        assert_eq!(back.finish_actions[1].url, "https://discord.com/api/webhooks/1/secreto");
        assert!(back.finish_actions[0].token_enc.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn script_gets_env_and_times_out() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = std::env::temp_dir().join(format!("nebula-script-{}", crate::util::new_id()));
            std::fs::create_dir_all(&dir).unwrap();
            let out = dir.join("out.txt");
            let script = dir.join("fin.sh");
            std::fs::write(&script, format!("#!/bin/sh\necho \"$NEBULA_NAME|$NEBULA_STATUS|$NEBULA_SIZE|$NEBULA_STAGE\" > '{}'\n", out.display())).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            let mut a = action("script");
            a.path = script.to_string_lossy().to_string();
            let ev = sample_event();
            run(&a, &ev).await.unwrap();
            let got = std::fs::read_to_string(&out).unwrap();
            assert_eq!(got.trim(), format!("{}|completed|{}|", ev.name, ev.size));

            std::fs::write(&script, "#!/bin/sh\nsleep 5\n").unwrap();
            a.timeout_secs = 1;
            let start = std::time::Instant::now();
            assert!(run(&a, &ev).await.is_err());
            assert!(start.elapsed() < Duration::from_secs(4));

            // Al pasarse del tiempo se para también lo que haya lanzado, aunque no haga caso a la primera.
            let alive = dir.join("vivo.txt");
            std::fs::write(&script, format!("#!/bin/sh\ntrap '' TERM\n(trap '' TERM; while true; do date +%s%N > '{}'; sleep 0.1; done) &\nwait\n", alive.display())).unwrap();
            assert!(run(&a, &ev).await.is_err());
            tokio::time::sleep(Duration::from_millis(300)).await;
            let before = std::fs::read_to_string(&alive).unwrap();
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert_eq!(std::fs::read_to_string(&alive).unwrap(), before, "sigue en marcha");

            std::fs::write(&script, "#!/bin/sh\necho roto >&2\nexit 3\n").unwrap();
            let err = run(&a, &ev).await.unwrap_err();
            assert!(err.contains('3') && err.contains("roto"), "{}", err);

            // Si deja algo en marcha a propósito, no se espera a que acabe.
            a.timeout_secs = 20;
            std::fs::write(&script, "#!/bin/sh\nsleep 8 &\nexit 0\n").unwrap();
            let start = std::time::Instant::now();
            run(&a, &ev).await.unwrap();
            assert!(start.elapsed() < Duration::from_secs(5));
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
