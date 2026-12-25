// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Control remoto: la app de Android maneja el Nebula de un PC por la red local (o por Tailscale).
//!
//! - Descubrimiento: el PC responde a una sonda UDP en el puerto 5078 con su nombre, versión y
//!   puerto. El móvil la envía por difusión y lista los PCs que contestan.
//! - Emparejamiento: intercambio X25519. Los dos calculan un código de 6 dígitos a partir de la
//!   clave compartida, las dos claves públicas y un número al azar de cada uno; el PC lo muestra y
//!   pide aprobar, el móvil enseña el mismo código para comprobarlo. El móvil manda primero solo un
//!   resumen de lo suyo y lo enseña cuando ya tiene lo del PC: así alguien en medio se la juega a
//!   una entre un millón, en vez de poder probar claves hasta que los dos códigos coincidan. Por lo
//!   mismo, tras unos cuantos intentos sin terminar el PC deja de admitirlos un rato. Al aceptar, el PC
//!   genera un token y lo manda cifrado; el móvil no lo guarda hasta que se le dice que el código coincide.
//! - Sesión: TCP con mensajes de longitud fija. Tras un saludo con nonces de los dos lados, todo va
//!   cifrado con ChaCha20-Poly1305 y claves derivadas del token (una por sentido, nonce = contador).
//!   El móvil pide cosas (`{"id", "op", "args"}`) y el PC empuja la cola y el historial en directo.
//!   Lo que llega sin cifrar no se cree: un «no te conozco» puede venir de cualquiera de la red, así que
//!   el móvil lo enseña, pero no borra nada.
//! - El móvil solo puede ver la cola, el historial y las estadísticas, añadir NZB, pausar,
//!   reanudar, mover y borrar trabajos y cambiar el límite de velocidad. Nada de ajustes.
use crate::engine::{AddRequest, Engine};
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{broadcast, mpsc, oneshot, watch, Notify, Semaphore};
use x25519_dalek::{PublicKey, StaticSecret};

/// Puerto TCP por defecto y puerto UDP (fijo) de la sonda de descubrimiento.
pub const DEFAULT_PORT: u16 = 5078;
pub const DISCOVERY_PORT: u16 = 5078;
const PROBE: &[u8] = b"NEBULA-DISCOVER/1";
const PROTOCOL: u32 = 1;
/// Tamaño máximo de un mensaje antes de autenticarse y después (un NZB grande cabe de sobra).
const MAX_HELLO: usize = 8 * 1024;
const MAX_FRAME: usize = 96 * 1024 * 1024;
const CHUNK: usize = 64 * 1024;
/// Sin que llegue nada de un mensaje a medias, o de un móvil conectado, se da por perdido.
const QUIET: Duration = Duration::from_secs(90);
const PAIR_WAIT: Duration = Duration::from_secs(120);
/// Plazo para el primer mensaje de una sesión, que puede ser un NZB entero.
const FIRST_WAIT: Duration = Duration::from_secs(180);
/// Y para terminar cualquier otro.
const MAX_UPLOAD: Duration = Duration::from_secs(15 * 60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
/// Emparejamientos que pueden quedar sin terminar en ese tiempo antes de dejar de admitir más.
const MAX_TRIES: usize = 5;
const TRIES_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Conexiones que se atienden a la vez.
const MAX_CONNS: usize = 64;
/// Un PC que no contesta en este tiempo se ha dormido o no está.
const SILENCE: Duration = Duration::from_secs(25);

/// Lo que el móvil puede pedir. Todo lo demás se rechaza.
const OPS: &[&str] = &[
    "ping",
    "get_queue",
    "get_history",
    "get_stats",
    "get_indexer_stats",
    "get_job_files",
    "pause_job",
    "resume_job",
    "move_job",
    "remove_job",
    "set_paused",
    "set_speed_limit",
    "remove_history",
    "clear_history",
    "add_url",
    "add_nzb",
    "set_job_priority",
    "set_job_category",
    "get_vias",
];

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

fn random32() -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(uuid::Uuid::new_v4().as_bytes());
    h.update(uuid::Uuid::new_v4().as_bytes());
    h.update(uuid::Uuid::new_v4().as_bytes());
    h.finalize().into()
}

fn sha(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u32).to_be_bytes());
        h.update(p);
    }
    h.finalize().into()
}

/// Nombre de este equipo (el que verá el móvil).
pub fn host_name() -> String {
    #[cfg(windows)]
    let name = std::env::var("COMPUTERNAME").unwrap_or_default();
    #[cfg(unix)]
    let name = {
        let mut buf = [0u8; 256];
        let r = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
        if r == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            String::from_utf8_lossy(&buf[..end]).to_string()
        } else {
            String::new()
        }
    };
    #[cfg(not(any(windows, unix)))]
    let name = String::new();
    let name = name.trim().to_string();
    if name.is_empty() {
        "Nebula".into()
    } else {
        name
    }
}

// ---- Datos guardados: móviles emparejados (en el PC) y PCs emparejados (en el móvil) ----

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default, rename_all = "camelCase")]
struct Device {
    id: String,
    name: String,
    /// Token en base64. En disco va protegido como las contraseñas (DPAPI en Windows).
    token: String,
    /// El token cifrado cuando no se ha podido descifrar (llavero bloqueado): no se pierde al guardar.
    #[serde(skip)]
    locked: String,
    paired_at: u64,
    last_seen: u64,
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default, rename_all = "camelCase")]
struct Pc {
    id: String,
    name: String,
    /// La dirección con la que se emparejó. Puede ser una escrita a mano (la de Tailscale, por ejemplo),
    /// y no se cambia.
    addr: String,
    /// Otra en la que se le ha encontrado después en la red local.
    seen: String,
    token: String,
    #[serde(skip)]
    locked: String,
    paired_at: u64,
}

impl Pc {
    /// Dónde buscarlo: primero en la red local.
    fn addresses(&self) -> Vec<String> {
        let mut v = vec![self.seen.clone(), self.addr.clone()];
        v.retain(|a| !a.is_empty());
        v.dedup();
        v
    }
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default, rename_all = "camelCase")]
struct Store {
    /// Identificador de este dispositivo (estable).
    id: String,
    devices: Vec<Device>,
    pcs: Vec<Pc>,
}

static STORE: LazyLock<Mutex<(Option<PathBuf>, Store)>> = LazyLock::new(|| Mutex::new((None, Store::default())));

/// Carga los emparejamientos de `data/remote.json`.
pub fn init(data: &std::path::Path) {
    let path = data.join("remote.json");
    let mut s: Store = crate::store::read_backed(&path).or_aside().unwrap_or_default();
    s.devices.retain(|d| !d.token.is_empty());
    s.pcs.retain(|p| !p.token.is_empty());
    let mut unread = 0;
    let tokens = s.devices.iter_mut().map(|d| (&mut d.token, &mut d.locked)).chain(s.pcs.iter_mut().map(|p| (&mut p.token, &mut p.locked)));
    for (token, locked) in tokens {
        match crate::secrets::unprotect(token) {
            Some(t) => *token = t,
            None => {
                *locked = std::mem::take(token);
                unread += 1;
            }
        }
    }
    if unread > 0 {
        crate::lwarn!("{}", t!("log.secretsLocked", n = unread));
    }
    let fresh = s.id.is_empty();
    if fresh {
        s.id = crate::util::new_id();
    }
    *STORE.lock() = (Some(path), s);
    if fresh {
        save();
    }
}

fn save() {
    let (path, mut disk) = {
        let g = STORE.lock();
        (g.0.clone(), g.1.clone())
    };
    let Some(path) = path else { return };
    let tokens = disk.devices.iter_mut().map(|d| (&mut d.token, &d.locked)).chain(disk.pcs.iter_mut().map(|p| (&mut p.token, &p.locked)));
    for (token, locked) in tokens {
        *token = if !locked.is_empty() {
            locked.clone()
        } else {
            match crate::secrets::protect(token) {
                Some(t) => t,
                None => {
                    // Mejor el archivo de antes que uno sin los emparejamientos.
                    crate::lerror!("{}", t!("err.encrypt"));
                    return;
                }
            }
        };
    }
    if let Ok(json) = serde_json::to_string_pretty(&disk) {
        if let Err(e) = crate::store::write_backed(&path, json.as_bytes()) {
            crate::lerror!("{}", e);
        }
    }
}

fn my_id() -> String {
    STORE.lock().1.id.clone()
}

fn token_of(b64token: &str) -> Option<[u8; 32]> {
    b64().decode(b64token).ok()?.try_into().ok()
}

// ---- Mensajes ----

/// Lee un mensaje. No se puede cancelar a medias (en un `select!`, por ejemplo): lo leído se perdería.
async fn read_frame<R: AsyncRead + Unpin>(r: &mut R, max: usize) -> std::io::Result<Vec<u8>> {
    read_frame_with(r, max, || {}).await
}

/// `progress` se llama con cada trozo que llega.
async fn read_frame_with<R: AsyncRead + Unpin>(r: &mut R, max: usize, progress: impl Fn()) -> std::io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await?;
    let n = u32::from_be_bytes(len) as usize;
    if n > max {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "frame too big"));
    }
    // El tamaño lo dice el otro: la memoria se reserva según van llegando los datos. Y el plazo es
    // para cada trozo, no para el mensaje: un NZB grande por una conexión lenta tarda lo que tarde.
    let mut buf = Vec::new();
    while buf.len() < n {
        let at = buf.len();
        buf.resize(n.min(at + CHUNK), 0);
        let got = tokio::time::timeout(QUIET, r.read(&mut buf[at..])).await.map_err(|_| std::io::ErrorKind::TimedOut)??;
        if got == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf.truncate(at + got);
        progress();
    }
    Ok(buf)
}

async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, data: &[u8]) -> std::io::Result<()> {
    write_frame_with(w, data, || {}).await
}

/// `progress` se llama con cada trozo que sale.
async fn write_frame_with<W: AsyncWrite + Unpin>(w: &mut W, data: &[u8], progress: impl Fn()) -> std::io::Result<()> {
    w.write_all(&(data.len() as u32).to_be_bytes()).await?;
    for c in data.chunks(CHUNK) {
        w.write_all(c).await?;
        progress();
    }
    w.flush().await
}

async fn read_json<R: AsyncRead + Unpin>(r: &mut R) -> Result<Value, String> {
    let f = read_frame(r, MAX_HELLO).await.map_err(|e| e.to_string())?;
    serde_json::from_slice(&f).map_err(|_| t!("remote.protocol"))
}

async fn write_json<W: AsyncWrite + Unpin>(w: &mut W, v: &Value) -> Result<(), String> {
    write_frame(w, v.to_string().as_bytes()).await.map_err(|e| e.to_string())
}

/// Un sentido de la sesión cifrada. Cada mensaje usa el siguiente número como nonce, así que un
/// mensaje repetido, reordenado o de otra sesión no se puede descifrar.
struct Cipher {
    aead: ChaCha20Poly1305,
    ctr: u64,
}

