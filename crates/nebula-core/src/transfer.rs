// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Pasar los ajustes a otro dispositivo (del PC al móvil y al revés) escaneando un QR con el móvil.
//! - Enviar: el QR lleva la dirección de este equipo en la red local y una clave de un solo uso; el
//!   móvil lo escanea y baja los ajustes cifrados con ella. Al ser corto, se escanea a la primera.
//! - Enviar sin red: el QR lleva los ajustes enteros (JSON comprimido). El mismo código se puede
//!   copiar y pegar.
//! - Recibir: el QR lleva la dirección de este equipo y una clave de un solo uso. El móvil lo
//!   escanea y manda sus ajustes cifrados con esa clave; aquí se piden confirmar.
//!
//! Si la dirección del QR no responde (una VPN o un adaptador virtual en el PC), el móvil pregunta
//! por difusión quién tiene abierto ese puerto y lo intenta con quien contesta.
//! Al importar, lo que llega actualiza lo que ya existe y se añade lo nuevo: no se borra nada.
//! Las rutas de las carpetas y las opciones propias de cada sistema no viajan (tampoco la
//! carpeta de destino de las reglas RSS, aunque sí los feeds y las reglas).
use crate::categories::Category;
use crate::config::{DebridConfig, FinishAction, IndexerConfig, RssFeed, RssRule, ScheduleRule, ServerConfig, Settings};
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, oneshot, Semaphore};

/// Código con los ajustes.
const PREFIX: &str = "NEBULA1:";
/// Código para enviar los ajustes a un equipo que los espera: `NEBULARX1:<ip:puerto>/<clave>`.
const RX_PREFIX: &str = "NEBULARX1:";
const RX_PATH: &str = "/nebula/transfer";
/// Código para bajar los ajustes de un equipo que los ofrece: `NEBULATX1:<ip:puerto>/<clave>`.
const TX_PREFIX: &str = "NEBULATX1:";
const TX_PATH: &str = "/nebula/settings";
/// Datos asociados del cifrado al ofrecer los ajustes: la petición y la respuesta no se confunden.
const TX_ASK: &[u8] = b"nebula-tx-ask";
const TX_REPLY: &[u8] = b"nebula-tx-reply";
/// Sonda y respuesta (UDP, en el mismo puerto) para encontrar al equipo del QR por difusión.
const PROBE: &[u8] = b"NEBULA-TRANSFER?";
const PROBE_REPLY: &[u8] = b"NEBULA-TRANSFER!";
/// Tiempo que un equipo espera a que escaneen su QR antes de cerrar el puerto.
const WAIT: Duration = Duration::from_secs(10 * 60);
/// Tiempo para atender una conexión, y cuántas a la vez.
const CONN_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_CONNS: usize = 8;
/// Intentos con otra clave antes de cerrar el puerto.
const MAX_WRONG: u32 = 5;
const MAX_BODY: usize = 256 * 1024;
const MAX_JSON: u64 = 1024 * 1024;

/// Ajustes que dependen del dispositivo: se quedan como están en el destino.
const LOCAL_KEYS: &[&str] = &[
    "downloadDir",
    "incompleteDir",
    "nzbSaveDir",
    "minimizeToTray",
    "closeToTray",
    "startMinimized",
    "startWithWindows",
    "keepAwake",
    "associateNzb",
    "clipboardShowWindow",
    "haptics",
    "firstRunDone",
    "featuresChosen",
    "updateSkipped",
    "apiKeyEnc",
    "extraPasswordsEnc",
    "savedBy",
    "remoteEnabled",
    "remotePort",
    "par2Path",
    "sevenZipPath",
];
/// Campos que solo existen en disco (claves cifradas).
const DISK_KEYS: &[&str] = &["passwordEnc", "apiKeyEnc", "urlEnc", "tokenEnc"];

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QrCode {
    pub code: String,
    pub svg: String,
}

/// Lo que contiene un código escaneado o pegado.
#[derive(Serialize, Debug, Clone, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Preview {
    /// Ajustes para importar.
    #[serde(rename_all = "camelCase")]
    Settings { from: String, servers: usize, indexers: usize, debrid: usize, rss: usize, api: bool },
    /// Un equipo que espera nuestros ajustes.
    #[serde(rename_all = "camelCase")]
    Receiver { address: String },
    /// Un equipo que ofrece los suyos: hay que bajarlos con `fetch`.
    #[serde(rename_all = "camelCase")]
    Sender { address: String },
}

fn platform() -> &'static str {
    if cfg!(target_os = "android") {
        "android"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "windows"
    }
}

/// Quita de `obj` lo que coincide con `def` (salvo el id) y los campos que solo van a disco.
fn strip(obj: &mut Map<String, Value>, def: &Value) {
    obj.retain(|k, v| !DISK_KEYS.contains(&k.as_str()) && (k == "id" || def.get(k) != Some(v)));
}

fn strip_list(obj: &mut Map<String, Value>, key: &str, def: Value) {
    if let Some(Value::Array(items)) = obj.get_mut(key) {
        for it in items {
            if let Value::Object(m) = it {
                strip(m, &def);
            }
        }
    }
}

/// Código con los ajustes que se pueden pasar a otro dispositivo.
pub fn export(s: &Settings) -> Result<String, String> {
    let def = serde_json::to_value(Settings::default()).map_err(|e| e.to_string())?;
    let Value::Object(mut obj) = serde_json::to_value(s).map_err(|e| e.to_string())? else {
        return Err(t!("transfer.invalid"));
    };
    obj.retain(|k, v| !LOCAL_KEYS.contains(&k.as_str()) && def.get(k) != Some(v));
    strip_list(&mut obj, "servers", serde_json::to_value(crate::config::ServerConfig::default()).unwrap_or_default());
    strip_list(&mut obj, "indexers", serde_json::to_value(crate::config::IndexerConfig::default()).unwrap_or_default());
    strip_list(&mut obj, "debrid", serde_json::to_value(crate::config::DebridConfig::default()).unwrap_or_default());
    strip_list(&mut obj, "rssFeeds", serde_json::to_value(crate::config::RssFeed::default()).unwrap_or_default());
    strip_list(&mut obj, "rssRules", serde_json::to_value(crate::config::RssRule::default()).unwrap_or_default());
    strip_list(&mut obj, "categories", serde_json::to_value(crate::categories::Category::default()).unwrap_or_default());
    if let Some(Value::Array(rules)) = obj.get_mut("rssRules") {
        for r in rules {
            if let Value::Object(m) = r {
                m.remove("destDir");
            }
        }
    }
    // De las acciones al terminar solo viajan las notificaciones: los scripts y la energía son de este equipo.
    let notify: Vec<_> = s.finish_actions.iter().filter(|a| a.is_notification()).collect();
    if notify.is_empty() {
        obj.remove("finishActions");
    } else {
        obj.insert("finishActions".into(), serde_json::to_value(notify).map_err(|e| e.to_string())?);
        strip_list(&mut obj, "finishActions", serde_json::to_value(crate::config::FinishAction::default()).unwrap_or_default());
    }
    obj.insert("_from".into(), Value::String(platform().into()));
    let json = serde_json::to_vec(&obj).map_err(|e| e.to_string())?;
    let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
    z.write_all(&json).map_err(|e| e.to_string())?;
    let packed = z.finish().map_err(|e| e.to_string())?;
    Ok(format!("{}{}", PREFIX, b64().encode(packed)))
}

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
}

