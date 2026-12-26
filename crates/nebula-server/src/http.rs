// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Rutas HTTP del servidor, todas en un mismo puerto:
//! - `/` y lo demás: la interfaz (Svelte), embebida en el ejecutable.
//! - `/api/v1/auth…`: estado del acceso, primer arranque, entrar y salir.
//! - `/api/v1/invoke/<comando>`: los comandos de la interfaz (ver rpc.rs).
//! - `/api/v1/events` (WebSocket) y `/api/v1/events/sse`: los eventos del motor.
//! - `/api`, `/sabnzbd/api`, `/newznab/api`: las APIs Newznab y SABnzbd (Sonarr, Radarr…).
//! - `/health`: para Docker y los monitores.
//!
//! La sesión se comprueba en `signed_in`, antes de leer el cuerpo de la petición. Las cookies no
//! distinguen puertos, así que otra web del mismo equipo manda también la de Nebula: por eso las órdenes
//! tienen que llevar algo que una página ajena no puede poner sin permiso (JSON o una cabecera propia), y
//! los eventos, un token que solo puede leer la interfaz.
use crate::auth::{self, Auth, Throttle};
use crate::listen::Capped;
use axum::body::{Body, Bytes};
use axum::extract::connect_info::Connected;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Extension, Path, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::serve::IncomingStream;
use axum::{Json, Router};
use nebula_core::engine::Engine;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::Semaphore;

/// Como la API propia: un NZB subido por SABnzbd o desde la interfaz puede ser grande.
const MAX_BODY: usize = 100 * 1024 * 1024;

/// Una contraseña y un nombre no necesitan más.
const MAX_LOGIN: usize = 16 * 1024;

pub struct AppState {
    pub engine: Arc<Engine>,
    pub auth: Arc<Auth>,
    throttle: Throttle,
    /// Contraseñas que se comprueban a la vez: cada una gasta un núcleo y 19 MB.
    hashing: Semaphore,
    /// Subidas a la API sin la clave por delante: de una en una.
    strangers: Semaphore,
    /// Webs que pueden mostrar Nebula dentro de la suya (`frame-ancestors`).
    frames: String,
}

impl AppState {
    pub fn new(engine: Arc<Engine>, auth: Auth, frames: &str) -> Self {
        Self { engine, auth: Arc::new(auth), throttle: Throttle::default(), hashing: Semaphore::new(2), strangers: Semaphore::new(1), frames: frames.trim().to_string() }
    }
}

type S = Arc<AppState>;

/// Dirección de quien se conecta.
#[derive(Clone, Copy)]
pub struct Peer(pub SocketAddr);

impl Connected<IncomingStream<'_, Capped>> for Peer {
    fn connect_info(s: IncomingStream<'_, Capped>) -> Self {
        Peer(*s.remote_addr())
    }
}

pub fn router(state: S) -> Router {
    let private = Router::new()
        .route("/api/v1/invoke/{cmd}", post(invoke))
        .route("/api/v1/events", get(events_ws))
        .route("/api/v1/events/sse", get(events_sse))
        .route_layer(middleware::from_fn_with_state(state.clone(), signed_in))
        .layer(DefaultBodyLimit::max(MAX_BODY));
    Router::new()
        .route("/health", get(health))
        .route("/api/v1/auth", get(auth_status))
        .route("/api/v1/auth/setup", post(auth_setup))
        .route("/api/v1/auth/login", post(auth_login))
        .route("/api/v1/auth/logout", post(auth_logout))
        .layer(DefaultBodyLimit::max(MAX_LOGIN))
        .merge(private)
        .route("/api", any(compat))
        .route("/api/", any(compat))
        .route("/sabnzbd", any(compat))
        .route("/sabnzbd/api", any(compat))
        .route("/newznab", any(compat))
        .route("/newznab/api", any(compat))
        .fallback(ui)
        .layer(middleware::from_fn_with_state(state.clone(), protect))
        .with_state(state)
}

/// Cabeceras de seguridad de todas las respuestas.
async fn protect(State(st): State<S>, req: Request, next: Next) -> Response {
    let own_api = req.uri().path().starts_with("/api/v1/");
    let mut r = next.run(req).await;
    let h = r.headers_mut();
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    let policy = format!(
        "default-src 'self'; img-src 'self' data: blob:; font-src 'self' data:; style-src 'self' 'unsafe-inline'; connect-src 'self' ws: wss:; object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors {}",
        st.frames
    );
    if let Ok(v) = HeaderValue::from_str(&policy) {
        h.insert(header::CONTENT_SECURITY_POLICY, v);
    }
    if own_api {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    r
}

fn error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

/// Con qué se ha entrado.
#[derive(Clone)]
enum Who {
    /// La interfaz, con su cookie.
    Page(String),
    /// La clave de administración (CLI, scripts).
    Key,
}

fn cookie(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::COOKIE).and_then(|v| v.to_str().ok()).and_then(|h| auth::cookie_value(h, auth::COOKIE))
}