impl Cipher {
    fn new(key: &[u8; 32]) -> Self {
        Self { aead: ChaCha20Poly1305::new(Key::from_slice(key)), ctr: 0 }
    }
    fn nonce(&mut self) -> [u8; 12] {
        let mut n = [0u8; 12];
        n[4..].copy_from_slice(&self.ctr.to_be_bytes());
        self.ctr += 1;
        n
    }
    fn seal(&mut self, plain: &[u8]) -> Vec<u8> {
        let n = self.nonce();
        self.aead.encrypt(Nonce::from_slice(&n), plain).unwrap_or_default()
    }
    fn open(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        let n = self.nonce();
        self.aead.decrypt(Nonce::from_slice(&n), data).ok()
    }
}

/// Claves de la sesión: (móvil → PC, PC → móvil).
fn session_keys(token: &[u8; 32], client_nonce: &[u8], server_nonce: &[u8]) -> ([u8; 32], [u8; 32]) {
    let base = sha(&[b"nebula-remote-v1", token, client_nonce, server_nonce]);
    (sha(&[&base, b"c2s"]), sha(&[&base, b"s2c"]))
}

/// Lo que cada uno aporta al emparejamiento: su clave pública y un número al azar.
#[derive(Clone, Copy)]
struct Offer {
    key: [u8; 32],
    nonce: [u8; 32],
}

impl Offer {
    fn new(secret: &StaticSecret) -> Self {
        Offer { key: *PublicKey::from(secret).as_bytes(), nonce: random32() }
    }
    fn parse(v: &Value) -> Option<Self> {
        Some(Offer { key: decode32(&v["pub"])?, nonce: decode32(&v["nonce"])? })
    }
    /// El resumen que manda antes el móvil: le compromete sin enseñar nada.
    fn commit(&self) -> [u8; 32] {
        sha(&[b"nebula-pair-commit", &self.key, &self.nonce])
    }
}

/// Código de 6 dígitos que deben ver igual el PC y el móvil (si alguien se mete en medio, no coincide).
fn pair_code(shared: &[u8; 32], phone: &Offer, pc: &Offer) -> String {
    let h = sha(&[b"nebula-pair-code-2", shared, &phone.key, &pc.key, &phone.nonce, &pc.nonce]);
    let n = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) % 1_000_000;
    format!("{:06}", n)
}

fn pair_box_key(shared: &[u8; 32]) -> [u8; 32] {
    sha(&[b"nebula-pair-key", shared])
}

fn decode32(v: &Value) -> Option<[u8; 32]> {
    b64().decode(v.as_str()?).ok()?.try_into().ok()
}

// ===========================================================================
// PC: servidor
// ===========================================================================

#[derive(Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct RemoteStatus {
    pub running: bool,
    pub error: Option<String>,
    /// Aviso que no impide funcionar (p. ej., no se pudo abrir el puerto de descubrimiento).
    pub warning: Option<String>,
    pub port: u16,
    pub name: String,
    /// Direcciones para añadir el PC a mano (IP:puerto).
    pub addresses: Vec<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct DeviceView {
    id: String,
    name: String,
    paired_at: u64,
    last_seen: u64,
    online: bool,
}

#[derive(Clone)]
enum Event {
    Queue(Arc<String>),
    History,
    Revoked(String),
}

static EVENTS: LazyLock<broadcast::Sender<Event>> = LazyLock::new(|| broadcast::channel(64).0);
static SERVER: LazyLock<tokio::sync::Mutex<Option<watch::Sender<bool>>>> = LazyLock::new(|| tokio::sync::Mutex::new(None));
static STATUS: LazyLock<Mutex<RemoteStatus>> = LazyLock::new(|| Mutex::new(RemoteStatus::default()));
static ONLINE: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
/// Emparejamientos esperando la respuesta del usuario en el PC.
static PAIRING: LazyLock<Mutex<HashMap<String, oneshot::Sender<bool>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// El historial para el móvil: sin las contraseñas de los archivos ni las rutas internas, que no usa.
fn history_view(e: &Engine) -> Value {
    let mut v = to_val(&e.history());
    for h in v.as_array_mut().into_iter().flatten().filter_map(Value::as_object_mut) {
        for k in ["password", "nzbPath", "workDir", "moving"] {
            h.remove(k);
        }
    }
    v
}

/// El motor avisa de cada cambio de la cola; solo se serializa si hay móviles conectados.
pub fn publish_queue<T: Serialize>(snap: &T) {
    if EVENTS.receiver_count() == 0 {
        return;
    }
    if let Ok(s) = serde_json::to_string(snap) {
        let _ = EVENTS.send(Event::Queue(Arc::new(s)));
    }
}

pub fn publish_history() {
    if EVENTS.receiver_count() > 0 {
        let _ = EVENTS.send(Event::History);
    }
}

pub fn status() -> RemoteStatus {
    STATUS.lock().clone()
}

fn set_status(st: RemoteStatus) {
    *STATUS.lock() = st.clone();
    crate::bus::emit(crate::bus::Event::RemoteStatus(st));
}

pub fn devices() -> Vec<DeviceView> {
    let online = ONLINE.lock();
    let mut out: Vec<DeviceView> = STORE
        .lock()
        .1
        .devices
        .iter()
        .map(|d| DeviceView {
            id: d.id.clone(),
            name: d.name.clone(),
            paired_at: d.paired_at,
            last_seen: d.last_seen,
            online: online.get(&d.id).copied().unwrap_or(0) > 0,
        })
        .collect();
    out.sort_by(|a, b| b.paired_at.cmp(&a.paired_at));
    out
}

fn emit_devices() {
    crate::bus::emit(crate::bus::Event::RemoteDevices(devices()));
}

/// Quita un móvil emparejado y corta su conexión si está conectado.
pub fn revoke(id: &str) {
    let name = {
        let mut g = STORE.lock();
        let name = g.1.devices.iter().find(|d| d.id == id).map(|d| d.name.clone());
        g.1.devices.retain(|d| d.id != id);
        name
    };
    save();
    let _ = EVENTS.send(Event::Revoked(id.to_string()));
    if let Some(n) = name {
        crate::linfo!("{}", t!("log.remote.revoked", name = n));
    }
    emit_devices();
}

/// Respuesta del usuario del PC a una petición de emparejamiento.
pub fn answer_pairing(req: &str, ok: bool) {
    if let Some(tx) = PAIRING.lock().remove(req) {
        let _ = tx.send(ok);
    }
}

/// Arranca, para o reinicia el control remoto según los ajustes.
pub fn restart(e: &Arc<Engine>) {
    let e = e.clone();
    crate::rt::spawn(async move {
        let mut ctl = SERVER.lock().await;
        let was_running = ctl.is_some();
        TRIES.lock().clear();
        if let Some(stop) = ctl.take() {
            let _ = stop.send(true);
            // Deja que el puerto se libere antes de volver a abrirlo.
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        let (enabled, port) = {
            let s = e.settings.read();
            (s.remote_enabled, if s.remote_port == 0 { DEFAULT_PORT } else { s.remote_port })
        };
        let name = host_name();
        if !enabled {
            if was_running {
                crate::linfo!("{}", t!("log.remote.stopped"));
            }
            set_status(RemoteStatus { port, name, ..Default::default() });
            return;
        }
        let listener = match TcpListener::bind(("0.0.0.0", port)).await {
            Ok(l) => l,
            Err(err) => {
                let msg = if err.kind() == std::io::ErrorKind::AddrInUse {
                    t!("remote.portInUse", port = port)
                } else {
                    t!("remote.bindFailed", port = port, error = err)
                };
                crate::lerror!("{}", msg);
                set_status(RemoteStatus { error: Some(msg), port, name, ..Default::default() });
                return;
            }
        };
        let (stop_tx, stop_rx) = watch::channel(false);
        let mut warning = None;
        match bind_udp(DISCOVERY_PORT).await {
            Ok(sock) => {
                crate::rt::spawn(answer_probes(sock, port, stop_rx.clone()));
            }
            Err(err) => {
                let msg = t!("log.remote.noDiscovery", port = DISCOVERY_PORT, error = err);
                crate::lwarn!("{}", msg);
                warning = Some(msg);
            }
        }
        crate::rt::spawn(accept_loop(e.clone(), listener, stop_rx));
        *ctl = Some(stop_tx);
        let addresses = crate::api::lan_ip().map(|ip| vec![SocketAddr::new(ip, port).to_string()]).unwrap_or_default();
        crate::linfo!("{}", t!("log.remote.started", port = port));
        set_status(RemoteStatus { running: true, error: None, warning, port, name, addresses });
    });
}

async fn bind_udp(port: u16) -> std::io::Result<UdpSocket> {
    let s = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port))?;
    s.set_nonblocking(true)?;
    UdpSocket::from_std(s)
}

fn probe_reply(port: u16) -> Vec<u8> {
    json!({
        "app": "nebula",
        "v": PROTOCOL,
        "id": my_id(),
        "name": host_name(),
        "version": env!("CARGO_PKG_VERSION"),
        "port": port,
    })
    .to_string()
    .into_bytes()
}

async fn answer_probes(sock: UdpSocket, port: u16, mut stop: watch::Receiver<bool>) {
    let mut buf = [0u8; 256];
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            r = sock.recv_from(&mut buf) => match r {
                Ok((n, from)) if &buf[..n] == PROBE => {
                    let _ = sock.send_to(&probe_reply(port), from).await;
                }
                Ok(_) => {}
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    }
}

async fn accept_loop(e: Arc<Engine>, listener: TcpListener, mut stop: watch::Receiver<bool>) {
    let free = Arc::new(Semaphore::new(MAX_CONNS));
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            r = listener.accept() => match r {
                Ok((sock, peer)) => {
                    let Ok(place) = free.clone().try_acquire_owned() else { continue };
                    let _ = sock.set_nodelay(true);
                    let e = e.clone();
                    let stop = stop.clone();
                    tokio::spawn(async move {
                        serve_client(e, sock, peer, stop).await;
                        drop(place);
                    });
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    }
}

async fn serve_client(e: Arc<Engine>, mut sock: TcpStream, peer: SocketAddr, stop: watch::Receiver<bool>) {
    let hello = match tokio::time::timeout(Duration::from_secs(10), read_json(&mut sock)).await {
        Ok(Ok(v)) => v,
        _ => return,
    };
    if hello["t"] != "hello" {
        return;
    }
    match hello["mode"].as_str() {
        Some("pair") => serve_pair(&e, sock, &hello, peer).await,
        Some("auth") => serve_session(e, sock, &hello, stop).await,
        _ => {}
    }
}

/// Ocupa el emparejamiento (solo uno a la vez) y lo suelta pase lo que pase.
struct PairSlot(String);

impl PairSlot {
    fn take() -> Option<(Self, oneshot::Receiver<bool>)> {
        let mut g = PAIRING.lock();
        if !g.is_empty() {
            return None;
        }
        let req = crate::util::new_id();
        let (tx, rx) = oneshot::channel();
        g.insert(req.clone(), tx);
        Some((PairSlot(req), rx))
    }
}

impl Drop for PairSlot {
    fn drop(&mut self) {
        PAIRING.lock().remove(&self.0);
        crate::bus::emit(crate::bus::Event::RemotePairClosed(json!({ "req": self.0 })));
    }
}

/// Cuándo han quedado sin terminar los últimos emparejamientos.
static TRIES: Mutex<VecDeque<Instant>> = Mutex::new(VecDeque::new());

fn recent_tries() -> usize {
    let mut t = TRIES.lock();
    while t.front().is_some_and(|x| x.elapsed() > TRIES_WINDOW) {
        t.pop_front();
    }
    t.len()
}

/// Un intento de emparejamiento. Cuenta como fallido si no se da por bueno.
struct Try<'a> {
    e: &'a Engine,
    from: IpAddr,
    good: bool,
}