fn parse(code: &str) -> Result<Map<String, Value>, String> {
    let body = code.trim().strip_prefix(PREFIX).ok_or_else(|| t!("transfer.invalid"))?;
    let packed = b64().decode(body.trim()).map_err(|_| t!("transfer.invalid"))?;
    let mut json = Vec::new();
    flate2::read::DeflateDecoder::new(&packed[..])
        .take(MAX_JSON)
        .read_to_end(&mut json)
        .map_err(|_| t!("transfer.invalid"))?;
    match serde_json::from_slice(&json) {
        Ok(Value::Object(m)) => Ok(m),
        _ => Err(t!("transfer.invalid")),
    }
}

fn count(m: &Map<String, Value>, key: &str) -> usize {
    m.get(key).and_then(Value::as_array).map_or(0, Vec::len)
}

pub fn preview(code: &str) -> Result<Preview, String> {
    let code = code.trim();
    if code.starts_with(RX_PREFIX) {
        let (addr, _) = parse_link(code, RX_PREFIX)?;
        return Ok(Preview::Receiver { address: addr.to_string() });
    }
    if code.starts_with(TX_PREFIX) {
        let (addr, _) = parse_link(code, TX_PREFIX)?;
        return Ok(Preview::Sender { address: addr.to_string() });
    }
    let m = parse(code)?;
    Ok(Preview::Settings {
        from: m.get("_from").and_then(Value::as_str).unwrap_or("").to_string(),
        servers: count(&m, "servers"),
        indexers: count(&m, "indexers"),
        debrid: count(&m, "debrid"),
        rss: count(&m, "rssRules"),
        api: m.get("apiEnabled").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// Ajustes de `current` con los del código. Lo que llega manda, pero importar nunca borra: los
/// servidores, indexadores, servicios debrid, feeds, reglas, categorías, notificaciones y tareas
/// que ya existen se actualizan (con su id de aquí), los nuevos se añaden y los que solo están aquí
/// se quedan. Las demás preferencias se sustituyen: lo que no viene en el código vuelve a su valor
/// por defecto (el código no incluye lo que ya lo está). Lo propio del dispositivo se mantiene.
pub fn merge(current: &Settings, code: &str) -> Result<Settings, String> {
    let incoming = parse(code)?;
    let def = serde_json::to_value(Settings::default()).map_err(|e| e.to_string())?;
    let Value::Object(mut cur) = serde_json::to_value(current).map_err(|e| e.to_string())? else {
        return Err(t!("transfer.invalid"));
    };
    if let Value::Object(def) = def {
        for (k, dv) in def {
            if LOCAL_KEYS.contains(&k.as_str()) {
                continue;
            }
            let v = incoming.get(&k).cloned().unwrap_or(dv);
            cur.insert(k, v);
        }
    }
    let mut s: Settings = serde_json::from_value(Value::Object(cur)).map_err(|_| t!("transfer.invalid"))?;
    // Las categorías nuevas solo traen una carpeta que quede dentro de la de descargas de este
    // dispositivo; las que ya existen conservan la suya en `keep_local`.
    for c in &mut s.categories {
        let outside = c.dir.split(['/', '\\']).any(|p| p.trim() == "..") || c.dir.starts_with(['/', '\\']);
        if outside || std::path::Path::new(&c.dir).is_absolute() || crate::categories::is_windows_absolute(&c.dir) {
            c.dir.clear();
        }
    }
    for r in &mut s.rss_rules {
        r.dest_dir.clear();
    }
    // Los scripts y la energía son de cada equipo: no se aceptan de otro.
    s.finish_actions.retain(|a| a.is_notification());
    combine(current, &mut s);
    // La API que ya se usa aquí (Sonarr, Radarr…) sigue igual, y nunca se queda sin clave.
    if current.api_enabled {
        s.api_enabled = true;
        s.api_port = current.api_port;
        s.api_lan = current.api_lan;
    }
    if !current.api_key.is_empty() && (current.api_enabled || s.api_key.is_empty()) {
        s.api_key = current.api_key.clone();
    }
    // Una función en uso aquí no se apaga porque el otro dispositivo no la use.
    if current.features_chosen {
        s.feature_nntp |= current.feature_nntp;
        s.feature_indexers |= current.feature_indexers;
    }
    s.first_run_done = true;
    s.features_chosen = true;
    if !s.feature_nntp && !s.feature_indexers {
        s.feature_nntp = true;
    }
    Ok(s)
}

/// Algo que se empareja entre dispositivos al importar.
trait Item: Clone {
    fn id(&self) -> &str;
    fn set_id(&mut self, id: &str);
    /// El mismo, aunque el otro dispositivo le haya dado otro id.
    fn same(&self, other: &Self) -> bool;
    /// Lo que se conserva del de aquí (`local`) cuando llega una versión nueva.
    fn keep_local(&mut self, _local: &Self) {}
}

/// Se queda el secreto de aquí si el que llega viene vacío (el otro dispositivo no lo tenía).
fn keep_secret(incoming: &mut String, local: &str) {
    if incoming.trim().is_empty() {
        *incoming = local.to_string();
    }
}

impl Item for ServerConfig {
    fn id(&self) -> &str {
        &self.id
    }
    fn set_id(&mut self, id: &str) {
        self.id = id.into();
    }
    fn same(&self, other: &Self) -> bool {
        crate::import::same_server(self, other)
    }
    fn keep_local(&mut self, local: &Self) {
        if self.same(local) {
            keep_secret(&mut self.password, &local.password);
        }
    }
}

impl Item for IndexerConfig {
    fn id(&self) -> &str {
        &self.id
    }
    fn set_id(&mut self, id: &str) {
        self.id = id.into();
    }
    fn same(&self, other: &Self) -> bool {
        crate::import::same_indexer(self, other)
    }
    fn keep_local(&mut self, local: &Self) {
        if self.same(local) {
            keep_secret(&mut self.api_key, &local.api_key);
        }
    }
}

impl Item for DebridConfig {
    fn id(&self) -> &str {
        &self.id
    }
    fn set_id(&mut self, id: &str) {
        self.id = id.into();
    }
    fn same(&self, other: &Self) -> bool {
        crate::import::same_debrid(self, other)
    }
    fn keep_local(&mut self, local: &Self) {
        if self.kind == local.kind {
            keep_secret(&mut self.api_key, &local.api_key);
        }
    }
}

impl Item for RssFeed {
    fn id(&self) -> &str {
        &self.id
    }
    fn set_id(&mut self, id: &str) {
        self.id = id.into();
    }
    fn same(&self, other: &Self) -> bool {
        !self.url.trim().is_empty() && self.url.trim() == other.url.trim()
    }
}

impl Item for RssRule {
    fn id(&self) -> &str {
        &self.id
    }
    fn set_id(&mut self, id: &str) {
        self.id = id.into();
    }
    fn same(&self, _other: &Self) -> bool {
        false
    }
    fn keep_local(&mut self, local: &Self) {
        self.dest_dir = local.dest_dir.clone();
    }
}

/// Las categorías se reconocen por su nombre.
impl Item for Category {
    fn id(&self) -> &str {
        &self.name
    }
    fn set_id(&mut self, name: &str) {
        self.name = name.into();
    }
    fn same(&self, other: &Self) -> bool {
        self.name.eq_ignore_ascii_case(&other.name)
    }
    fn keep_local(&mut self, local: &Self) {
        self.dir = local.dir.clone();
    }
}

impl Item for FinishAction {
    fn id(&self) -> &str {
        &self.id
    }
    fn set_id(&mut self, id: &str) {
        self.id = id.into();
    }
    fn same(&self, o: &Self) -> bool {
        self.kind == o.kind && self.url.trim() == o.url.trim() && self.token == o.token && self.chat_id == o.chat_id && self.topic == o.topic
    }
    fn keep_local(&mut self, local: &Self) {
        if self.kind == local.kind {
            keep_secret(&mut self.url, &local.url);
            keep_secret(&mut self.token, &local.token);
        }
    }
}

impl Item for ScheduleRule {
    fn id(&self) -> &str {
        &self.id
    }
    fn set_id(&mut self, id: &str) {
        self.id = id.into();
    }
    fn same(&self, o: &Self) -> bool {
        self.time == o.time && self.days == o.days && self.action == o.action && self.value == o.value
    }
}

/// Junta lo de aquí con lo que llega. Devuelve los ids que cambian (el que llega → el de aquí).
fn union<T: Item>(cur: &[T], incoming: &mut Vec<T>) -> HashMap<String, String> {
    fn update<T: Item>(local: &mut T, mut it: T) {
        it.keep_local(local);
        it.set_id(local.id());
        *local = it;
    }
    let mut map = HashMap::new();
    let mut out: Vec<T> = cur.to_vec();
    // Los ya actualizados: si el código trae dos iguales, cuenta el primero.
    let mut done = vec![false; out.len()];
    // Primero los que tienen aquí su mismo id; después, los que son el mismo con otro id.
    let mut rest = Vec::new();
    for it in incoming.drain(..) {
        match out.iter().position(|c| c.id() == it.id()) {
            Some(i) if !done[i] => {
                update(&mut out[i], it);
                done[i] = true;
            }
            Some(_) => {}
            None => rest.push(it),
        }
    }
    for it in rest {
        match out.iter().position(|c| c.id() == it.id() || c.same(&it)) {
            Some(i) => {
                map.insert(it.id().to_string(), out[i].id().to_string());
                if !done[i] {
                    update(&mut out[i], it);
                    done[i] = true;
                }
            }
            None => {
                out.push(it);
                done.push(true);
            }
        }
    }
    *incoming = out;
    map
}

/// Junta las listas de este dispositivo con las que llegan. Las referencias a ids que cambian
/// (feeds RSS de indexador, "vía" de reglas y categorías) pasan a apuntar a los de aquí.
fn combine(current: &Settings, s: &mut Settings) {
    let srv = union(&current.servers, &mut s.servers);
    let ix = union(&current.indexers, &mut s.indexers);
    let deb = union(&current.debrid, &mut s.debrid);

    let via = |v: &mut String| {
        let id = match v.strip_prefix("nntp:") {
            Some(id) => srv.get(id).map(|id| format!("nntp:{}", id)),
            None => deb.get(v.as_str()).cloned(),
        };
        if let Some(id) = id {
            *v = id;
        }
    };
    for f in &mut s.rss_feeds {
        if let Some(id) = ix.get(&f.indexer) {
            f.id = format!("ix-{}", id);
            f.indexer = id.clone();
        }
    }
    let feeds = union(&current.rss_feeds, &mut s.rss_feeds);
    for r in &mut s.rss_rules {
        for f in &mut r.feeds {
            if let Some(id) = f.strip_prefix("ix-").and_then(|id| ix.get(id)) {
                *f = format!("ix-{}", id);
            } else if let Some(id) = feeds.get(f.as_str()) {
                *f = id.clone();
            }
        }
        via(&mut r.via);
    }
    for c in &mut s.categories {
        via(&mut c.via);
    }
    union(&current.rss_rules, &mut s.rss_rules);
    union(&current.categories, &mut s.categories);
    union(&current.finish_actions, &mut s.finish_actions);
    union(&current.schedule, &mut s.schedule);
    for p in &current.extra_passwords {
        if !s.extra_passwords.contains(p) {
            s.extra_passwords.push(p.clone());
        }
    }
}

/// QR en SVG. Un código corto lleva más corrección de errores; en uno con los ajustes enteros, al
/// nivel más bajo, caben unos 2,9 KB.
pub fn qr_svg(data: &str) -> Result<String, String> {
    use qrcode::render::svg;
    let level = if data.len() < 200 { qrcode::EcLevel::M } else { qrcode::EcLevel::L };
    let qr = qrcode::QrCode::with_error_correction_level(data.as_bytes(), level).map_err(|_| t!("transfer.tooBig"))?;
    Ok(qr
        .render::<svg::Color>()
        .min_dimensions(256, 256)
        .dark_color(svg::Color("#000000"))
        .light_color(svg::Color("#ffffff"))
        .quiet_zone(true)
        .build())
}

/// Código con los ajustes enteros, para pasarlos sin red o copiarlos y pegarlos.
pub fn export_qr(s: &Settings) -> Result<QrCode, String> {
    let code = export(s)?;
    // Si no cabe en un QR, la interfaz ofrece copiar el código igualmente.
    let svg = qr_svg(&code).unwrap_or_default();
    Ok(QrCode { code, svg })
}

// ---- Por la red local ----

struct Listening {
    id: u64,
    stop: oneshot::Sender<()>,
}

/// El puerto abierto (para recibir o para enviar): solo uno a la vez.
static OPEN: LazyLock<Mutex<Option<Listening>>> = LazyLock::new(|| Mutex::new(None));

fn random_key() -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(uuid::Uuid::new_v4().as_bytes());
    h.update(uuid::Uuid::new_v4().as_bytes());
    h.finalize().into()
}

/// `<prefijo><ip:puerto>/<clave>` → dirección y clave.
fn parse_link(code: &str, prefix: &str) -> Result<(SocketAddr, [u8; 32]), String> {
    let rest = code.trim().strip_prefix(prefix).ok_or_else(|| t!("transfer.invalid"))?;
    let (addr, key) = rest.rsplit_once('/').ok_or_else(|| t!("transfer.invalid"))?;
    let addr: SocketAddr = addr.parse().map_err(|_| t!("transfer.invalid"))?;
    let key: [u8; 32] = b64().decode(key).ok().and_then(|k| k.try_into().ok()).ok_or_else(|| t!("transfer.invalid"))?;
    Ok((addr, key))
}

fn seal(key: &[u8; 32], plain: &[u8], aad: &[u8]) -> Result<Vec<u8>, String> {
    let id = uuid::Uuid::new_v4();
    let nonce = &id.as_bytes()[..12];
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    let mut out = nonce.to_vec();
    out.extend(cipher.encrypt(Nonce::from_slice(nonce), Payload { msg: plain, aad }).map_err(|_| t!("transfer.invalid"))?);
    Ok(out)
}

fn open(key: &[u8; 32], data: &[u8], aad: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 12 {
        return None;
    }
    let (nonce, msg) = data.split_at(12);
    ChaCha20Poly1305::new(Key::from_slice(key)).decrypt(Nonce::from_slice(nonce), Payload { msg, aad }).ok()
}

/// Lo que hace el puerto abierto con quien se conecta y tiene la clave del QR.
#[derive(Clone)]
enum Role {
    /// Espera los ajustes de otro dispositivo.
    Receive,
    /// Entrega estos ajustes (el código).
    Offer(Arc<String>),
}

/// Cierra el puerto abierto, si lo hay.
pub fn stop() {
    if let Some(l) = OPEN.lock().take() {
        let _ = l.stop.send(());
    }
}

/// Abre un puerto en la red local para recibir los ajustes de otro dispositivo y devuelve su QR.
pub async fn start_receive() -> Result<QrCode, String> {
    start(Role::Receive, RX_PREFIX).await
}

/// Abre un puerto en la red local para que otro dispositivo baje estos ajustes y devuelve su QR.
pub async fn start_offer(s: &Settings) -> Result<QrCode, String> {
    let code = Arc::new(export(s)?);
    start(Role::Offer(code), TX_PREFIX).await
}

async fn start(role: Role, prefix: &str) -> Result<QrCode, String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    stop();
    let ip = crate::api::lan_ip().ok_or_else(|| t!("transfer.noLan"))?;
    let listener = TcpListener::bind(("0.0.0.0", 0)).await.map_err(|err| t!("transfer.bindFailed", error = err))?;
    let port = listener.local_addr().map_err(|err| t!("transfer.bindFailed", error = err))?.port();
    let key = random_key();
    let code = format!("{}{}/{}", prefix, SocketAddr::new(ip, port), b64().encode(key));
    let svg = qr_svg(&code)?;
    // Mismo puerto en UDP: por ahí nos encuentra quien no llega a la dirección del QR. Si está
    // ocupado, todo lo demás funciona igual.
    let probes = UdpSocket::bind(("0.0.0.0", port)).await.ok();
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (tx, rx) = oneshot::channel();
    if let Some(old) = OPEN.lock().replace(Listening { id, stop: tx }) {
        let _ = old.stop.send(());
    }
    crate::rt::spawn(async move {
        let expired = serve(listener, probes, key, role, rx).await;
        // Puede que ya haya otro puerto abierto: solo se quita el nuestro.
        {
            let mut open = OPEN.lock();
            if open.as_ref().is_some_and(|l| l.id == id) {
                open.take();
            }
        }
        if expired {
            crate::bus::emit(crate::bus::Event::TransferClosed);
        }
    });
    Ok(QrCode { code, svg })
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Received {
    pub code: String,
    pub preview: Preview,
}

/// Cómo acaba una conexión.
enum Conn {
    /// Ha llegado un código de ajustes.
    Got(String),
    /// Se han entregado los nuestros.
    Delivered,
    /// Petición bien formada con otra clave.
    Wrong,
}

/// Atiende el puerto hasta que llegan los ajustes, caduca o se cierra. Devuelve si hay que avisar
/// a la interfaz de que ya no se escucha (no, si la ha cerrado ella).
async fn serve(listener: TcpListener, probes: Option<UdpSocket>, key: [u8; 32], role: Role, mut stop: oneshot::Receiver<()>) -> bool {
    let deadline = tokio::time::sleep(WAIT);
    tokio::pin!(deadline);
    let slots = Arc::new(Semaphore::new(MAX_CONNS));
    let (tx, mut results) = mpsc::channel::<Conn>(MAX_CONNS);
    let mut wrong = 0;
    let mut probe = [0u8; 64];
    loop {
        tokio::select! {
            _ = &mut stop => return false,
            _ = &mut deadline => return true,
            // Cada conexión va aparte: una que se queda callada no hace esperar a la buena.
            r = listener.accept() => {
                let Ok((sock, _)) = r else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let Ok(slot) = slots.clone().try_acquire_owned() else { continue };
                let (tx, role) = (tx.clone(), role.clone());
                tokio::spawn(async move {
                    let _slot = slot;
                    if let Ok(Some(c)) = tokio::time::timeout(CONN_TIMEOUT, handle(sock, &key, &role)).await {
                        let _ = tx.send(c).await;
                    }
                });
            }
            Some(c) = results.recv() => match c {
                Conn::Got(code) => {
                    if let Ok(preview @ Preview::Settings { .. }) = preview(&code) {
                        crate::bus::emit(crate::bus::Event::TransferReceived(Received { code, preview }));
                        return true;
                    }
                }
                // Se sigue escuchando: si al otro no le llegó la respuesta, puede repetir.
                Conn::Delivered => crate::bus::emit(crate::bus::Event::TransferDelivered),
                Conn::Wrong => {
                    wrong += 1;
                    if wrong >= MAX_WRONG {
                        return true;
                    }
                }
            },
            r = recv_probe(probes.as_ref(), &mut probe) => {
                if let (Some(sock), Some(from)) = (probes.as_ref(), r) {
                    let _ = sock.send_to(PROBE_REPLY, from).await;
                }
            }
        }
    }
}

/// Espera una sonda válida; devuelve quién la manda (`None` si era otra cosa).
async fn recv_probe(sock: Option<&UdpSocket>, buf: &mut [u8]) -> Option<SocketAddr> {
    let Some(sock) = sock else { return std::future::pending().await };
    match sock.recv_from(buf).await {
        Ok((n, from)) if &buf[..n] == PROBE => Some(from),
        Ok(_) => None,
        Err(_) => {
            tokio::time::sleep(Duration::from_millis(100)).await;
            None
        }
    }
}

/// Lee una petición POST con el cuerpo cifrado y la contesta según `role`.
async fn handle(mut sock: TcpStream, key: &[u8; 32], role: &Role) -> Option<Conn> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > 16 * 1024 {
            return None;
        }
        let n = sock.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or("");
    let path = match role {
        Role::Receive => RX_PATH,
        Role::Offer(_) => TX_PATH,
    };
    let ok_target = first.starts_with("POST ") && first.split_whitespace().nth(1) == Some(path);
    let len: usize = lines
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse().ok())
        .unwrap_or(0);
    if !ok_target || len == 0 || len > MAX_BODY {
        let _ = reply(&mut sock, 400, "Bad Request", b"Bad Request").await;
        return None;
    }
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < len {
        let n = sock.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(len);
    match role {
        Role::Receive => {
            if let Some(code) = open(key, &body, b"").and_then(|p| String::from_utf8(p).ok()) {
                let _ = reply(&mut sock, 200, "OK", b"OK").await;
                return Some(Conn::Got(code));
            }
        }
        Role::Offer(code) => {
            if open(key, &body, TX_ASK).is_some() {
                let sealed = seal(key, code.as_bytes(), TX_REPLY).ok()?;
                reply(&mut sock, 200, "OK", &sealed).await.ok()?;
                return Some(Conn::Delivered);
            }
        }
    }
    let _ = reply(&mut sock, 403, "Forbidden", b"Forbidden").await;
    Some(Conn::Wrong)
}

async fn reply(sock: &mut TcpStream, status: u16, text: &str, body: &[u8]) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        status,
        text,
        body.len()
    );
    sock.write_all(head.as_bytes()).await?;
    sock.write_all(body).await?;
    sock.shutdown().await
}