/// Sesión de la interfaz (cookie) o la clave de administración en `X-Api-Key` (CLI, scripts). La
/// API key de Sonarr y Radarr no vale: desde aquí se ven las contraseñas, se cambian los ajustes y
/// se eligen programas que ejecutar, y esa clave viaja en cada enlace de descarga.
fn authorize(st: &AppState, headers: &HeaderMap) -> Result<Who, Response> {
    if let Some(c) = cookie(headers).filter(|c| st.auth.verify(c)) {
        return Ok(Who::Page(c.to_string()));
    }
    let given = headers.get("x-api-key").and_then(|v| v.to_str().ok()).unwrap_or("").trim();
    if auth::same_key(given, &st.auth.admin_key()) {
        return Ok(Who::Key);
    }
    let limited = auth::same_key(given, st.engine.settings.read().api_key.trim());
    Err(error(StatusCode::UNAUTHORIZED, if limited { t!("server.auth.limitedKey") } else { t!("server.auth.required") }))
}

/// ¿Puede haberla mandado otra página del mismo equipo? Sin el permiso del servidor, el navegador no le
/// deja mandar JSON ni cabeceras propias.
fn forged(headers: &HeaderMap, method: &Method) -> bool {
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
    if matches!(text("sec-fetch-site").as_str(), "same-site" | "cross-site") {
        return true;
    }
    method == Method::POST && !text("content-type").starts_with("application/json") && !headers.contains_key("x-name")
}

/// Deja pasar solo con la sesión abierta. Va antes de recibir el cuerpo.
async fn signed_in(State(st): State<S>, mut req: Request, next: Next) -> Response {
    let who = match authorize(&st, req.headers()) {
        Ok(w) => w,
        Err(no) => return no,
    };
    if matches!(who, Who::Page(_)) && forged(req.headers(), req.method()) {
        return error(StatusCode::FORBIDDEN, t!("server.auth.forged"));
    }
    req.extensions_mut().insert(who);
    next.run(req).await
}

/// Con HTTPS por delante, la cookie solo viaja por él.
fn session_cookie(value: &str, max_age: u64, headers: &HeaderMap) -> HeaderValue {
    let https = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()).is_some_and(|v| v.trim().eq_ignore_ascii_case("https"));
    HeaderValue::from_str(&format!("{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{}", auth::COOKIE, value, max_age, if https { "; Secure" } else { "" }))
        .unwrap_or_else(|_| HeaderValue::from_static(""))
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok", "version": nebula_core::VERSION }))
}

// ---- Acceso ----

async fn auth_status(State(st): State<S>, headers: HeaderMap) -> Json<Value> {
    let who = authorize(&st, &headers).ok().filter(|_| !st.auth.needs_setup());
    Json(json!({
        "needsSetup": st.auth.needs_setup(),
        "user": who.as_ref().map(|_| st.auth.username()),
        // Para abrir los eventos: otra web no puede leer esta respuesta.
        "eventsToken": match &who { Some(Who::Page(c)) => st.auth.page_token(c), _ => None },
        "minPassword": auth::MIN_PASSWORD,
        "version": nebula_core::VERSION,
    }))
}

#[derive(Deserialize)]
struct Credentials {
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
    /// Al crear el usuario: el código que sale en el registro del servidor.
    #[serde(default)]
    code: String,
}

fn logged_in(st: &AppState, headers: &HeaderMap) -> Response {
    let Some(cookie) = st.auth.issue() else { return error(StatusCode::INTERNAL_SERVER_ERROR, t!("err.internal")) };
    let mut r = Json(json!({ "user": st.auth.username() })).into_response();
    r.headers_mut().insert(header::SET_COOKIE, session_cookie(&cookie, auth::SESSION_SECS, headers));
    r
}