impl Drop for Try<'_> {
    fn drop(&mut self) {
        if self.good {
            return TRIES.lock().clear();
        }
        crate::lwarn!("{}", t!("log.remote.pairUnfinished", from = self.from));
        TRIES.lock().push_back(Instant::now());
        if recent_tries() == MAX_TRIES {
            let msg = t!("remote.pairBlocked", from = self.from, minutes = TRIES_WINDOW.as_secs() / 60);
            crate::lerror!("{}", msg);
            self.e.toast("error", msg);
        }
    }
}

async fn serve_pair(e: &Arc<Engine>, mut sock: TcpStream, hello: &Value, peer: SocketAddr) {
    let device = hello["device"].as_str().unwrap_or("").trim().to_string();
    let name: String = hello["name"].as_str().unwrap_or("").trim().chars().take(60).collect();
    let name = if name.is_empty() { t!("remote.unnamedPhone") } else { name };
    if device.is_empty() || device.len() > 64 {
        return;
    }
    // Un móvil anterior a la 1.13 manda su clave directamente: no se acepta (ver arriba).
    let Some(commit) = decode32(&hello["commit"]) else {
        let _ = write_json(&mut sock, &json!({ "t": "error", "code": "old" })).await;
        crate::lwarn!("{}", t!("log.remote.oldPhone", name = name));
        return;
    };
    if recent_tries() >= MAX_TRIES {
        let _ = write_json(&mut sock, &json!({ "t": "error", "code": "busy", "why": "blocked" })).await;
        return;
    }
    let Some((slot, answer)) = PairSlot::take() else {
        let _ = write_json(&mut sock, &json!({ "t": "error", "code": "busy" })).await;
        return;
    };
    // Desde aquí el otro ya puede saber qué código saldría: irse ahora cuenta como un intento.
    let mut attempt = Try { e, from: peer.ip(), good: false };
    let secret = StaticSecret::from(random32());
    let mine = Offer::new(&secret);
    let reply = json!({
        "t": "pairing",
        "pub": b64().encode(mine.key),
        "nonce": b64().encode(mine.nonce),
        "id": my_id(),
        "name": host_name(),
        "version": env!("CARGO_PKG_VERSION"),
    });
    if write_json(&mut sock, &reply).await.is_err() {
        return;
    }
    // Ahora el móvil enseña lo suyo, que tiene que ser lo que había resumido.
    let theirs = match tokio::time::timeout(Duration::from_secs(10), read_json(&mut sock)).await {
        Ok(Ok(v)) => Offer::parse(&v),
        _ => None,
    };
    let Some(theirs) = theirs.filter(|o| o.commit() == commit) else {
        let _ = write_json(&mut sock, &json!({ "t": "error", "code": "rejected" })).await;
        return;
    };
    let shared = *secret.diffie_hellman(&PublicKey::from(theirs.key)).as_bytes();
    let code = pair_code(&shared, &theirs, &mine);
    crate::bus::emit(crate::bus::Event::RemotePairRequest(json!({ "req": slot.0, "name": name, "code": code, "from": peer.ip().to_string() })));
    e.show_main();
    e.notify_os(&t!("remote.pairNotifyTitle"), &t!("remote.pairNotifyBody", name = name, code = code));
    // Se espera la respuesta en el PC; si el móvil se va antes, se cancela.
    let ok = tokio::select! {
        r = answer => r.unwrap_or(false),
        _ = tokio::time::sleep(PAIR_WAIT) => false,
        _ = read_frame(&mut sock, MAX_HELLO) => false,
    };
    drop(slot);
    if !ok {
        let _ = write_json(&mut sock, &json!({ "t": "error", "code": "rejected" })).await;
        return;
    }
    let token = random32();
    {
        let mut g = STORE.lock();
        g.1.devices.retain(|d| d.id != device);
        g.1.devices.push(Device {
            id: device.clone(),
            name: name.clone(),
            token: b64().encode(token),
            locked: String::new(),
            paired_at: crate::util::now_secs(),
            last_seen: crate::util::now_secs(),
        });
    }
    save();
    let mut c = Cipher::new(&pair_box_key(&shared));
    let sealed = c.seal(&token);
    let sent = write_json(&mut sock, &json!({ "t": "paired", "box": b64().encode(sealed) })).await.is_ok();
    // El móvil dice si allí también han visto el mismo código (los de antes de la 1.13.3 no lo preguntan).
    if hello["confirm"] == true {
        let done = match tokio::time::timeout(PAIR_WAIT, read_json(&mut sock)).await {
            Ok(Ok(v)) => v["t"] == "done",
            _ => false,
        };
        if !sent || !done {
            revoke(&device);
            return;
        }
    }
    attempt.good = true;
    crate::linfo!("{}", t!("log.remote.paired", name = name));
    emit_devices();
}

/// Si el móvil sigue emparejado, y con este token.
fn still_paired(device: &str, token: &[u8; 32]) -> bool {
    STORE.lock().1.devices.iter().any(|d| d.id == device && token_of(&d.token).as_ref() == Some(token))
}

/// El primer mensaje de una sesión, cuando aún no se sabe si quien habla tiene el token. Suele ser un ping;
/// los móviles de antes de la 1.13.3 mandan a veces un NZB entero, y de esos se recibe uno cada vez.
async fn read_first<R: AsyncRead + Unpin>(rd: &mut R) -> std::io::Result<Vec<u8>> {
    static BIG: Semaphore = Semaphore::const_new(1);
    let mut len = [0u8; 4];
    rd.read_exact(&mut len).await?;
    let _alone = match u32::from_be_bytes(len) as usize > MAX_HELLO {
        true => BIG.acquire().await.ok(),
        false => None,
    };
    read_frame(&mut std::io::Cursor::new(len).chain(rd), MAX_FRAME).await
}

struct OnlineGuard(String);
impl Drop for OnlineGuard {
    fn drop(&mut self) {
        {
            let mut o = ONLINE.lock();
            if let Some(n) = o.get_mut(&self.0) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    o.remove(&self.0);
                }
            }
        }
        emit_devices();
    }
}

async fn serve_session(e: Arc<Engine>, mut sock: TcpStream, hello: &Value, mut stop: watch::Receiver<bool>) {
    // Antes de mirar si está emparejado: si se le quita entretanto, que el aviso no se pierda.
    let mut events = EVENTS.subscribe();
    let device = hello["device"].as_str().unwrap_or("").to_string();
    let client_nonce = hello["nonce"].as_str().and_then(|n| b64().decode(n).ok()).unwrap_or_default();
    let found = {
        let g = STORE.lock();
        g.1.devices.iter().find(|d| d.id == device).map(|d| (d.name.clone(), token_of(&d.token)))
    };
    let Some((dev_name, token)) = found else {
        // Con nuestro id: si el móvil buscaba a otro PC que antes tenía esta IP, sabe que no es él.
        let _ = write_json(&mut sock, &json!({ "t": "error", "code": "unauthorized", "id": my_id() })).await;
        return;
    };
    // Emparejado, pero su token no se puede leer ahora (llavero bloqueado): que lo intente luego.
    let Some(token) = token else { return };
    if client_nonce.len() != 16 {
        return;
    }
    let server_nonce: [u8; 16] = random32()[..16].try_into().unwrap_or_default();
    let welcome = json!({
        "t": "welcome",
        "nonce": b64().encode(server_nonce),
        "id": my_id(),
        "name": host_name(),
        "version": env!("CARGO_PKG_VERSION"),
    });
    if write_json(&mut sock, &welcome).await.is_err() {
        return;
    }
    let (c2s, s2c) = session_keys(&token, &client_nonce, &server_nonce);
    let mut rx_cipher = Cipher::new(&c2s);
    let mut tx_cipher = Cipher::new(&s2c);
    let (mut rd, mut wr) = sock.into_split();
    // El primer mensaje del móvil demuestra que tiene el token: hasta entonces no se le manda nada.
    let first = match tokio::time::timeout(FIRST_WAIT, read_first(&mut rd)).await {
        Ok(Ok(f)) => f,
        _ => return,
    };
    let Some(first) = rx_cipher.open(&first).filter(|_| still_paired(&device, &token)) else { return };

    {
        let mut g = STORE.lock();
        if let Some(d) = g.1.devices.iter_mut().find(|d| d.id == device) {
            d.last_seen = crate::util::now_secs();
        }
    }
    save();
    *ONLINE.lock().entry(device.clone()).or_default() += 1;
    let _guard = OnlineGuard(device.clone());
    emit_devices();

    // Última vez que ha llegado o salido algo, aunque sea un trozo de un mensaje.
    let alive = Arc::new(Mutex::new(Instant::now()));
    let (out_tx, mut out_rx) = mpsc::channel::<String>(64);
    let sent = alive.clone();
    let writer = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            let sealed = tx_cipher.seal(msg.as_bytes());
            if write_frame_with(&mut wr, &sealed, || *sent.lock() = Instant::now()).await.is_err() {
                break;
            }
        }
        let _ = wr.shutdown().await;
    });
    // Lectura en una tarea aparte: con un NZB a medio llegar, cada cambio de la cola cortaba la
    // lectura y perdía lo que llevaba.
    let (frames_tx, mut frames) = mpsc::channel::<Vec<u8>>(8);
    let received = alive.clone();
    let reader = tokio::spawn(async move {
        while let Ok(f) = read_frame_with(&mut rd, MAX_FRAME, || *received.lock() = Instant::now()).await {
            if frames_tx.send(f).await.is_err() {
                break;
            }
        }
    });
    let mut check = tokio::time::interval(Duration::from_secs(5));
    let phone = Phone { id: device.clone(), name: dev_name, token };
    // Estado inicial: la cola y el historial.
    let _ = out_tx.send(format!("{{\"ev\":\"queue\",\"data\":{}}}", serde_json::to_string(&e.snapshot()).unwrap_or_default())).await;
    let _ = out_tx.send(json!({ "ev": "history", "data": history_view(&e) }).to_string()).await;
    spawn_request(&e, &phone, first, &out_tx);

    loop {
        // Se le ha quitado: a mitad de un aviso perdido, o emparejado otra vez con otro token.
        let mut gone = false;
        tokio::select! {
            _ = stop.changed() => break,
            ev = events.recv() => match ev {
                Ok(Event::Queue(s)) => {
                    // Si el móvil va lento, se salta una actualización antes que acumularlas.
                    let _ = out_tx.try_send(format!("{{\"ev\":\"queue\",\"data\":{}}}", s));
                }
                Ok(Event::History) => {
                    let _ = out_tx.send(json!({ "ev": "history", "data": history_view(&e) }).to_string()).await;
                }
                Ok(Event::Revoked(id)) => gone = id == device,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    gone = !still_paired(&device, &token);
                    let _ = out_tx.send(json!({ "ev": "history", "data": history_view(&e) }).to_string()).await;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
            f = frames.recv() => {
                let Some(f) = f else { break };
                let Some(plain) = rx_cipher.open(&f) else { break };
                spawn_request(&e, &phone, plain, &out_tx);
            }
            _ = check.tick() => {
                // Si no se le manda nada, el móvil hace un ping cada pocos segundos: tanto silencio
                // es que se ha ido sin despedirse.
                if alive.lock().elapsed() > QUIET {
                    break;
                }
                gone = !still_paired(&device, &token);
            }
        }
        if gone {
            let _ = out_tx.send(json!({ "ev": "revoked" }).to_string()).await;
            break;
        }
    }
    reader.abort();
    drop(out_tx);
    let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
}