/// Manda `body` al equipo del QR. Si su dirección no responde, lo busca por difusión en la red.
async fn post(addr: SocketAddr, path: &str, body: Vec<u8>) -> Result<(u16, Vec<u8>), String> {
    let client = reqwest::Client::builder()
        .timeout(CONN_TIMEOUT)
        .connect_timeout(Duration::from_secs(5))
        .no_proxy()
        .build()
        .map_err(|e| e.to_string())?;
    let attempt = |to: SocketAddr| {
        let req = client.post(format!("http://{}{}", to, path)).header("Content-Type", "application/octet-stream").body(body.clone());
        async move {
            let r = req.send().await.ok()?;
            let status = r.status().as_u16();
            let data = r.bytes().await.ok()?;
            (data.len() <= MAX_BODY).then(|| (status, data.to_vec()))
        }
    };
    if let Some(r) = attempt(addr).await {
        return Ok(r);
    }
    for to in locate(addr.port(), Duration::from_millis(1500)).await {
        if to != addr {
            if let Some(r) = attempt(to).await {
                return Ok(r);
            }
        }
    }
    Err(t!("transfer.unreachable", address = addr))
}

/// Direcciones de la red local que tienen abierto `port` esperando (o entregando) unos ajustes. El
/// contenido va cifrado con la clave del QR, así que da igual si contesta quien no debe.
async fn locate(port: u16, wait: Duration) -> Vec<SocketAddr> {
    let Ok(sock) = UdpSocket::bind(("0.0.0.0", 0)).await else { return Vec::new() };
    let _ = sock.set_broadcast(true);
    let targets = broadcast_targets(port);
    let mut found = Vec::new();
    let deadline = Instant::now() + wait;
    let mut next = Instant::now();
    let mut buf = [0u8; 64];
    while Instant::now() < deadline && found.len() < 4 {
        if Instant::now() >= next {
            for t in &targets {
                let _ = sock.send_to(PROBE, t).await;
            }
            next = Instant::now() + Duration::from_millis(400);
        }
        let left = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(200));
        if let Ok(Ok((n, from))) = tokio::time::timeout(left, sock.recv_from(&mut buf)).await {
            if &buf[..n] == PROBE_REPLY && from.port() == port && !found.contains(&from) {
                found.push(from);
            }
        }
    }
    found
}