/// Comprueba algo que se puede adivinar probando (la contraseña, el código). Cada dirección tiene su turno,
/// y un fallo tarda en contestarse.
async fn guess(st: &S, from: IpAddr, check: impl FnOnce(&Auth) -> bool + Send + 'static) -> Result<bool, Response> {
    let slow = || error(StatusCode::TOO_MANY_REQUESTS, t!("server.auth.slowDown"));
    let mut attempt = st.throttle.enter(from).await.ok_or_else(slow)?;
    let good = heavy(st, check).await;
    if good {
        attempt.good();
    } else {
        lwarn!("{}", t!("log.server.badLogin", from = from));
        let wait = attempt.bad();
        tokio::time::sleep(wait).await;
    }
    Ok(good)
}

/// Lo que gasta mucho procesador (argon2) no puede ir en los hilos que descargan.
async fn heavy<T: Send + 'static>(st: &S, f: impl FnOnce(&Auth) -> T + Send + 'static) -> T {
    let _turn = st.hashing.acquire().await.expect("semáforo");
    let auth = st.auth.clone();
    tokio::task::spawn_blocking(move || f(&auth)).await.expect("argon2")
}

/// Primer arranque: crea el usuario, con el código del registro. Solo mientras no exista ninguno.
async fn auth_setup(State(st): State<S>, ConnectInfo(Peer(peer)): ConnectInfo<Peer>, headers: HeaderMap, Json(c): Json<Credentials>) -> Response {
    if !st.auth.needs_setup() {
        return error(StatusCode::FORBIDDEN, t!("server.auth.alreadySetup"));
    }
    let code = c.code.clone();
    match guess(&st, peer.ip(), move |a| a.is_setup_code(&code)).await {
        Ok(true) => {}
        Ok(false) => return error(StatusCode::FORBIDDEN, t!("server.auth.badCode")),
        Err(no) => return no,
    }
    // Con el código no basta: dos a la vez crearían dos usuarios, y el segundo se quedaría con todo.
    let made = heavy(&st, move |a| if a.needs_setup() { a.set(&c.username, &c.password).map(|_| true) } else { Ok(false) }).await;
    match made {
        Err(e) => error(StatusCode::BAD_REQUEST, e),
        Ok(false) => error(StatusCode::FORBIDDEN, t!("server.auth.alreadySetup")),
        Ok(true) => {
            linfo!("{}", t!("log.server.userCreated", user = st.auth.username()));
            logged_in(&st, &headers)
        }
    }
}

async fn auth_login(State(st): State<S>, ConnectInfo(Peer(peer)): ConnectInfo<Peer>, headers: HeaderMap, Json(c): Json<Credentials>) -> Response {
    match guess(&st, peer.ip(), move |a| a.check(&c.username, &c.password)).await {
        Ok(true) => logged_in(&st, &headers),
        Ok(false) => error(StatusCode::UNAUTHORIZED, t!("server.auth.bad")),
        Err(no) => no,
    }
}