/// El móvil de una sesión.
#[derive(Clone)]
struct Phone {
    id: String,
    name: String,
    token: [u8; 32],
}

fn spawn_request(e: &Arc<Engine>, phone: &Phone, plain: Vec<u8>, out: &mpsc::Sender<String>) {
    let e = e.clone();
    let out = out.clone();
    let phone = phone.clone();
    tokio::spawn(async move {
        // Puede que se le haya quitado justo antes de llegar esto.
        if !still_paired(&phone.id, &phone.token) {
            return;
        }
        let Ok(req) = serde_json::from_slice::<Value>(&plain) else { return };
        let id = req["id"].clone();
        let op = req["op"].as_str().unwrap_or("").to_string();
        let res = handle_op(&e, &phone.name, &op, &req["args"]).await;
        let msg = match res {
            Ok(v) => json!({ "id": id, "ok": v }),
            Err(err) => json!({ "id": id, "err": err }),
        };
        let _ = out.send(msg.to_string()).await;
    });
}

fn arg_str<'a>(a: &'a Value, k: &str) -> &'a str {
    a[k].as_str().unwrap_or("")
}

/// Ejecuta en el PC lo que pide el móvil (solo lo que está en OPS).
async fn handle_op(e: &Arc<Engine>, dev_name: &str, op: &str, a: &Value) -> Result<Value, String> {
    if !OPS.contains(&op) {
        return Err(t!("remote.notAllowed"));
    }
    match op {
        "ping" => Ok(json!("pong")),
        "get_queue" => Ok(to_val(&e.snapshot())),
        "get_history" => Ok(history_view(e)),
        "get_stats" => Ok(to_val(&e.stats())),
        "get_indexer_stats" => Ok(to_val(&e.indexer_stats())),
        "get_job_files" => Ok(to_val(&e.job_files(arg_str(a, "id")))),
        "pause_job" => {
            e.pause_job(arg_str(a, "id"));
            Ok(Value::Null)
        }
        "resume_job" => {
            e.resume_job(arg_str(a, "id"));
            Ok(Value::Null)
        }
        "move_job" => {
            e.move_job(arg_str(a, "id"), a["to"].as_u64().unwrap_or(0) as usize);
            Ok(Value::Null)
        }
        "set_job_priority" => {
            e.set_job_priority(arg_str(a, "id"), a["priority"].as_i64().unwrap_or(0) as i32);
            Ok(Value::Null)
        }
        "set_job_category" => {
            e.set_job_category(arg_str(a, "id"), arg_str(a, "category"));
            Ok(Value::Null)
        }
        "remove_job" => {
            e.remove_job(arg_str(a, "id"), a["deleteFiles"].as_bool().unwrap_or(false));
            Ok(Value::Null)
        }
        "set_paused" => {
            e.set_paused(a["paused"].as_bool().unwrap_or(false));
            Ok(Value::Null)
        }
        "set_speed_limit" => {
            e.set_speed_limit(a["kbps"].as_u64().unwrap_or(0))?;
            Ok(Value::Null)
        }
        "remove_history" => {
            e.remove_history(arg_str(a, "id"), a["deleteFiles"].as_bool().unwrap_or(false));
            history_changed();
            Ok(Value::Null)
        }
        "clear_history" => {
            e.clear_history(a["onlyCompleted"].as_bool().unwrap_or(true));
            history_changed();
            Ok(Value::Null)
        }
        "add_url" => {
            let url = arg_str(a, "url").trim().to_string();
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return Err(t!("err.invalidLink"));
            }
            let (data, f) = e.grab_nzb( &url, None).await?;
            // Desde la búsqueda del móvil llega el título del resultado: manda sobre el del archivo.
            let (name, strong) = match arg_str(a, "name").trim() {
                "" => (f.filename.unwrap_or_default(), f.strong),
                n => (n.to_string(), true),
            };
            add_nzb(e, dev_name, data, name, strong, url, arg_add(a)).await
        }
        "add_nzb" => {
            let data = b64().decode(arg_str(a, "data")).map_err(|_| t!("remote.protocol"))?;
            let name = arg_str(a, "name").to_string();
            add_nzb(e, dev_name, data, name.clone(), true, name, arg_add(a)).await
        }
        "get_vias" => Ok(vias(e)),
        _ => Err(t!("remote.notAllowed")),
    }
}

/// Método pedido por el móvil: "nntp", "nntp:<servidor>" o el id de un servicio debrid de este PC.
fn arg_via(a: &Value) -> Option<String> {
    a["via"].as_str().map(str::trim).filter(|v| !v.is_empty() && v.len() <= 80).map(str::to_string)
}

/// Lo que el móvil puede elegir al añadir: método, categoría y categorías Newznab del resultado.
struct AddArgs {
    via: Option<String>,
    category: Option<String>,
    newznab: Vec<u32>,
}

fn arg_add(a: &Value) -> AddArgs {
    AddArgs {
        via: arg_via(a),
        category: a["category"].as_str().map(str::trim).filter(|v| !v.is_empty() && v.len() <= 80).map(str::to_string),
        newznab: a["newznab"]
            .as_array()
            .map(|l| l.iter().filter_map(Value::as_u64).take(20).map(|n| n as u32).collect())
            .unwrap_or_default(),
    }
}

/// Formas de descargar que tiene este PC (sin contraseñas ni API keys), para el menú del móvil.
fn vias(e: &Engine) -> Value {
    let s = e.settings.read();
    let servers: Vec<Value> = s
        .servers
        .iter()
        .filter(|x| x.enabled && !x.host.trim().is_empty())
        .map(|x| json!({ "id": x.id, "name": x.name, "host": x.host, "priority": x.priority }))
        .collect();
    let debrid: Vec<Value> = s
        .debrid
        .iter()
        .filter(|d| d.usable())
        .map(|d| json!({ "id": d.id, "kind": d.kind, "name": d.name }))
        .collect();
    let categories: Vec<&str> = s.categories.iter().map(|c| c.name.as_str()).collect();
    json!({ "servers": servers, "debrid": debrid, "downloadVia": s.download_via, "categories": categories })
}

fn to_val<T: Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or_default()
}

fn history_changed() {
    crate::bus::emit(crate::bus::Event::History);
    publish_history();
}

/// Añade un NZB a la cola del PC con las opciones por defecto (como "Añadir con un clic").
async fn add_nzb(
    e: &Arc<Engine>,
    dev_name: &str,
    data: Vec<u8>,
    name: String,
    strong: bool,
    source: String,
    args: AddArgs,
) -> Result<Value, String> {
    let engine = e.clone();
    let preview = tokio::task::spawn_blocking(move || engine.register_pending(data, &name, strong, source))
        .await
        .map_err(|_| t!("err.internal"))??;
    let req = AddRequest {
        via: args.via,
        category: args.category,
        newznab: args.newznab,
        ..AddRequest::with_defaults(&preview, e.settings.read().add_paused)
    };
    let id = e.add_job(req)?;
    crate::linfo!("{}", t!("log.remote.added", device = dev_name, name = preview.name));
    e.toast("info", t!("remote.addedToast", device = dev_name, name = preview.name));
    Ok(json!({ "id": id, "name": preview.name }))
}

// ===========================================================================
// Móvil: cliente
// ===========================================================================

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Found {
    pub id: String,
    pub name: String,
    pub version: String,
    pub addr: String,
    pub paired: bool,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PcView {
    pub id: String,
    pub name: String,
    pub addr: String,
    pub paired_at: u64,
}

pub fn pcs() -> Vec<PcView> {
    STORE
        .lock()
        .1
        .pcs
        .iter()
        .map(|p| PcView { id: p.id.clone(), name: p.name.clone(), addr: p.addr.clone(), paired_at: p.paired_at })
        .collect()
}

pub fn forget(id: &str) {
    STORE.lock().1.pcs.retain(|p| p.id != id);
    save();
    if SESSION.lock().as_ref().is_some_and(|s| s.pc_id == id) {
        disconnect();
    }
}

fn parse_found(data: &[u8], from: SocketAddr) -> Option<Found> {
    let v: Value = serde_json::from_slice(data).ok()?;
    if v["app"] != "nebula" {
        return None;
    }
    let port = v["port"].as_u64().filter(|p| *p > 0 && *p <= 65535)? as u16;
    let id = v["id"].as_str()?.to_string();
    let paired = STORE.lock().1.pcs.iter().any(|p| p.id == id);
    Some(Found {
        id,
        name: v["name"].as_str().unwrap_or("Nebula").to_string(),
        version: v["version"].as_str().unwrap_or("").to_string(),
        addr: SocketAddr::new(from.ip(), port).to_string(),
        paired,
    })
}

/// Busca PCs con Nebula en la red local (difusión UDP). Tarda `wait`.
pub async fn discover(wait: Duration) -> Vec<Found> {
    let Ok(sock) = bind_udp(0).await else { return Vec::new() };
    let _ = sock.set_broadcast(true);
    let targets = crate::transfer::broadcast_targets(DISCOVERY_PORT);
    let me = my_id();
    let mut found: Vec<Found> = Vec::new();
    let deadline = Instant::now() + wait;
    let mut next_probe = Instant::now();
    let mut buf = [0u8; 1024];
    while Instant::now() < deadline {
        if Instant::now() >= next_probe {
            for t in &targets {
                let _ = sock.send_to(PROBE, t).await;
            }
            next_probe = Instant::now() + Duration::from_millis(600);
        }
        let left = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(300));
        if let Ok(Ok((n, from))) = tokio::time::timeout(left, sock.recv_from(&mut buf)).await {
            if let Some(f) = parse_found(&buf[..n], from) {
                if f.id != me && !found.iter().any(|x| x.id == f.id) {
                    found.push(f);
                }
            }
        }
    }
    found.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    found
}