/// Difusión a la red local: la general y, por si la red no la deja pasar, la de la subred (/24).
pub(crate) fn broadcast_targets(port: u16) -> Vec<SocketAddr> {
    let mut out = vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), port)];
    if let Some(IpAddr::V4(ip)) = crate::api::lan_ip() {
        let o = ip.octets();
        out.push(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(o[0], o[1], o[2], 255)), port));
    }
    out
}

/// Envía nuestros ajustes al equipo del QR `target` (`NEBULARX1:…`).
pub async fn send(s: &Settings, target: &str) -> Result<(), String> {
    let (addr, key) = parse_link(target, RX_PREFIX)?;
    let (status, _) = post(addr, RX_PATH, seal(&key, export(s)?.as_bytes(), b"")?).await?;
    match status {
        200 => Ok(()),
        403 => Err(t!("transfer.rejected")),
        _ => Err(t!("transfer.unreachable", address = addr)),
    }
}

/// Baja los ajustes del equipo del QR `source` (`NEBULATX1:…`), para confirmar aquí la importación.
pub async fn fetch(source: &str) -> Result<Received, String> {
    let (addr, key) = parse_link(source, TX_PREFIX)?;
    let (status, data) = post(addr, TX_PATH, seal(&key, b"", TX_ASK)?).await?;
    match status {
        200 => {}
        403 => return Err(t!("transfer.rejected")),
        _ => return Err(t!("transfer.unreachable", address = addr)),
    }
    let code = open(&key, &data, TX_REPLY).and_then(|p| String::from_utf8(p).ok()).ok_or_else(|| t!("transfer.invalid"))?;
    match preview(&code)? {
        preview @ Preview::Settings { .. } => Ok(Received { code, preview }),
        _ => Err(t!("transfer.invalid")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Settings {
        let mut s = Settings::default();
        s.feature_indexers = true;
        s.download_dir = "C:\\Users\\yo\\Downloads\\Nebula".into();
        s.start_with_windows = true;
        s.api_enabled = true;
        s.api_key = "0123456789abcdef0123456789abcdef".into();
        s.language = "ca".into();
        for i in 0..3 {
            s.servers.push(ServerConfig {
                name: format!("Servidor {}", i),
                host: format!("news{}.proveedor-usenet.com", i),
                username: "usuario_largo_123".into(),
                password: "contraseña-muy-segura-123".into(),
                connections: 50,
                priority: i,
                ..Default::default()
            });
        }
        for i in 0..6 {
            s.indexers.push(IndexerConfig {
                name: format!("Indexador {}", i),
                url: format!("https://api.indexador{}.info", i),
                api_key: uuid::Uuid::new_v4().simple().to_string(),
                ..Default::default()
            });
        }
        s.debrid.push(DebridConfig { api_key: uuid::Uuid::new_v4().to_string(), ..Default::default() });
        s.debrid.push(DebridConfig { kind: "premiumize".into(), api_key: uuid::Uuid::new_v4().simple().to_string(), ..Default::default() });
        s.rss_feeds.push(RssFeed { name: "Feed suelto".into(), url: "https://feed.example/rss?key=abc".into(), interval_min: 30, ..Default::default() });
        s.rss_rules.push(RssRule {
            id: "regla1".into(),
            name: "Mi serie".into(),
            must: "some show 1080p".into(),
            exclude: "hevc".into(),
            max_size_mb: 4000,
            dest_dir: "C:\\Series".into(),
            created_at: 1_790_000_000,
            ..Default::default()
        });
        s.categories.push(crate::categories::Category { name: "tv".into(), dir: "Series".into(), newznab: "5000-5999".into(), ..Default::default() });
        s.categories.push(crate::categories::Category { name: "movies".into(), dir: "C:\\Pelis".into(), pp: 3, ..Default::default() });
        s.finish_actions.push(FinishAction { kind: "telegram".into(), token: "123:abc".into(), chat_id: "42".into(), ..Default::default() });
        s.finish_actions.push(FinishAction { kind: "script".into(), path: "C:\\scripts\\fin.bat".into(), ..Default::default() });
        s.finish_actions.push(FinishAction { kind: "power".into(), on_queue_empty: true, ..Default::default() });
        s
    }

    /// Un código de otro no puede mandar las descargas fuera de la carpeta de aquí.
    #[test]
    fn folders_from_a_code_stay_inside() {
        let mut src = Settings::default();
        for (name, dir) in [("a", "../fuera"), ("b", "x/../../y"), ("c", "/etc"), ("d", "..\\fuera"), ("e", "\\raiz"), ("f", "Series/HD")] {
            src.categories.push(Category { name: name.into(), dir: dir.into(), ..Default::default() });
        }
        let out = merge(&Settings::default(), &export(&src).unwrap()).unwrap();
        assert_eq!(out.categories.iter().map(|c| c.dir.as_str()).collect::<Vec<_>>(), ["", "", "", "", "", "Series/HD"]);
    }

    #[test]
    fn scripts_and_power_stay_on_the_device() {
        let code = export(&sample()).unwrap();
        let mut dst = Settings::default();
        dst.finish_actions.push(FinishAction { kind: "script".into(), path: "/bin/true".into(), ..Default::default() });
        dst.finish_actions.push(FinishAction { kind: "discord".into(), url: "https://aqui".into(), ..Default::default() });
        let out = merge(&dst, &code).unwrap();
        // Los scripts y la energía del otro equipo no llegan; lo de aquí no se pierde.
        let kinds: Vec<&str> = out.finish_actions.iter().map(|a| a.kind.as_str()).collect();
        assert_eq!(kinds, ["script", "discord", "telegram"]);
        assert_eq!(out.finish_actions[0].path, "/bin/true");
        // Un código manipulado tampoco cuela un script.
        let mut evil = parse(&code).unwrap();
        evil.insert("finishActions".into(), serde_json::json!([{ "id": "x", "kind": "script", "path": "/tmp/malo" }]));
        assert!(!merge(&dst, &pack(&evil)).unwrap().finish_actions.iter().any(|a| a.path == "/tmp/malo"));
    }

    fn pack(m: &Map<String, Value>) -> String {
        let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
        z.write_all(&serde_json::to_vec(m).unwrap()).unwrap();
        format!("{}{}", PREFIX, b64().encode(z.finish().unwrap()))
    }

    #[test]
    fn round_trip_keeps_local_settings() {
        let src = sample();
        let code = export(&src).unwrap();
        // Con 3 servidores, 6 indexadores y 2 debrid tiene que caber de sobra en un QR.
        eprintln!("código de ejemplo: {} bytes", code.len());
        assert!(code.len() < 2000, "código de {} bytes", code.len());
        assert!(!qr_svg(&code).unwrap().is_empty());

        let mut dst = Settings::default();
        dst.download_dir = "/storage/emulated/0/Download/Nebula".into();
        dst.haptics = false;
        dst.search_limit = 42;
        let out = merge(&dst, &code).unwrap();
        assert_eq!(out.download_dir, dst.download_dir);
        assert!(!out.haptics);
        assert!(!out.start_with_windows);
        assert_eq!(out.search_limit, Settings::default().search_limit);
        assert_eq!(out.language, "ca");
        assert!(out.api_enabled && out.first_run_done && out.features_chosen);
        assert_eq!(out.api_key, src.api_key);
        assert_eq!(serde_json::to_value(&out.servers).unwrap(), serde_json::to_value(&src.servers).unwrap());
        assert_eq!(serde_json::to_value(&out.indexers).unwrap(), serde_json::to_value(&src.indexers).unwrap());
        assert_eq!(serde_json::to_value(&out.debrid).unwrap(), serde_json::to_value(&src.debrid).unwrap());
        assert_eq!(serde_json::to_value(&out.rss_feeds).unwrap(), serde_json::to_value(&src.rss_feeds).unwrap());
        // Las reglas viajan, pero sin la carpeta de destino.
        assert_eq!(out.rss_rules.len(), 1);
        assert_eq!(out.rss_rules[0].must, "some show 1080p");
        assert_eq!(out.rss_rules[0].created_at, 1_790_000_000);
        assert_eq!(out.rss_rules[0].dest_dir, "");
        assert!(parse(&code).unwrap()["rssRules"][0].get("destDir").is_none());
        // Si la regla ya existía en el destino, conserva su carpeta.
        let mut dst2 = Settings::default();
        dst2.rss_rules.push(RssRule { id: "regla1".into(), dest_dir: "/storage/emulated/0/Series".into(), ..Default::default() });
        let out2 = merge(&dst2, &code).unwrap();
        assert_eq!(out2.rss_rules[0].dest_dir, "/storage/emulated/0/Series");
        assert_eq!(out2.rss_rules[0].name, "Mi serie");
        // Las categorías viajan; las carpetas absolutas no, las relativas sí, y las que ya
        // existían aquí conservan la suya.
        let names: Vec<&str> = out.categories.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["tv", "movies"]);
        assert_eq!(out.categories[0].dir, "Series");
        assert_eq!(out.categories[0].newznab, "5000-5999");
        assert_eq!(out.categories[1].dir, "");
        let mut dst3 = Settings::default();
        dst3.categories.push(crate::categories::Category { name: "Movies".into(), dir: "/mnt/pelis".into(), ..Default::default() });
        let cats = merge(&dst3, &code).unwrap().categories;
        assert_eq!((cats[0].name.as_str(), cats[0].dir.as_str(), cats[0].pp), ("Movies", "/mnt/pelis", 3));
        assert_eq!((cats.len(), cats[1].name.as_str()), (2, "tv"));
        assert_eq!(out.finish_actions.len(), 1);
        assert_eq!(out.finish_actions[0].kind, "telegram");
        assert_eq!(out.finish_actions[0].token, "123:abc");
        assert_eq!(
            preview(&code).unwrap(),
            Preview::Settings { from: platform().into(), servers: 3, indexers: 6, debrid: 2, rss: 1, api: true }
        );
    }

    #[test]
    fn what_exists_is_updated_and_keeps_its_id() {
        let mut src = sample();
        src.rss_feeds.push(RssFeed {
            id: format!("ix-{}", src.indexers[0].id),
            indexer: src.indexers[0].id.clone(),
            interval_min: 60,
            ..Default::default()
        });
        src.rss_rules[0].feeds = vec![format!("ix-{}", src.indexers[0].id)];
        src.rss_rules[0].via = src.debrid[0].id.clone();
        src.categories[0].via = format!("nntp:{}", src.servers[0].id);
        src.servers[1].password.clear();
        let code = export(&src).unwrap();

        // Este dispositivo ya tiene el indexador 0 (con otra URL de esquema y otra API key), los
        // servidores 0 y 1 y el primer debrid, con otros ids, y además cosas que no están en el código.
        let mut dst = Settings::default();
        dst.indexers.push(IndexerConfig {
            id: "ix-local".into(),
            name: "Mío".into(),
            url: "http://API.indexador0.info/".into(),
            api_key: "vieja".into(),
            ..Default::default()
        });
        dst.indexers.push(IndexerConfig { id: "solo-aqui".into(), url: "https://otro.example".into(), ..Default::default() });
        dst.servers.push(ServerConfig {
            id: "srv-local".into(),
            host: "NEWS0.proveedor-usenet.com".into(),
            username: "usuario_largo_123".into(),
            password: "contraseña-vieja".into(),
            connections: 8,
            ..Default::default()
        });
        dst.servers.push(ServerConfig {
            id: "srv-1".into(),
            host: "news1.proveedor-usenet.com".into(),
            username: "usuario_largo_123".into(),
            password: "la-de-aqui".into(),
            ..Default::default()
        });
        dst.debrid.push(DebridConfig { id: "tb-local".into(), api_key: src.debrid[0].api_key.clone(), ..Default::default() });
        dst.rss_feeds.push(RssFeed { id: "ix-ix-local".into(), indexer: "ix-local".into(), interval_min: 15, ..Default::default() });
        dst.rss_rules.push(RssRule { id: "de-aqui".into(), name: "Regla de aquí".into(), dest_dir: "/pelis".into(), ..Default::default() });
        dst.categories.push(Category { name: "TV".into(), dir: "/nas/tv".into(), pp: 1, ..Default::default() });
        dst.categories.push(Category { name: "libros".into(), dir: "/nas/libros".into(), ..Default::default() });
        dst.schedule.push(ScheduleRule { id: "noche".into(), ..Default::default() });
        dst.extra_passwords.push("de aquí".into());
        let out = merge(&dst, &code).unwrap();

        // Los que ya existían se actualizan con lo que llega (clave nueva incluida), sin cambiar de id.
        assert_eq!(out.indexers.len(), 7);
        assert_eq!((out.indexers[0].id.as_str(), out.indexers[0].name.as_str()), ("ix-local", "Indexador 0"));
        assert_eq!(out.indexers[0].api_key, src.indexers[0].api_key);
        assert_eq!(out.indexers[1].id, "solo-aqui");
        assert!(!out.indexers.iter().any(|i| i.id == src.indexers[0].id));
        assert_eq!(out.servers.len(), 3);
        assert_eq!((out.servers[0].id.as_str(), out.servers[0].connections), ("srv-local", 50));
        assert_eq!(out.servers[0].password, src.servers[0].password);
        // Una contraseña que llega vacía no borra la de aquí.
        assert_eq!((out.servers[1].id.as_str(), out.servers[1].password.as_str()), ("srv-1", "la-de-aqui"));
        assert_eq!(out.debrid.len(), 2);
        assert_eq!(out.debrid[0].id, "tb-local");
        assert_eq!(out.debrid[1].id, src.debrid[1].id);
        // Las referencias a los ids que llegan apuntan a los de aquí.
        let rule = out.rss_rules.iter().find(|r| r.id == "regla1").unwrap();
        assert_eq!(rule.feeds, ["ix-ix-local"]);
        assert_eq!(rule.via, "tb-local");
        let ix_feeds: Vec<_> = out.rss_feeds.iter().filter(|f| !f.indexer.is_empty()).collect();
        assert_eq!(ix_feeds.len(), 1);
        assert_eq!((ix_feeds[0].id.as_str(), ix_feeds[0].interval_min), ("ix-ix-local", 60));
        // Nada de lo que solo está aquí se borra, y las carpetas de aquí se quedan.
        assert_eq!(out.rss_rules[0].dest_dir, "/pelis");
        assert_eq!(out.rss_rules.len(), 2);
        let cats: Vec<(&str, &str)> = out.categories.iter().map(|c| (c.name.as_str(), c.dir.as_str())).collect();
        assert_eq!(cats, [("TV", "/nas/tv"), ("libros", "/nas/libros"), ("movies", "")]);
        assert_eq!((out.categories[0].via.as_str(), out.categories[0].pp), ("nntp:srv-local", -1));
        assert_eq!(out.schedule.len(), 1);
        assert_eq!(out.extra_passwords, ["de aquí"]);

        // Importar dos veces lo mismo no cambia ni duplica nada.
        let again = merge(&out, &code).unwrap();
        assert_eq!(serde_json::to_value(&again).unwrap(), serde_json::to_value(&out).unwrap());
    }

    #[test]
    fn the_api_and_features_in_use_here_survive() {
        // El móvil solo busca (sin descargas propias) y no usa la API; en el PC cuelga de ella Sonarr.
        let mut phone = Settings { feature_nntp: false, feature_indexers: true, features_chosen: true, ..Default::default() };
        phone.indexers.push(IndexerConfig { url: "https://nuevo.example".into(), ..Default::default() });
        let pc = Settings {
            features_chosen: true,
            api_enabled: true,
            api_key: "la-de-sonarr".into(),
            api_port: 6000,
            api_lan: true,
            ..Default::default()
        };
        let out = merge(&pc, &export(&phone).unwrap()).unwrap();
        assert!(out.api_enabled && out.api_lan && out.feature_nntp && out.feature_indexers);
        assert_eq!((out.api_key.as_str(), out.api_port, out.indexers.len()), ("la-de-sonarr", 6000, 1));
        // Con la API apagada aquí, la clave tampoco se pierde.
        let off = Settings { api_enabled: false, ..pc.clone() };
        assert_eq!(merge(&off, &export(&phone).unwrap()).unwrap().api_key, "la-de-sonarr");
        // En un equipo nuevo se copia la del otro.
        let out = merge(&Settings::default(), &export(&pc).unwrap()).unwrap();
        assert!(out.api_enabled);
        assert_eq!((out.api_key.as_str(), out.api_port), ("la-de-sonarr", 6000));
    }

    #[test]
    fn same_id_wins_over_same_account() {
        // En el otro dispositivo se cambió la cuenta del servidor 1 y se añadió la de antes con otro id.
        let server = |id: &str, user: &str| ServerConfig { id: id.into(), host: "news.example".into(), username: user.into(), ..Default::default() };
        let mut incoming = vec![server("nuevo", "ana"), server("1", "luis")];
        let map = union(&[server("1", "ana")], &mut incoming);
        let got: Vec<(&str, &str)> = incoming.iter().map(|s| (s.id.as_str(), s.username.as_str())).collect();
        assert_eq!(got, [("1", "luis"), ("nuevo", "ana")]);
        assert!(map.is_empty());
    }

    #[test]
    fn rejects_garbage() {
        assert!(preview("hola").is_err());
        assert!(preview("NEBULA1:!!!").is_err());
        assert!(preview("NEBULARX1:no-es-una-ip/abc").is_err());
    }

    #[test]
    fn link_codes_and_encryption() {
        let key = random_key();
        let code = format!("{}{}/{}", RX_PREFIX, "192.168.1.20:50123", b64().encode(key));
        assert_eq!(preview(&code).unwrap(), Preview::Receiver { address: "192.168.1.20:50123".into() });
        let (addr, k) = parse_link(&code, RX_PREFIX).unwrap();
        assert_eq!(addr.port(), 50123);
        let sealed = seal(&k, b"NEBULA1:abc", b"").unwrap();
        assert_eq!(open(&key, &sealed, b"").unwrap(), b"NEBULA1:abc");
        assert!(open(&random_key(), &sealed, b"").is_none());
        // La petición no vale como respuesta.
        assert!(open(&key, &seal(&key, b"x", TX_ASK).unwrap(), TX_REPLY).is_none());
        let code = code.replace(RX_PREFIX, TX_PREFIX);
        assert_eq!(preview(&code).unwrap(), Preview::Sender { address: "192.168.1.20:50123".into() });
        // Corto: cabe en un QR de pocos cuadros, que se lee a la primera.
        let qr = qrcode::QrCode::with_error_correction_level(code.as_bytes(), qrcode::EcLevel::M).unwrap();
        assert!(qr.width() <= 45, "{} cuadros", qr.width());
    }

    /// Abre un puerto como `start`, pero en 127.0.0.1. Devuelve su código y lo que contestó `serve`.
    async fn listen(role: Role, prefix: &str) -> (String, [u8; 32], oneshot::Sender<()>, tokio::task::JoinHandle<bool>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let key = random_key();
        let probes = UdpSocket::bind(addr).await.ok();
        let (stop, rx) = oneshot::channel();
        let task = tokio::spawn(serve(listener, probes, key, role, rx));
        (format!("{}{}/{}", prefix, addr, b64().encode(key)), key, stop, task)
    }

    #[tokio::test]
    async fn send_over_local_network() {
        let mut events = crate::bus::subscribe();
        let src = sample();
        let (target, _, _stop, task) = listen(Role::Receive, RX_PREFIX).await;
        // Una conexión que no dice nada no hace esperar a la buena.
        let (addr, _) = parse_link(&target, RX_PREFIX).unwrap();
        let _silent = TcpStream::connect(addr).await.unwrap();
        // Con otra clave se rechaza y se sigue esperando.
        let bad = format!("{}{}/{}", RX_PREFIX, addr, b64().encode(random_key()));
        assert!(send(&src, &bad).await.is_err());
        send(&src, &target).await.unwrap();
        assert!(task.await.unwrap());
        let code = loop {
            if let crate::bus::Event::TransferReceived(r) = events.recv().await.unwrap() {
                break r.code;
            }
        };
        let out = merge(&Settings::default(), &code).unwrap();
        assert_eq!(out.servers.len(), 3);
        assert_eq!(out.servers[0].password, src.servers[0].password);
    }

    #[tokio::test]
    async fn fetch_over_local_network() {
        let src = sample();
        let (source, key, stop, task) = listen(Role::Offer(Arc::new(export(&src).unwrap())), TX_PREFIX).await;
        let got = fetch(&source).await.unwrap();
        assert!(matches!(got.preview, Preview::Settings { servers: 3, indexers: 6, .. }));
        assert_eq!(merge(&Settings::default(), &got.code).unwrap().servers[2].password, src.servers[2].password);
        // Se puede volver a escanear mientras siga abierto; sin la clave no se da nada.
        assert!(fetch(&source).await.is_ok());
        let (addr, _) = parse_link(&source, TX_PREFIX).unwrap();
        let body = seal(&random_key(), b"", TX_ASK).unwrap();
        let (status, data) = post(addr, TX_PATH, body).await.unwrap();
        assert_eq!((status, &data[..]), (403, &b"Forbidden"[..]));
        // Un puerto que ofrece ajustes no acepta que le manden otros.
        let body = seal(&key, b"NEBULA1:abc", b"").unwrap();
        assert_eq!(post(addr, RX_PATH, body).await.unwrap().0, 400);
        // Contesta a la sonda con la que se le busca si su dirección no responde.
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        sock.send_to(PROBE, addr).await.unwrap();
        let mut buf = [0u8; 64];
        let (n, from) = tokio::time::timeout(Duration::from_secs(5), sock.recv_from(&mut buf)).await.unwrap().unwrap();
        assert_eq!((&buf[..n], from), (PROBE_REPLY, addr));
        // Cerrarlo desde la interfaz no avisa de que ha caducado.
        stop.send(()).unwrap();
        assert!(!task.await.unwrap());
    }
}