async fn auth_logout(State(st): State<S>, headers: HeaderMap) -> Response {
    if let Some(c) = cookie(&headers) {
        if forged(&headers, &Method::POST) {
            return error(StatusCode::FORBIDDEN, t!("server.auth.forged"));
        }
        if let Err(e) = st.auth.close(c) {
            lerror!("{}", e);
        }
    }
    let mut r = Json(json!({})).into_response();
    r.headers_mut().insert(header::SET_COOKIE, session_cookie("", 0, &headers));
    r
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PasswordChange {
    #[serde(default)]
    current: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
}

// ---- Comandos ----

async fn invoke(State(st): State<S>, ConnectInfo(Peer(peer)): ConnectInfo<Peer>, Path(cmd): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    let e = &st.engine;
    let res = match cmd.as_str() {
        // El .nzb llega tal cual en el cuerpo, con el nombre en `x-name` (como en la app).
        "import_nzb" => {
            let name = headers.get("x-name").and_then(|v| v.to_str().ok()).map(nebula_core::util::percent_decode).unwrap_or_default();
            e.import_nzb(&name, &body).map(Value::from)
        }
        "auth_change" => match serde_json::from_slice::<PasswordChange>(&body) {
            Ok(c) => {
                let (user, current) = (st.auth.username(), c.current);
                match guess(&st, peer.ip(), move |a| a.check(&user, &current)).await {
                    Err(no) => return no,
                    Ok(false) => Err(t!("server.auth.badCurrent")),
                    Ok(true) => {
                        let user = if c.username.trim().is_empty() { st.auth.username() } else { c.username };
                        match heavy(&st, move |a| a.set(&user, &c.password)).await {
                            Ok(()) => return logged_in(&st, &headers),
                            Err(e) => Err(e),
                        }
                    }
                }
            }
            Err(err) => Err(err.to_string()),
        },
        "auth_admin_key" => Ok(Value::from(st.auth.admin_key())),
        "auth_renew_admin_key" => st.auth.renew_admin_key().map(Value::from),
        _ => {
            let args: Value = if body.is_empty() { Value::Null } else { serde_json::from_slice(&body).unwrap_or(Value::Null) };
            crate::rpc::call(e, &cmd, &args).await
        }
    };
    match res {
        Ok(v) => Json(v).into_response(),
        Err(msg) => error(StatusCode::BAD_REQUEST, msg),
    }
}

// ---- Eventos ----

/// Si con estas cabeceras se seguiría entrando. Se mira cuando cambia alguna clave o se cierra una sesión, y
/// de vez en cuando por si ha caducado.
fn still_in(st: &AppState, headers: &HeaderMap) -> bool {
    authorize(st, headers).is_ok()
}

#[derive(Deserialize)]
struct EventsQuery {
    #[serde(default)]
    token: String,
}

async fn events_ws(State(st): State<S>, Extension(who): Extension<Who>, headers: HeaderMap, uri: Uri, ws: WebSocketUpgrade) -> Response {
    // Un navegador deja abrir un WebSocket a cualquier página, con las cookies: hace falta el token.
    if let Who::Page(cookie) = &who {
        let given = axum::extract::Query::<EventsQuery>::try_from_uri(&uri).map(|q| q.0.token).unwrap_or_default();
        if !st.auth.page_token(cookie).is_some_and(|t| auth::same_key(&given, &t)) {
            return error(StatusCode::FORBIDDEN, t!("server.auth.forged"));
        }
    }
    // La interfaz no manda nada por aquí.
    ws.max_message_size(16 * 1024).on_upgrade(move |socket| forward_ws(socket, st, headers))
}

async fn forward_ws(mut socket: WebSocket, st: S, headers: HeaderMap) {
    let mut rx = nebula_core::bus::subscribe();
    let mut changes = st.auth.changes();
    let mut tick = tokio::time::interval(Duration::from_secs(30));
    let mut heard = Instant::now();
    loop {
        let out = tokio::select! {
            ev = rx.recv() => match ev {
                Ok(ev) => serde_json::to_string(&ev).unwrap_or_default(),
                // Se han perdido eventos: que la interfaz vuelva a pedirlo todo.
                Err(RecvError::Lagged(_)) => json!({ "event": "reconnected", "payload": null }).to_string(),
                Err(RecvError::Closed) => break,
            },
            _ = changes.changed() => {
                if still_in(&st, &headers) {
                    continue;
                }
                break;
            }
            _ = tick.tick() => {
                // El navegador contesta solo a los pings: si no, es que ya no está.
                if heard.elapsed() > Duration::from_secs(100) || !still_in(&st, &headers) {
                    break;
                }
                if socket.send(Message::Ping(Bytes::new())).await.is_err() {
                    break;
                }
                continue;
            }
            msg = socket.recv() => match msg {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {
                    heard = Instant::now();
                    continue;
                }
            },
        };
        if socket.send(Message::Text(out.into())).await.is_err() {
            break;
        }
    }
    let _ = socket.send(Message::Close(None)).await;
}

async fn events_sse(State(st): State<S>, headers: HeaderMap) -> Response {
    let rx = nebula_core::bus::subscribe();
    let changes = st.auth.changes();
    let stream = futures_util::stream::unfold((rx, changes, st, headers), |(mut rx, mut changes, st, headers)| async move {
        loop {
            let (name, data) = tokio::select! {
                ev = rx.recv() => match ev {
                    Ok(ev) => (ev.name(), serde_json::to_string(&ev.payload()).unwrap_or_default()),
                    Err(RecvError::Lagged(_)) => ("reconnected", "null".into()),
                    Err(RecvError::Closed) => return None,
                },
                _ = changes.changed() => {
                    if still_in(&st, &headers) {
                        continue;
                    }
                    return None;
                }
            };
            let item: Result<SseEvent, Infallible> = Ok(SseEvent::default().event(name).data(data));
            return Some((item, (rx, changes, st, headers)));
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::default()).into_response()
}

// ---- APIs Newznab y SABnzbd ----

async fn compat(State(st): State<S>, ConnectInfo(Peer(peer)): ConnectInfo<Peer>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let (method, uri, headers) = (parts.method, parts.uri, parts.headers);
    let query = uri.query().unwrap_or("");
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let body = if !st.engine.settings.read().api_enabled {
        Bytes::new()
    } else {
        // Un programa conocido puede subir varios NZB a la vez. A los demás se les atiende de uno en uno.
        let length: Option<usize> = text("content-length").and_then(|v| v.trim().parse().ok());
        let small = length.is_some_and(|l| l <= 64 * 1024) || (length.is_none() && text("transfer-encoding").is_none());
        let receive = async {
            let _alone = match small || nebula_core::api::key_first(&st.engine, query, text("x-api-key")) {
                true => None,
                false => st.strangers.acquire().await.ok(),
            };
            axum::body::to_bytes(body, MAX_BODY).await
        };
        match tokio::time::timeout(Duration::from_secs(300), receive).await {
            Ok(Ok(b)) => b,
            Ok(Err(_)) => return error(StatusCode::PAYLOAD_TOO_LARGE, "Payload Too Large"),
            Err(_) => return error(StatusCode::REQUEST_TIMEOUT, "Request Timeout"),
        }
    };
    let hs: Vec<(String, String)> = headers.iter().filter_map(|(k, v)| Some((k.as_str().to_string(), v.to_str().ok()?.to_string()))).collect();
    let r = nebula_core::api::handle_http(&st.engine, method.as_str(), uri.path(), query, hs, &body, peer.ip()).await;
    let mut resp = Response::builder()
        .status(StatusCode::from_u16(r.status).unwrap_or(StatusCode::OK))
        .header(header::CONTENT_TYPE, r.content_type)
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*");
    for (k, v) in r.headers {
        resp = resp.header(k, v);
    }
    let body = if method == Method::HEAD { Body::empty() } else { Body::from(r.body) };
    resp.body(body).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

// ---- Interfaz ----

#[derive(rust_embed::Embed)]
#[folder = "$CARGO_MANIFEST_DIR/../../dist"]
#[allow_missing = true]
struct Ui;

const NO_UI: &str = "<!doctype html><meta charset=utf-8><title>Nebula</title><body style=\"font-family:sans-serif;background:#0a0b10;color:#eee;padding:2em\"><h1>Nebula</h1><p>This build has no web interface. Run <code>npm run build</code> and build nebula-server again.</p><p>The APIs work: <a style=\"color:#9ad\" href=\"/health\">/health</a>.</p>";

async fn ui(uri: Uri, headers: HeaderMap) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    let gzip = headers.get(header::ACCEPT_ENCODING).and_then(|v| v.to_str().ok()).is_some_and(takes_gzip);
    if let Some(r) = ui_file(path, gzip) {
        return r;
    }
    // Rutas de la aplicación (sin extensión): la página principal.
    if !path.rsplit('/').next().unwrap_or("").contains('.') {
        return ui_file("index.html", gzip).unwrap_or_else(|| ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], NO_UI).into_response());
    }
    StatusCode::NOT_FOUND.into_response()
}

fn takes_gzip(accept: &str) -> bool {
    accept.split(',').any(|x| {
        let mut parts = x.split(';').map(str::trim);
        parts.next().is_some_and(|name| name.eq_ignore_ascii_case("gzip")) && !parts.any(|p| matches!(p, "q=0" | "q=0.0" | "q=0.00" | "q=0.000"))
    })
}

fn ui_file(path: &str, gzip: bool) -> Option<Response> {
    let f = Ui::get(path)?;
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    // Los archivos de assets/ llevan un hash en el nombre: no cambian nunca.
    let cache = if path.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-cache" };
    let text = mime.type_() == "text" || mime.as_ref().contains("javascript") || mime.as_ref().contains("json") || mime.as_ref().contains("svg");
    let mut r = if gzip && text && f.data.len() > 1024 {
        let mut r = packed(f.metadata.sha256_hash(), &f.data).into_response();
        r.headers_mut().insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        r
    } else {
        f.data.into_owned().into_response()
    };
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_str(mime.as_ref()).ok()?);
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    h.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    Some(r)
}