/// "192.168.1.20", "192.168.1.20:5078" o "[fd7a::1]:5078" → dirección con puerto.
pub fn normalize_addr(input: &str) -> Result<String, String> {
    let s = input.trim().trim_start_matches("http://").trim_end_matches('/');
    if s.is_empty() {
        return Err(t!("remote.badAddress"));
    }
    if let Ok(a) = s.parse::<SocketAddr>() {
        return Ok(a.to_string());
    }
    if let Ok(ip) = s.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, DEFAULT_PORT).to_string());
    }
    // Nombre de equipo (p. ej., MagicDNS de Tailscale), con o sin puerto.
    let (host, port) = match s.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| t!("remote.badAddress"))?),
        None => (s, DEFAULT_PORT),
    };
    if host.is_empty() || !host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
        return Err(t!("remote.badAddress"));
    }
    Ok(format!("{}:{}", host, port))
}

async fn dial(addr: &str) -> Result<TcpStream, String> {
    match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
        Ok(Ok(s)) => {
            let _ = s.set_nodelay(true);
            Ok(s)
        }
        _ => Err(t!("remote.unreachable", address = addr)),
    }
}

fn server_error(v: &Value, pc: &str) -> String {
    match v["code"].as_str() {
        Some("unauthorized") => t!("remote.unauthorized", name = pc),
        Some("rejected") => t!("remote.rejected"),
        Some("busy") if v["why"] == "blocked" => t!("remote.blocked"),
        Some("busy") => t!("remote.busy"),
        _ => t!("remote.protocol"),
    }
}

/// Lo que contesta el usuario del móvil sobre el código: `None` mientras no diga nada.
static PAIR_ANSWER: LazyLock<watch::Sender<Option<bool>>> = LazyLock::new(|| watch::Sender::new(None));

pub fn cancel_pairing() {
    PAIR_ANSWER.send_replace(Some(false));
}

/// El usuario del móvil dice que el código es el mismo que sale en el PC.
pub fn confirm_pairing() {
    PAIR_ANSWER.send_replace(Some(true));
}

/// Empareja este móvil con el PC de `addr`. Mientras se espera la aprobación, emite `remote-pair-code`
/// con el código que debe salir también en el PC, y otra vez con `accepted` cuando allí lo aprueban. No se
/// da por bueno hasta que aquí se diga que coincide (`confirm_pairing`): si no, cualquier equipo que
/// contestara en esa dirección se haría pasar por el PC.
pub async fn pair(addr: &str, name: &str) -> Result<PcView, String> {
    let addr = normalize_addr(addr)?;
    PAIR_ANSWER.send_replace(None);
    let mut answer = PAIR_ANSWER.subscribe();
    let mut sock = dial(&addr).await?;
    let secret = StaticSecret::from(random32());
    let mine = Offer::new(&secret);
    let hello = json!({
        "t": "hello",
        "v": PROTOCOL,
        "mode": "pair",
        "device": my_id(),
        "name": name,
        "commit": b64().encode(mine.commit()),
        "confirm": true,
    });
    write_json(&mut sock, &hello).await.map_err(|_| t!("remote.unreachable", address = addr))?;
    let reply = tokio::time::timeout(Duration::from_secs(10), read_json(&mut sock))
        .await
        .map_err(|_| t!("remote.unreachable", address = addr))?
        // Un PC anterior a la 1.13 no entiende el saludo y cuelga.
        .map_err(|_| t!("remote.pcOld"))?;
    if reply["t"] != "pairing" {
        return Err(server_error(&reply, &addr));
    }
    let theirs = Offer::parse(&reply).ok_or_else(|| t!("remote.pcOld"))?;
    write_json(&mut sock, &json!({ "t": "reveal", "pub": b64().encode(mine.key), "nonce": b64().encode(mine.nonce) }))
        .await
        .map_err(|_| t!("remote.unreachable", address = addr))?;
    let pc_id = reply["id"].as_str().unwrap_or("").to_string();
    let pc_name = reply["name"].as_str().unwrap_or("Nebula").to_string();
    if pc_id.is_empty() {
        return Err(t!("remote.protocol"));
    }
    let shared = *secret.diffie_hellman(&PublicKey::from(theirs.key)).as_bytes();
    let code = pair_code(&shared, &mine, &theirs);
    let tell = |accepted: bool| crate::bus::emit(crate::bus::Event::RemotePairCode(json!({ "code": code, "name": pc_name, "accepted": accepted })));
    tell(false);
    let done = tokio::select! {
        r = tokio::time::timeout(PAIR_WAIT + Duration::from_secs(10), read_json(&mut sock)) => r,
        _ = answer.wait_for(|a| *a == Some(false)) => return Err(t!("remote.cancelled")),
    };
    let done = match done {
        Ok(Ok(v)) => v,
        Ok(Err(_)) => return Err(t!("remote.rejected")),
        Err(_) => return Err(t!("remote.pairTimeout")),
    };
    if done["t"] != "paired" {
        return Err(server_error(&done, &pc_name));
    }
    let sealed = done["box"].as_str().and_then(|s| b64().decode(s).ok()).ok_or_else(|| t!("remote.protocol"))?;
    let token = Cipher::new(&pair_box_key(&shared)).open(&sealed).ok_or_else(|| t!("remote.protocol"))?;
    // En el PC ya lo han aceptado: falta que aquí digan que el código es el mismo.
    if answer.borrow().is_none() {
        tell(true);
    }
    let same = tokio::time::timeout(PAIR_WAIT, answer.wait_for(Option::is_some)).await.ok().and_then(Result::ok).and_then(|a| *a);
    if same != Some(true) {
        let _ = write_json(&mut sock, &json!({ "t": "no" })).await;
        return Err(t!("remote.cancelled"));
    }
    let _ = write_json(&mut sock, &json!({ "t": "done" })).await;
    let pc = Pc { id: pc_id, name: pc_name, addr, seen: String::new(), token: b64().encode(token), locked: String::new(), paired_at: crate::util::now_secs() };
    {
        let mut g = STORE.lock();
        g.1.pcs.retain(|p| p.id != pc.id);
        g.1.pcs.push(pc.clone());
    }
    save();
    Ok(PcView { id: pc.id, name: pc.name, addr: pc.addr, paired_at: pc.paired_at })
}

/// Conexión autenticada con un PC.
struct Conn {
    rd: OwnedReadHalf,
    wr: OwnedWriteHalf,
    tx: Cipher,
    rx: Cipher,
}

enum DialError {
    /// Dice que no nos conoce. No va cifrado, así que puede no ser él.
    Unauthorized(String),
    Other(String),
}

/// Conecta con el PC en cualquiera de sus direcciones: la segunda se prueba enseguida si la primera no
/// contesta, y gana la que demuestre antes que es él.
async fn connect_auth(pc: &Pc) -> Result<Conn, DialError> {
    let mut tries = tokio::task::JoinSet::new();
    for (i, addr) in pc.addresses().into_iter().enumerate() {
        let pc = pc.clone();
        tries.spawn(async move {
            tokio::time::sleep(Duration::from_millis(700) * i as u32).await;
            connect_at(&pc, &addr).await
        });
    }
    let mut worst = DialError::Other(t!("remote.offline", name = pc.name));
    while let Some(r) = tries.join_next().await {
        match r {
            Ok(Ok(conn)) => return Ok(conn),
            Ok(Err(e @ DialError::Unauthorized(_))) => worst = e,
            Ok(Err(e)) if !matches!(worst, DialError::Unauthorized(_)) => worst = e,
            _ => {}
        }
    }
    Err(worst)
}

async fn connect_at(pc: &Pc, addr: &str) -> Result<Conn, DialError> {
    let token = token_of(&pc.token).ok_or_else(|| DialError::Other(t!("remote.unauthorized", name = pc.name)))?;
    let mut sock = dial(addr).await.map_err(DialError::Other)?;
    let client_nonce: [u8; 16] = random32()[..16].try_into().unwrap_or_default();
    let hello = json!({ "t": "hello", "v": PROTOCOL, "mode": "auth", "device": my_id(), "nonce": b64().encode(client_nonce) });
    let offline = || DialError::Other(t!("remote.offline", name = pc.name));
    write_json(&mut sock, &hello).await.map_err(|_| offline())?;
    let w = tokio::time::timeout(Duration::from_secs(8), read_json(&mut sock)).await.map_err(|_| offline())?.map_err(|_| offline())?;
    if w["t"] != "welcome" {
        return Err(match (w["code"].as_str(), w["id"].as_str()) {
            // Otro Nebula en esa dirección (la IP del PC ha cambiado): el nuestro sigue emparejado.
            (Some("unauthorized"), Some(id)) if id != pc.id => offline(),
            (Some("unauthorized"), _) => DialError::Unauthorized(t!("remote.unauthorized", name = pc.name)),
            _ => DialError::Other(server_error(&w, &pc.name)),
        });
    }
    if w["id"].as_str() != Some(pc.id.as_str()) {
        // Otro equipo en esa dirección (la IP del PC ha cambiado).
        return Err(offline());
    }
    let server_nonce = w["nonce"].as_str().and_then(|n| b64().decode(n).ok()).unwrap_or_default();
    let (c2s, s2c) = session_keys(&token, &client_nonce, &server_nonce);
    let (rd, wr) = sock.into_split();
    Ok(Conn { rd, wr, tx: Cipher::new(&c2s), rx: Cipher::new(&s2c) })
}

/// Sentido de salida de una conexión. Escribe una tarea aparte: mandar un NZB grande por una red
/// lenta lleva su tiempo, y mientras hay que seguir atendiendo lo que llega.
struct Out {
    queue: mpsc::Sender<String>,
    task: tokio::task::JoinHandle<()>,
    /// Última vez que salió un trozo de algo grande. Los pings no cuentan: el sistema se los queda aunque al
    /// otro lado ya no haya nadie.
    last: Arc<Mutex<Instant>>,
}

impl Out {
    fn new(mut wr: OwnedWriteHalf, mut tx: Cipher) -> Self {
        let (queue, mut msgs) = mpsc::channel::<String>(32);
        let last = Arc::new(Mutex::new(Instant::now()));
        let sent = last.clone();
        let task = tokio::spawn(async move {
            while let Some(m) = msgs.recv().await {
                let sealed = tx.seal(m.as_bytes());
                let big = sealed.len() > CHUNK;
                let moved = || {
                    if big {
                        *sent.lock() = Instant::now();
                    }
                };
                if write_frame_with(&mut wr, &sealed, moved).await.is_err() {
                    break;
                }
            }
            let _ = wr.shutdown().await;
        });
        Self { queue, task, last }
    }

    /// Error si la conexión ya no escribe.
    async fn send(&self, v: &Value) -> Result<(), ()> {
        self.queue.send(v.to_string()).await.map_err(|_| ())
    }

    fn idle(&self) -> Duration {
        self.last.lock().elapsed()
    }

    /// Termina de mandar lo pendiente y cierra.
    async fn close(self) {
        drop(self.queue);
        let _ = tokio::time::timeout(Duration::from_secs(2), self.task).await;
    }
}

/// Estado de la conexión que ve la interfaz.
#[derive(Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct SessionState {
    pub id: String,
    pub name: String,
    /// "connecting", "online", "offline" o "unauthorized".
    pub status: String,
    pub error: Option<String>,
    pub version: String,
}

type Reply = oneshot::Sender<Result<Value, String>>;

struct Session {
    pc_id: String,
    calls: mpsc::Sender<(String, Value, Reply)>,
    stop: watch::Sender<bool>,
    wake: Arc<Notify>,
    state: Mutex<SessionState>,
    /// Ya no lo atiende nadie (el PC no reconoce a este móvil).
    over: AtomicBool,
}

static SESSION: LazyLock<Mutex<Option<Arc<Session>>>> = LazyLock::new(|| Mutex::new(None));

pub fn session_state() -> Option<SessionState> {
    SESSION.lock().as_ref().map(|s| s.state.lock().clone())
}

fn set_state(s: &Session, status: &str, error: Option<String>) {
    let st = {
        let mut st = s.state.lock();
        st.status = status.into();
        st.error = error;
        st.clone()
    };
    crate::bus::emit(crate::bus::Event::RemoteState(st));
}

fn find_pc(id: &str) -> Option<Pc> {
    STORE.lock().1.pcs.iter().find(|p| p.id == id).cloned()
}

/// Empieza a controlar el PC `id` (o sigue si ya se estaba controlando).
pub fn connect(id: &str) -> Result<SessionState, String> {
    let pc = find_pc(id).ok_or_else(|| t!("remote.notPaired"))?;
    if let Some(s) = SESSION.lock().as_ref() {
        if s.pc_id == id && !*s.stop.borrow() && !s.over.load(Ordering::SeqCst) {
            s.wake.notify_one();
            return Ok(s.state.lock().clone());
        }
    }
    disconnect();
    let (calls_tx, calls_rx) = mpsc::channel(32);
    let (stop_tx, stop_rx) = watch::channel(false);
    let s = Arc::new(Session {
        pc_id: pc.id.clone(),
        calls: calls_tx,
        stop: stop_tx,
        wake: Arc::new(Notify::new()),
        state: Mutex::new(SessionState { id: pc.id.clone(), name: pc.name.clone(), status: "connecting".into(), ..Default::default() }),
        over: AtomicBool::new(false),
    });
    *SESSION.lock() = Some(s.clone());
    let st = s.state.lock().clone();
    crate::rt::spawn(async move {
        run_session(s.clone(), calls_rx, stop_rx).await;
        s.over.store(true, Ordering::SeqCst);
    });
    Ok(st)
}

pub fn disconnect() {
    if let Some(s) = SESSION.lock().take() {
        let _ = s.stop.send(true);
    }
}

/// La app vuelve a primer plano: se reintenta ya o se comprueba que la conexión sigue viva.
pub fn wake() {
    if let Some(s) = SESSION.lock().as_ref() {
        s.wake.notify_one();
    }
}

enum Ended {
    Stopped,
    Lost,
    Revoked,
}

async fn run_session(s: Arc<Session>, mut calls: mpsc::Receiver<(String, Value, Reply)>, mut stop: watch::Receiver<bool>) {
    let mut fails: u32 = 0;
    loop {
        if *stop.borrow() {
            break;
        }
        let Some(pc) = find_pc(&s.pc_id) else { break };
        if fails == 0 {
            set_state(&s, "connecting", None);
        }
        match connect_auth(&pc).await {
            Ok(conn) => {
                fails = 0;
                {
                    let mut st = s.state.lock();
                    st.name = pc.name.clone();
                }
                set_state(&s, "online", None);
                match run_conn(&s, conn, &mut calls, &mut stop).await {
                    Ended::Stopped => break,
                    Ended::Revoked => {
                        forget_quietly(&s.pc_id);
                        set_state(&s, "unauthorized", Some(t!("remote.unauthorized", name = pc.name)));
                        break;
                    }
                    Ended::Lost => set_state(&s, "offline", Some(t!("remote.offline", name = pc.name))),
                }
            }
            Err(DialError::Unauthorized(msg)) => {
                set_state(&s, "unauthorized", Some(msg));
                break;
            }
            Err(DialError::Other(_)) => {
                fails += 1;
                set_state(&s, "offline", Some(t!("remote.offline", name = pc.name)));
                // La IP del PC puede haber cambiado: se busca otra vez en la red por su id.
                if fails % 2 == 0 {
                    if let Some(f) = discover(Duration::from_millis(1500)).await.into_iter().find(|f| f.id == pc.id) {
                        if !pc.addresses().contains(&f.addr) {
                            let mut g = STORE.lock();
                            if let Some(p) = g.1.pcs.iter_mut().find(|p| p.id == pc.id) {
                                p.seen = f.addr.clone();
                            }
                            drop(g);
                            save();
                            continue;
                        }
                    }
                }
            }
        }
        // Espera antes de reintentar; lo que se pida mientras tanto falla enseguida.
        let wait = Duration::from_secs(u64::from(fails.clamp(1, 4)) * 3);
        let sleep = tokio::time::sleep(wait);
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                _ = &mut sleep => break,
                _ = s.wake.notified() => break,
                _ = stop.changed() => break,
                c = calls.recv() => match c {
                    Some((_, _, reply)) => {
                        let _ = reply.send(Err(t!("remote.offline", name = pc.name)));
                    }
                    None => return,
                },
            }
        }
    }
    if *stop.borrow() {
        crate::bus::emit(crate::bus::Event::RemoteState(SessionState { id: s.pc_id.clone(), status: "stopped".into(), ..Default::default() }));
    }
}

fn forget_quietly(id: &str) {
    STORE.lock().1.pcs.retain(|p| p.id != id);
    save();
}

async fn run_conn(
    s: &Session,
    conn: Conn,
    calls: &mut mpsc::Receiver<(String, Value, Reply)>,
    stop: &mut watch::Receiver<bool>,
) -> Ended {
    let mut pending: HashMap<u64, Reply> = HashMap::new();
    let mut next_id: u64 = 1;
    let mut last_rx = Instant::now();
    let mut probe: Option<Instant> = None;
    let mut last_ping = Instant::now();
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    let Conn { mut rd, wr, tx, mut rx } = conn;
    let out = Out::new(wr, tx);
    // El PC no manda nada hasta recibir el primer mensaje (que demuestra que tenemos el token).
    if out.send(&json!({ "id": 0, "op": "ping" })).await.is_err() {
        return Ended::Lost;
    }
    // Lectura en una tarea aparte: read_exact no se puede cancelar a medias.
    let (frames_tx, mut frames) = mpsc::channel::<Vec<u8>>(64);
    let reader = tokio::spawn(async move {
        while let Ok(f) = read_frame(&mut rd, MAX_FRAME).await {
            if frames_tx.send(f).await.is_err() {
                break;
            }
        }
    });
    let ended = loop {
        tokio::select! {
            _ = stop.changed() => break Ended::Stopped,
            _ = s.wake.notified() => {
                probe = Some(Instant::now());
                if out.send(&json!({ "id": 0, "op": "ping" })).await.is_err() {
                    break Ended::Lost;
                }
            }
            c = calls.recv() => {
                let Some((op, args, reply)) = c else { break Ended::Stopped };
                let id = next_id;
                next_id += 1;
                if out.send(&json!({ "id": id, "op": op, "args": args })).await.is_err() {
                    let _ = reply.send(Err(t!("remote.offline", name = s.state.lock().name.clone())));
                    break Ended::Lost;
                }
                pending.insert(id, reply);
            }
            f = frames.recv() => {
                let Some(f) = f else { break Ended::Lost };
                let Some(plain) = rx.open(&f) else { break Ended::Lost };
                last_rx = Instant::now();
                probe = None;
                let Ok(v) = serde_json::from_slice::<Value>(&plain) else { continue };
                if let Some(ev) = v["ev"].as_str() {
                    match ev {
                        "queue" => crate::bus::emit(crate::bus::Event::RemoteQueue(v["data"].clone())),
                        "history" => crate::bus::emit(crate::bus::Event::RemoteHistory(v["data"].clone())),
                        "revoked" => break Ended::Revoked,
                        _ => {}
                    }
                } else if let Some(id) = v["id"].as_u64() {
                    if let Some(reply) = pending.remove(&id) {
                        let r = match v.get("err").and_then(Value::as_str) {
                            Some(err) => Err(err.to_string()),
                            None => Ok(v.get("ok").cloned().unwrap_or(Value::Null)),
                        };
                        let _ = reply.send(r);
                    }
                }
            }
            _ = tick.tick() => {
                // Mientras se sube algo grande el PC no contesta a nada: cuenta lo que va saliendo.
                let idle = last_rx.elapsed().min(out.idle());
                // Un PC que se duerme no cierra la conexión: se nota porque deja de contestar.
                if idle > SILENCE || probe.is_some_and(|p| p.elapsed().min(out.idle()) > Duration::from_secs(5)) {
                    break Ended::Lost;
                }
                if last_rx.elapsed() > Duration::from_secs(8) && last_ping.elapsed() > Duration::from_secs(8) {
                    last_ping = Instant::now();
                    if out.queue.try_send(json!({ "id": 0, "op": "ping" }).to_string()).is_err() && out.queue.is_closed() {
                        break Ended::Lost;
                    }
                }
            }
        }
    };
    reader.abort();
    let name = s.state.lock().name.clone();
    for (_, reply) in pending.drain() {
        let _ = reply.send(Err(t!("remote.offline", name = name)));
    }
    out.close().await;
    ended
}

/// Pide algo al PC que se está controlando.
pub async fn call(op: &str, args: Value) -> Result<Value, String> {
    if !OPS.contains(&op) {
        return Err(t!("remote.notAllowed"));
    }
    let s = SESSION.lock().clone().ok_or_else(|| t!("remote.notConnected"))?;
    let (tx, rx) = oneshot::channel();
    s.calls.send((op.to_string(), args, tx)).await.map_err(|_| t!("remote.notConnected"))?;
    // Lo que sube un NZB tarda lo que tarde: si se corta, la sesión lo nota y contesta con un error.
    let limit = if op.starts_with("add_") { MAX_UPLOAD } else { Duration::from_secs(30) };
    match tokio::time::timeout(limit, rx).await {
        Ok(Ok(r)) => r,
        _ => Err(t!("remote.offline", name = s.state.lock().name.clone())),
    }
}