/// Cada archivo se comprime una vez, la primera que se pide.
fn packed(hash: [u8; 32], data: &[u8]) -> Bytes {
    static DONE: LazyLock<Mutex<HashMap<[u8; 32], Bytes>>> = LazyLock::new(Default::default);
    if let Some(b) = DONE.lock().get(&hash) {
        return b.clone();
    }
    let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    // Escribir en memoria no falla.
    let _ = std::io::Write::write_all(&mut out, data);
    let b = Bytes::from(out.finish().unwrap_or_default());
    DONE.lock().insert(hash, b.clone());
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::connect_info::MockConnectInfo;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use nebula_core::config::{AppPaths, Settings};
    use tower::ServiceExt;

    fn app() -> (Router, Arc<AppState>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("nebula-server-{}", uuid::Uuid::new_v4()));
        let paths = AppPaths::with(dir.clone(), dir.join("tools"));
        let settings = Settings { api_key: "clave123".into(), api_enabled: true, ..Default::default() };
        let engine = Engine::new(Arc::new(nebula_core::Headless), paths, settings);
        let st = Arc::new(AppState::new(engine, Auth::load(&dir).unwrap(), "'self'"));
        let r = router(st.clone()).layer(MockConnectInfo(Peer(SocketAddr::from(([127, 0, 0, 1], 9)))));
        (r, st, dir)
    }

    const JSON: (&str, &str) = ("content-type", "application/json");

    /// Crea el usuario «admin» y devuelve su cookie.
    async fn sign_up(r: &Router, st: &AppState) -> String {
        let body = json!({ "username": "admin", "password": "contraseña segura", "code": st.auth.setup_code() }).to_string();
        let (s, h, v) = send(r, "POST", "/api/v1/auth/setup", &[JSON], &body).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        given_cookie(&h)
    }

    fn given_cookie(h: &HeaderMap) -> String {
        h.get(header::SET_COOKIE).unwrap().to_str().unwrap().split(';').next().unwrap().to_string()
    }

    async fn send(r: &Router, method: &str, uri: &str, headers: &[(&str, &str)], body: &str) -> (StatusCode, HeaderMap, Value) {
        let mut b = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let resp = r.clone().oneshot(b.body(Body::from(body.to_string())).unwrap()).await.unwrap();
        let (parts, body) = resp.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes();
        (parts.status, parts.headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    #[test]
    fn who_takes_gzip() {
        for (accept, yes) in [("gzip, deflate, br", true), ("br;q=1.0, GZIP;q=0.8", true), ("identity", false), ("gzip;q=0, br", false), ("", false)] {
            assert_eq!(takes_gzip(accept), yes, "{accept}");
        }
        let packed = packed([1; 32], &b"hola ".repeat(1000));
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&packed[..]), &mut out).unwrap();
        assert!(packed.len() < 200 && out.len() == 5000);
    }

    #[tokio::test]
    async fn setup_login_and_invoke() {
        let (r, st, dir) = app();
        let json_ct = JSON;
        let (s, _, v) = send(&r, "GET", "/health", &[], "").await;
        assert_eq!((s, v["status"].as_str()), (StatusCode::OK, Some("ok")));
        let (_, _, v) = send(&r, "GET", "/api/v1/auth", &[], "").await;
        assert_eq!(v["needsSetup"], true);
        // Sin usuario no hay comandos.
        let (s, _, _) = send(&r, "POST", "/api/v1/invoke/get_queue", &[], "").await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        // El primero que llega no se queda con el servidor: hace falta el código de su registro.
        for code in ["", "AAAAA-AAAAA"] {
            let body = json!({ "username": "intruso", "password": "contraseña segura", "code": code }).to_string();
            let (s, _, _) = send(&r, "POST", "/api/v1/auth/setup", &[json_ct], &body).await;
            assert_eq!(s, StatusCode::FORBIDDEN);
        }
        assert!(st.auth.needs_setup());
        // Primer arranque: crea el usuario y deja la sesión abierta.
        let cookie = sign_up(&r, &st).await;
        assert!(st.auth.setup_code().is_empty());
        // Otra vez no se puede.
        let (s, _, _) = send(&r, "POST", "/api/v1/auth/setup", &[json_ct], r#"{"username":"x","password":"otra contraseña"}"#).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, v) = send(&r, "POST", "/api/v1/invoke/get_queue", &[("cookie", &cookie), json_ct], "").await;
        assert_eq!(s, StatusCode::OK);
        assert!(v["jobs"].is_array());
        let (_, _, v) = send(&r, "GET", "/api/v1/auth", &[("cookie", &cookie)], "").await;
        assert_eq!(v["user"], "admin");
        // Con la clave de administración también (CLI, scripts); con la API key de Sonarr, que viaja
        // en cada enlace de descarga, no se ven los ajustes ni se cambia nada.
        let admin = st.auth.admin_key();
        let (s, _, _) = send(&r, "POST", "/api/v1/invoke/get_history", &[("x-api-key", &admin)], "").await;
        assert_eq!(s, StatusCode::OK);
        for (key, msg) in [("mala", t!("server.auth.required")), ("", t!("server.auth.required")), ("clave123", t!("server.auth.limitedKey"))] {
            for cmd in ["get_settings", "save_settings", "patch_settings", "finish_test", "auth_admin_key"] {
                let (s, _, v) = send(&r, "POST", &format!("/api/v1/invoke/{}", cmd), &[("x-api-key", key)], "").await;
                assert_eq!((s, v["error"].as_str()), (StatusCode::UNAUTHORIZED, Some(msg.as_str())), "{} con «{}»", cmd, key);
            }
            let (s, _, _) = send(&r, "GET", "/api/v1/events/sse", &[("x-api-key", key)], "").await;
            assert_eq!(s, StatusCode::UNAUTHORIZED);
        }
        // Se puede cambiar, y la de antes deja de valer.
        let (_, _, v) = send(&r, "POST", "/api/v1/invoke/auth_renew_admin_key", &[("cookie", &cookie), json_ct], "").await;
        assert_eq!(v.as_str(), Some(st.auth.admin_key().as_str()));
        let (s, _, _) = send(&r, "POST", "/api/v1/invoke/get_history", &[("x-api-key", &admin)], "").await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        // Argumentos en camelCase como en la app, y errores con su texto.
        let (s, _, v) = send(&r, "POST", "/api/v1/invoke/remove_job", &[("cookie", &cookie), json_ct], r#"{"id":"nada","deleteFiles":true}"#).await;
        assert_eq!((s, v), (StatusCode::OK, Value::Null));
        let (s, _, v) = send(&r, "POST", "/api/v1/invoke/no_existe", &[("cookie", &cookie), json_ct], "").await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(v["error"].as_str().unwrap().contains("no_existe"));
        // Un .nzb subido llega a incoming/ con su nombre.
        let (s, _, v) = send(&r, "POST", "/api/v1/invoke/import_nzb", &[("cookie", &cookie), ("x-name", "Mi%20serie.nzb")], "<nzb/>").await;
        assert_eq!(s, StatusCode::OK);
        assert!(v.as_str().unwrap().ends_with("Mi serie.nzb"));
        // Entrar con la contraseña equivocada / buena.
        let (s, _, _) = send(&r, "POST", "/api/v1/auth/login", &[json_ct], r#"{"username":"admin","password":"mal"}"#).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let (s, h, _) = send(&r, "POST", "/api/v1/auth/login", &[json_ct], r#"{"username":"ADMIN","password":"contraseña segura"}"#).await;
        assert_eq!(s, StatusCode::OK);
        assert!(h.get(header::SET_COOKIE).unwrap().to_str().unwrap().contains("HttpOnly"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn compat_apis_on_the_same_port() {
        let (r, st, dir) = app();
        let (s, _, v) = send(&r, "GET", "/sabnzbd/api?mode=version", &[], "").await;
        assert_eq!((s, v["version"].as_str()), (StatusCode::OK, Some(nebula_core::sab::SAB_VERSION)));
        let (_, _, v) = send(&r, "GET", "/api?mode=queue&apikey=mala", &[], "").await;
        assert_eq!(v["error"], "API Key Incorrect");
        let (s, _, v) = send(&r, "GET", "/api?mode=queue&apikey=clave123", &[], "").await;
        assert_eq!(s, StatusCode::OK);
        assert!(v["queue"]["slots"].is_array());
        // Desactivada en los ajustes, no contesta a nada.
        st.engine.settings.write().api_enabled = false;
        let (_, _, v) = send(&r, "GET", "/api?mode=queue&apikey=clave123", &[], "").await;
        assert_eq!(v["error"], "API disabled");
        st.engine.settings.write().api_enabled = true;
        // La clave de administración es solo para /api/v1.
        let (_, _, v) = send(&r, "GET", &format!("/api?mode=queue&apikey={}", st.auth.admin_key()), &[], "").await;
        assert_eq!(v["error"], "API Key Incorrect");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn other_sites_cannot_use_the_session() {
        let (r, st, dir) = app();
        let cookie = sign_up(&r, &st).await;
        let c = ("cookie", cookie.as_str());
        // Lo que puede mandar una página de otro puerto del mismo equipo: la cookie va, pero sin JSON.
        for ct in ["text/plain", "application/x-www-form-urlencoded", "multipart/form-data; boundary=x"] {
            let (s, _, _) = send(&r, "POST", "/api/v1/invoke/clear_history", &[c, ("content-type", ct)], "{}").await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{ct}");
        }
        let (s, _, _) = send(&r, "POST", "/api/v1/invoke/clear_history", &[c, JSON, ("sec-fetch-site", "same-site")], "{}").await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, _) = send(&r, "POST", "/api/v1/invoke/clear_history", &[c, JSON, ("sec-fetch-site", "same-origin")], "{}").await;
        assert_eq!(s, StatusCode::OK);
        // Y no la puede meter en un marco ni saber de dónde viene un enlace.
        let (_, h, _) = send(&r, "GET", "/", &[], "").await;
        assert!(h.get("content-security-policy").unwrap().to_str().unwrap().ends_with("frame-ancestors 'self'"));
        assert_eq!(h.get("referrer-policy").unwrap(), "same-origin");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn nothing_is_received_without_a_session() {
        let (r, st, dir) = app();
        sign_up(&r, &st).await;
        // Un cuerpo que no acaba nunca: si se leyera antes de mirar la sesión, esto no volvería.
        let endless = || Body::from_stream(futures_util::stream::pending::<Result<Bytes, Infallible>>());
        let ask = |uri: &str| Request::builder().method("POST").uri(uri).header("content-type", "application/json").body(endless()).unwrap();
        let resp = tokio::time::timeout(Duration::from_secs(5), r.clone().oneshot(ask("/api/v1/invoke/save_settings"))).await.unwrap().unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        // Entrar no admite más de lo que ocupa una contraseña.
        let (s, _, _) = send(&r, "POST", "/api/v1/auth/login", &[JSON], &format!("{{\"username\":\"{}\"}}", "x".repeat(MAX_LOGIN))).await;
        assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn signing_out_ends_the_session_everywhere() {
        let (r, st, dir) = app();
        let one = sign_up(&r, &st).await;
        let (_, h, _) = send(&r, "POST", "/api/v1/auth/login", &[JSON], r#"{"username":"admin","password":"contraseña segura"}"#).await;
        let two = given_cookie(&h);
        assert_ne!(one, two);
        let works = |c: String| {
            let r = r.clone();
            async move { send(&r, "POST", "/api/v1/invoke/get_history", &[("cookie", &c), JSON], "").await.0 == StatusCode::OK }
        };
        assert!(works(one.clone()).await && works(two.clone()).await);
        let changes = st.auth.changes();
        send(&r, "POST", "/api/v1/auth/logout", &[("cookie", &one), JSON], "").await;
        // La cookie copiada ya no vale (tampoco tras reiniciar), y los eventos abiertos se enteran. La otra sigue.
        assert!(changes.has_changed().unwrap());
        assert!(!works(one.clone()).await && works(two.clone()).await);
        assert!(!Auth::load(&dir).unwrap().verify(one.split_once('=').unwrap().1));
        // Cambiar la contraseña las cierra todas menos la que la cambia.
        let body = r#"{"current":"contraseña segura","password":"otra contraseña"}"#;
        let (s, h, v) = send(&r, "POST", "/api/v1/invoke/auth_change", &[("cookie", &two), JSON], body).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert!(!works(two).await && works(given_cookie(&h)).await);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Los eventos, con un servidor de verdad: hace falta el token, y se cortan al salir.
    #[tokio::test]
    async fn events_need_the_page_token_and_stop_when_signing_out() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (r, st, dir) = app();
        let cookie = sign_up(&r, &st).await;
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let app = router(st.clone()).into_make_service_with_connect_info::<Peer>();
        tokio::spawn(async move { axum::serve(Capped::new(l), app).await });
        let open = |token: String| {
            let cookie = cookie.clone();
            async move {
                let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
                let head = format!("GET /api/v1/events?token={token} HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n");
                s.write_all(head.as_bytes()).await.unwrap();
                let mut b = vec![0u8; 4096];
                let n = s.read(&mut b).await.unwrap();
                (s, String::from_utf8_lossy(&b[..n]).to_string())
            }
        };
        let (_, answer) = open(String::new()).await;
        assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
        let (_, _, v) = send(&r, "GET", "/api/v1/auth", &[("cookie", &cookie)], "").await;
        let token = v["eventsToken"].as_str().unwrap().to_string();
        let (mut s, answer) = open(token.clone()).await;
        assert!(answer.starts_with("HTTP/1.1 101"), "{answer}");
        send(&r, "POST", "/api/v1/auth/logout", &[("cookie", &cookie), JSON], "").await;
        // Se cierra: llega el cierre del WebSocket y se acaba.
        let mut rest = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut rest)).await.unwrap().unwrap();
        assert!(open(token).await.1.starts_with("HTTP/1.1 401"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