/// Una sola petición a un PC emparejado, sin dejar la conexión abierta.
async fn call_once(pc: &Pc, op: &str, args: Value) -> Result<Value, String> {
    let Conn { mut rd, wr, tx, mut rx } = connect_auth(pc).await.map_err(|e| match e {
        DialError::Unauthorized(m) | DialError::Other(m) => m,
    })?;
    let offline = || t!("remote.offline", name = pc.name);
    let out = Out::new(wr, tx);
    // Primero algo pequeño: hasta que demuestra quién es, el PC no quiere recibir nada grande.
    out.send(&json!({ "id": 0, "op": "ping" })).await.map_err(|_| offline())?;
    out.send(&json!({ "id": 1, "op": op, "args": args })).await.map_err(|_| offline())?;
    let start = Instant::now();
    // En una tarea aparte, para poder mirar entretanto si sigue saliendo lo que se manda.
    let (frames_tx, mut frames) = mpsc::channel::<Vec<u8>>(8);
    tokio::spawn(async move {
        while let Ok(f) = read_frame(&mut rd, MAX_FRAME).await {
            if frames_tx.send(f).await.is_err() {
                break;
            }
        }
    });
    loop {
        let f = match tokio::time::timeout(Duration::from_secs(5), frames.recv()).await {
            Ok(Some(f)) => f,
            Ok(None) => return Err(offline()),
            // Aún no ha contestado: se espera mientras siga subiendo y un rato después.
            Err(_) if out.idle() < Duration::from_secs(60) && start.elapsed() < MAX_UPLOAD => continue,
            Err(_) => return Err(offline()),
        };
        let plain = rx.open(&f).ok_or_else(|| t!("remote.protocol"))?;
        let v: Value = serde_json::from_slice(&plain).map_err(|_| t!("remote.protocol"))?;
        if v["id"].as_u64() == Some(1) {
            out.close().await;
            return match v.get("err").and_then(Value::as_str) {
                Some(err) => Err(err.to_string()),
                None => Ok(v.get("ok").cloned().unwrap_or(Value::Null)),
            };
        }
        if v["ev"] == "revoked" {
            forget_quietly(&pc.id);
            return Err(t!("remote.unauthorized", name = pc.name));
        }
    }
}

/// Manda un NZB (`kind` "file" con su ruta, o "url") al PC `id`.
#[allow(clippy::too_many_arguments)]
pub async fn send_nzb(
    id: &str,
    kind: &str,
    value: &str,
    via: Option<String>,
    name: Option<String>,
    category: Option<String>,
    newznab: Vec<u32>,
) -> Result<Value, String> {
    let pc = find_pc(id).ok_or_else(|| t!("remote.notPaired"))?;
    let (op, args) = if kind == "url" {
        ("add_url", json!({ "url": value, "via": via, "name": name, "category": category, "newznab": newznab }))
    } else {
        let data = tokio::fs::read(value).await.map_err(|err| t!("err.readFile", error = err))?;
        let name = std::path::Path::new(value).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        ("add_nzb", json!({ "name": name, "data": b64().encode(data), "via": via, "category": category }))
    };
    let active = SESSION.lock().as_ref().is_some_and(|s| s.pc_id == id && s.state.lock().status == "online");
    if active {
        call(op, args).await
    } else {
        call_once(&pc, op, args).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ciphers_need_the_same_order() {
        let key = random32();
        let mut a = Cipher::new(&key);
        let mut b = Cipher::new(&key);
        let m1 = a.seal(b"uno");
        let m2 = a.seal(b"dos");
        assert_eq!(b.open(&m1).as_deref(), Some(&b"uno"[..]));
        assert_eq!(b.open(&m2).as_deref(), Some(&b"dos"[..]));
        // Repetir un mensaje no sirve.
        assert!(b.open(&m2).is_none());
        let mut c = Cipher::new(&random32());
        assert!(c.open(&a.seal(b"x")).is_none());
    }

    #[test]
    fn both_sides_see_the_same_code() {
        let (cs, ss, ms) = (StaticSecret::from(random32()), StaticSecret::from(random32()), StaticSecret::from(random32()));
        let (phone, pc, middle) = (Offer::new(&cs), Offer::new(&ss), Offer::new(&ms));
        let shared = |s: &StaticSecret, o: &Offer| *s.diffie_hellman(&PublicKey::from(o.key)).as_bytes();
        let code = pair_code(&shared(&cs, &pc), &phone, &pc);
        assert_eq!(code, pair_code(&shared(&ss, &phone), &phone, &pc));
        assert_eq!(code.len(), 6);
        // Alguien en medio, con su propia clave, obtiene otro código.
        assert_ne!(code, pair_code(&shared(&cs, &middle), &phone, &middle));
        // El resumen compromete a la vez la clave y el número: cambiar cualquiera se nota.
        assert_ne!(phone.commit(), Offer { nonce: random32(), ..phone }.commit());
        assert_ne!(phone.commit(), Offer { key: pc.key, ..phone }.commit());
    }

    #[test]
    fn session_keys_differ_by_direction_and_nonce() {
        let t = random32();
        let (a, b) = session_keys(&t, b"cccccccccccccccc", b"ssssssssssssssss");
        assert_ne!(a, b);
        let (c, _) = session_keys(&t, b"cccccccccccccccc", b"tttttttttttttttt");
        assert_ne!(a, c);
    }

    #[test]
    fn addresses() {
        assert_eq!(normalize_addr("192.168.1.20").unwrap(), "192.168.1.20:5078");
        assert_eq!(normalize_addr(" 100.101.1.2:6000 ").unwrap(), "100.101.1.2:6000");
        assert_eq!(normalize_addr("mi-pc.tail1234.ts.net").unwrap(), "mi-pc.tail1234.ts.net:5078");
        assert_eq!(normalize_addr("fd7a:115c:a1e0::1").unwrap(), "[fd7a:115c:a1e0::1]:5078");
        assert!(normalize_addr("").is_err());
        assert!(normalize_addr("pc:abc").is_err());
        assert!(normalize_addr("a b").is_err());
    }

    #[test]
    fn probe_answer_is_understood() {
        let reply = json!({ "app": "nebula", "v": 1, "id": "pc1", "name": "SALON", "version": "1.7.0", "port": 5078 });
        let f = parse_found(reply.to_string().as_bytes(), "192.168.1.9:5078".parse().unwrap()).unwrap();
        assert_eq!(f.addr, "192.168.1.9:5078");
        assert_eq!(f.name, "SALON");
        assert!(parse_found(b"{\"app\":\"otra\"}", "1.2.3.4:1".parse().unwrap()).is_none());
    }

    #[test]
    fn only_allowed_ops() {
        for op in ["save_settings", "get_settings", "open_path", "retry_history", "transfer_export"] {
            assert!(!OPS.contains(&op), "{}", op);
        }
    }

    /// El recorrido entero por la red (los dos lados en este proceso, con el mismo almacén): por eso
    /// va todo en una prueba, en orden.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pair_connect_and_send() {
        let dir = std::env::temp_dir().join(format!("nebula-remote-{}", crate::util::new_id()));
        let paths = crate::config::AppPaths::with(dir.clone(), dir.join("tools"));
        let settings = crate::config::Settings { add_paused: true, download_dir: dir.join("dl").to_string_lossy().into(), ..Default::default() };
        let e = Engine::new(Arc::new(crate::Headless), paths, settings);
        STORE.lock().1.id = "este-equipo".into();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (_stop, stop_rx) = watch::channel(false);
        tokio::spawn(accept_loop(e.clone(), listener, stop_rx));
        let mut events = crate::bus::subscribe();

        // Sin emparejar. El Nebula que contesta dice quién es: si se buscaba a otro que tenía esa
        // IP, no se olvida a ese otro.
        let stranger = Pc { id: "otro-pc".into(), name: "SALÓN".into(), addr: addr.clone(), token: b64().encode(random32()), ..Default::default() };
        assert!(matches!(connect_auth(&stranger).await, Err(DialError::Other(_))));
        let revoked = Pc { id: my_id(), ..stranger.clone() };
        assert!(matches!(connect_auth(&revoked).await, Err(DialError::Unauthorized(_))));

        // Un móvil que enseña algo distinto de lo que resumió no llega ni a preguntar en el PC.
        let secret = StaticSecret::from(random32());
        let (first, other) = (Offer::new(&secret), Offer::new(&secret));
        let mut sock = TcpStream::connect(&addr).await.unwrap();
        write_json(&mut sock, &json!({ "t": "hello", "v": 1, "mode": "pair", "device": "x", "name": "Tramposo", "commit": b64().encode(first.commit()) })).await.unwrap();
        assert_eq!(read_json(&mut sock).await.unwrap()["t"], "pairing");
        write_json(&mut sock, &json!({ "t": "reveal", "pub": b64().encode(other.key), "nonce": b64().encode(other.nonce) })).await.unwrap();
        assert_eq!(read_json(&mut sock).await.unwrap()["code"], "rejected");
        // Ni uno de antes de la 1.13, que manda su clave sin resumen.
        let mut sock = TcpStream::connect(&addr).await.unwrap();
        write_json(&mut sock, &json!({ "t": "hello", "v": 1, "mode": "pair", "device": "x", "name": "Viejo", "pub": b64().encode(first.key) })).await.unwrap();
        assert_eq!(read_json(&mut sock).await.unwrap()["code"], "old");
        while let Ok(ev) = events.try_recv() {
            assert_ne!(ev.name(), "remote-pair-request");
        }

        // Rechazado y después aceptado, con el mismo código en los dos lados.
        for accept in [false, true] {
            let to = addr.clone();
            let phone = tokio::spawn(async move { pair(&to, "Pixel").await });
            let (mut shown, mut asked) = (Value::Null, Value::Null);
            while shown.is_null() || asked.is_null() {
                let ev = tokio::time::timeout(Duration::from_secs(10), events.recv()).await.expect("los dos avisos").unwrap();
                match ev.name() {
                    "remote-pair-code" => shown = ev.payload(),
                    "remote-pair-request" => asked = ev.payload(),
                    _ => {}
                }
            }
            assert!(shown["code"].is_string() && shown["code"] == asked["code"]);
            assert_eq!(asked["name"], "Pixel");
            // Mientras se decide, otro móvil tiene que esperar.
            assert_eq!(pair(&addr, "Otro").await.err(), Some(t!("remote.busy")));
            answer_pairing(asked["req"].as_str().unwrap(), accept);
            if accept {
                // Aceptado en el PC, el móvil espera a que le digan que el código coincide.
                loop {
                    let ev = tokio::time::timeout(Duration::from_secs(10), events.recv()).await.unwrap().unwrap();
                    if ev.name() == "remote-pair-code" && ev.payload()["accepted"] == true {
                        break;
                    }
                }
                assert!(!phone.is_finished() && pcs().is_empty());
                confirm_pairing();
            }
            assert_eq!(phone.await.unwrap().is_ok(), accept);
        }
        assert_eq!((devices().len(), pcs().len()), (1, 1));
        let pc = find_pc(&my_id()).unwrap();
        assert!(matches!(connect_auth(&Pc { token: b64().encode([7u8; 32]), ..pc.clone() }).await, Ok(_)));

        // Un NZB grande mientras el PC descarga: cada cambio de la cola cortaba su lectura.
        let busy = tokio::spawn(async {
            loop {
                publish_queue(&json!({ "jobs": [], "speed": 1 }));
                tokio::time::sleep(Duration::from_micros(300)).await;
            }
        });
        let segments: String = (0..40_000).map(|n| format!("<segment bytes=\"700000\" number=\"{}\">parte{}@prueba.example</segment>", n + 1, n)).collect();
        let nzb = Arc::new(format!("<nzb><file subject=\"&quot;grande.mkv&quot; yEnc (1/40000)\" date=\"1700000000\"><groups><group>a.b.c</group></groups><segments>{}</segments></file></nzb>", segments));
        let args = move |n: u32| json!({ "name": format!("Grande {}.nzb", n), "data": b64().encode(&**nzb) });
        // Suelto (compartido desde otra app)…
        call_once(&pc, "add_nzb", args(0)).await.unwrap();
        // …dentro de una sesión abierta…
        connect(&pc.id).unwrap();
        while session_state().unwrap().status != "online" {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        call("add_nzb", args(1)).await.unwrap();
        disconnect();
        // …y por una red lenta, a trozos.
        let Conn { mut rd, mut wr, mut tx, mut rx } = connect_auth(&pc).await.ok().unwrap();
        write_frame(&mut wr, &tx.seal(br#"{"id":0,"op":"ping"}"#)).await.unwrap();
        let slow = tokio::spawn(async move {
            let msg = tx.seal(json!({ "id": 1, "op": "add_nzb", "args": args(2) }).to_string().as_bytes());
            wr.write_all(&(msg.len() as u32).to_be_bytes()).await.unwrap();
            for c in msg.chunks(msg.len() / 60 + 1) {
                wr.write_all(c).await.unwrap();
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            wr
        });
        loop {
            let f = read_frame(&mut rd, MAX_FRAME).await.expect("el PC ha cortado a mitad del NZB");
            let v: Value = serde_json::from_slice(&rx.open(&f).unwrap()).unwrap();
            if v["id"] == 1 {
                assert!(v["ok"]["id"].is_string(), "{}", v);
                break;
            }
        }
        drop(slow.await.unwrap());
        busy.abort();
        assert_eq!(e.st.lock().jobs.len(), 3);
        assert!(e.st.lock().jobs.iter().all(|j| j.files[0].segments.len() == 40_000));

        // El historial llega sin las contraseñas de los archivos.
        e.st.lock().history.push(crate::engine::HistoryEntry { id: "h".into(), name: "Con clave".into(), password: Some("secreta".into()), ..Default::default() });
        let h = call_once(&pc, "get_history", Value::Null).await.unwrap();
        assert!(h[0]["name"] == "Con clave" && !h.to_string().contains("secreta"));

        // Al revocarlo desde el PC, el móvil lo sabe por la sesión (que va cifrada) y se corta.
        connect(&pc.id).unwrap();
        while session_state().unwrap().status != "online" {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        revoke(&my_id());
        while session_state().unwrap().status != "unauthorized" {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(pcs().is_empty());
        assert!(matches!(connect_auth(&pc).await, Err(DialError::Unauthorized(_))));
        // Pero si solo lo dice alguien sin demostrar quién es, el emparejamiento no se borra.
        STORE.lock().1.pcs.push(pc.clone());
        for _ in 0..2 {
            connect(&pc.id).unwrap();
            while session_state().unwrap().status != "unauthorized" {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(pcs().len(), 1);
        }
        // Y al volver a emparejarlo, conecta sin reiniciar nada.
        let again = Device { id: my_id(), name: "Pixel".into(), token: pc.token.clone(), ..Default::default() };
        STORE.lock().1.devices.push(again);
        tokio::time::sleep(Duration::from_millis(50)).await;
        connect(&pc.id).unwrap();
        while session_state().unwrap().status != "online" {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        disconnect();

        // Si el móvil dice que el código no coincide, no queda emparejado en ninguno.
        TRIES.lock().clear();
        let to = addr.clone();
        let phone = tokio::spawn(async move { pair(&to, "Pixel").await });
        let mut done = false;
        while !done {
            let ev = tokio::time::timeout(Duration::from_secs(10), events.recv()).await.unwrap();
            let Ok(ev) = ev else { continue };
            match ev.name() {
                "remote-pair-request" => answer_pairing(ev.payload()["req"].as_str().unwrap(), true),
                "remote-pair-code" if ev.payload()["accepted"] == true => {
                    cancel_pairing();
                    done = true;
                }
                _ => {}
            }
        }
        assert!(phone.await.unwrap().is_err());
        while !devices().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Quien prueba y se va sin terminar, para ver qué código saldría, no puede repetirlo sin parar.
        for n in recent_tries()..MAX_TRIES + 1 {
            let mut sock = TcpStream::connect(&addr).await.unwrap();
            write_json(&mut sock, &json!({ "t": "hello", "v": 1, "mode": "pair", "device": "y", "name": "Curioso", "commit": b64().encode(first.commit()) })).await.unwrap();
            let v = read_json(&mut sock).await.unwrap();
            if n < MAX_TRIES {
                assert_eq!(v["t"], "pairing");
                drop(sock);
                while recent_tries() <= n || !PAIRING.lock().is_empty() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            } else {
                assert_eq!((v["code"].as_str(), v["why"].as_str()), (Some("busy"), Some("blocked")));
            }
        }
        TRIES.lock().clear();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Un PC que se duerme no cierra la conexión: deja de contestar, aunque lo que se le manda salga.
    #[tokio::test]
    async fn pings_are_not_a_sign_of_life() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let sock = TcpStream::connect(l.local_addr().unwrap()).await.unwrap();
        let (_mute, _) = l.accept().await.unwrap();
        let (_rd, wr) = sock.into_split();
        let out = Out::new(wr, Cipher::new(&random32()));
        tokio::time::sleep(Duration::from_millis(300)).await;
        out.send(&json!({ "id": 0, "op": "ping" })).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(out.idle() >= Duration::from_millis(300));
        out.send(&json!({ "data": "x".repeat(CHUNK * 2) })).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(out.idle() < Duration::from_millis(300));
    }

    #[test]
    fn a_typed_address_is_kept() {
        let mut pc = Pc { addr: "100.101.1.2:5078".into(), ..Default::default() };
        assert_eq!(pc.addresses(), ["100.101.1.2:5078"]);
        // Encontrado en casa: se prueba ahí primero, y la de Tailscale sigue para cuando se esté fuera.
        pc.seen = "192.168.1.20:5078".into();
        assert_eq!(pc.addresses(), ["192.168.1.20:5078", "100.101.1.2:5078"]);
    }

    /// Prueba contra un Nebula de verdad con el control remoto activado y un móvil emparejado:
    /// `NEBULA_LIVE_TOKEN=<token b64> cargo test live_pc -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn live_pc() {
        let token = std::env::var("NEBULA_LIVE_TOKEN").unwrap();
        STORE.lock().1.id = std::env::var("NEBULA_LIVE_DEVICE").unwrap_or_else(|_| "phone1".into());
        let found = discover(Duration::from_millis(1500)).await;
        println!("encontrados: {:?}", found);
        let f = found.first().expect("ningún PC");
        let pc = Pc { id: f.id.clone(), name: f.name.clone(), addr: f.addr.clone(), token: token.clone(), ..Default::default() };
        let q = call_once(&pc, "get_queue", Value::Null).await.unwrap();
        assert!(q["jobs"].is_array(), "{}", q);
        let nzb = std::fs::read(std::env::var("NEBULA_LIVE_NZB").unwrap()).unwrap();
        let r = call_once(&pc, "add_nzb", json!({ "name": "prueba.nzb", "data": b64().encode(&nzb) })).await.unwrap();
        println!("añadido: {}", r);
        // La cola que se ve se actualiza dos veces por segundo.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let q = call_once(&pc, "get_queue", Value::Null).await.unwrap();
        assert!(q["jobs"].as_array().unwrap().iter().any(|j| j["id"] == r["id"]), "{}", q);
        call_once(&pc, "pause_job", json!({ "id": r["id"] })).await.unwrap();
        call_once(&pc, "set_speed_limit", json!({ "kbps": 2048 })).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let q = call_once(&pc, "get_queue", Value::Null).await.unwrap();
        assert_eq!(q["speedLimit"], 2048);
        call_once(&pc, "set_speed_limit", json!({ "kbps": 0 })).await.unwrap();
        for j in q["jobs"].as_array().unwrap() {
            call_once(&pc, "remove_job", json!({ "id": j["id"], "deleteFiles": true })).await.unwrap();
        }
        assert!(call_once(&pc, "save_settings", json!({})).await.is_err());
        assert!(call_once(&pc, "get_stats", Value::Null).await.unwrap().is_array());
        // Un token equivocado no pasa del saludo.
        let bad = Pc { token: b64().encode([7u8; 32]), ..pc.clone() };
        assert!(call_once(&bad, "get_queue", Value::Null).await.is_err());
        // Sesión con eventos: llega la cola sin pedirla.
        let Conn { mut rd, wr, tx, mut rx } = connect_auth(&pc).await.ok().unwrap();
        let out = Out::new(wr, tx);
        out.send(&json!({ "id": 0, "op": "ping" })).await.unwrap();
        let mut evs = Vec::new();
        for _ in 0..3 {
            let f = read_frame(&mut rd, MAX_FRAME).await.unwrap();
            let v: Value = serde_json::from_slice(&rx.open(&f).unwrap()).unwrap();
            evs.push(v["ev"].as_str().unwrap_or("reply").to_string());
        }
        assert!(evs.contains(&"queue".to_string()) && evs.contains(&"history".to_string()), "{:?}", evs);
    }

    #[tokio::test]
    async fn frames_round_trip() {
        let (mut a, mut b) = tokio::io::duplex(1024);
        write_frame(&mut a, b"hola").await.unwrap();
        assert_eq!(read_frame(&mut b, 16).await.unwrap(), b"hola");
        write_frame(&mut a, &[0u8; 64]).await.unwrap();
        assert!(read_frame(&mut b, 16).await.is_err());
    }
}
