// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Servidor NNTP simulado: el de dev/bench.py (rápido, sin límite de velocidad) y el de las pruebas
//! de extremo a extremo del motor (`crates/nebula-core/tests`), donde además puede fallar a propósito.
//!
//! Atiende `AUTHINFO`, `STAT`, `BODY`, `ARTICLE`, `GROUP`, `DATE` y `QUIT` con artículos yEnc ya
//! codificados en memoria. Admite peticiones por adelantado (pipelining), como los servidores reales.
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

const LINE: usize = 128;

/// Codifica un trozo en líneas yEnc con dot-stuffing, terminadas en CRLF.
fn yenc(data: &[u8], out: &mut Vec<u8>) {
    let mut col = 0;
    for &b in data {
        let c = b.wrapping_add(42);
        let esc = matches!(c, 0 | b'\n' | b'\r' | b'=') || (col == 0 && c == b'.');
        if col == 0 && c == b'.' {
            out.push(b'.'); // dot-stuffing
        }
        if esc && c != b'.' {
            out.push(b'=');
            out.push(c.wrapping_add(64));
            col += 2;
        } else {
            out.push(c);
            col += 1;
        }
        if col >= LINE {
            out.extend_from_slice(b"\r\n");
            col = 0;
        }
    }
    if col > 0 {
        out.extend_from_slice(b"\r\n");
    }
}

struct Segment {
    number: usize,
    bytes: usize,
    id: String,
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Pseudoaleatorio simple y reproducible para elegir los artículos que faltan.
fn lcg(seed: &mut u64) -> u64 {
    *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    *seed >> 33
}

/// Los artículos de una subida, codificados, y su NZB.
#[derive(Default)]
pub struct Post {
    pub articles: HashMap<String, Arc<[u8]>>,
    /// Los artículos en el orden del NZB, sin los de los PAR2.
    pub data_ids: Vec<String>,
    pub nzb: String,
}

impl Post {
    /// Parte los archivos (nombre y contenido) en artículos de `part` bytes.
    pub fn new(files: &[(String, Vec<u8>)], part: usize) -> Self {
        let mut p = Post::default();
        let mut listed: Vec<(&str, Vec<Segment>)> = Vec::new();
        for (name, data) in files {
            let total = data.len().div_ceil(part).max(1);
            let size = data.len();
            // Codificar en paralelo: con varios GB tarda menos.
            let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
            let chunks: Vec<(usize, &[u8])> = data.chunks(part).enumerate().collect();
            let mut bodies: Vec<(usize, Vec<u8>)> = std::thread::scope(|s| {
                let per = chunks.len().div_ceil(threads).max(1);
                let hs: Vec<_> = chunks
                    .chunks(per)
                    .map(|group| {
                        s.spawn(move || {
                            group
                                .iter()
                                .map(|&(i, chunk)| {
                                    let begin = i * part + 1;
                                    let mut b = Vec::with_capacity(chunk.len() * 103 / 100 + 256);
                                    let _ = write!(Str(&mut b), "=ybegin part={} total={} line={} size={} name={}\r\n=ypart begin={} end={}\r\n", i + 1, total, LINE, size, name, begin, begin + chunk.len() - 1);
                                    yenc(chunk, &mut b);
                                    let _ = write!(Str(&mut b), "=yend size={} part={} pcrc32={:08x}\r\n.\r\n", chunk.len(), i + 1, crc32fast::hash(chunk));
                                    (i, b)
                                })
                                .collect::<Vec<_>>()
                        })
                    })
                    .collect();
                hs.into_iter().flat_map(|h| h.join().unwrap()).collect()
            });
            bodies.sort_by_key(|b| b.0);
            let mut segs = Vec::new();
            for (i, body) in bodies {
                let id = format!("{}.{}.{}@bench.nebula", name.replace(' ', "_"), i + 1, size);
                segs.push(Segment { number: i + 1, bytes: body.len(), id: id.clone() });
                if !name.to_ascii_lowercase().ends_with(".par2") {
                    p.data_ids.push(id.clone());
                }
                p.articles.insert(id, Arc::from(body));
            }
            listed.push((name, segs));
        }
        let mut nzb = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<nzb xmlns=\"http://www.newzbin.com/DTD/2003/nzb\">\n");
        for (idx, (name, segs)) in listed.iter().enumerate() {
            let _ = writeln!(nzb, " <file poster=\"bench@nebula\" date=\"1700000000\" subject=\"{}\">", xml(&format!("[{}/{}] - \"{}\" yEnc (1/{})", idx + 1, listed.len(), name, segs.len())));
            nzb.push_str("  <groups><group>alt.binaries.test</group></groups>\n  <segments>\n");
            for s in segs {
                let _ = writeln!(nzb, "   <segment bytes=\"{}\" number=\"{}\">{}</segment>", s.bytes, s.number, xml(&s.id));
            }
            nzb.push_str("  </segments>\n </file>\n");
        }
        nzb.push_str("</nzb>\n");
        p.nzb = nzb;
        p
    }

    /// Todos los archivos de una carpeta, por orden de nombre.
    pub fn from_dir(dir: &Path, part: usize) -> std::io::Result<Self> {
        let mut names: Vec<_> = std::fs::read_dir(dir)?.filter_map(|e| e.ok()).filter(|e| e.path().is_file()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        let files = names.into_iter().map(|n| std::fs::read(dir.join(&n)).map(|d| (n, d))).collect::<std::io::Result<Vec<_>>>()?;
        Ok(Self::new(&files, part))
    }

    /// Elige `n` artículos (que no sean de los PAR2), siempre los mismos.
    pub fn pick(&self, n: usize) -> HashSet<String> {
        let mut out = HashSet::new();
        let mut seed = 7u64;
        while out.len() < n.min(self.data_ids.len()) {
            out.insert(self.data_ids[(lcg(&mut seed) as usize) % self.data_ids.len()].clone());
        }
        out
    }
}

/// `write!` sobre un Vec<u8>.
struct Str<'a>(&'a mut Vec<u8>);
impl std::fmt::Write for Str<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

/// El artículo con unas cuantas letras cambiadas en medio, sin tocar las que tienen un significado.
fn spoiled(body: &[u8]) -> Vec<u8> {
    let mut b = body.to_vec();
    let mid = b.len() / 2;
    for c in b[mid..].iter_mut().take(300).filter(|c| !matches!(c, b'\r' | b'\n' | b'=' | b'.')) {
        *c = b'k';
    }
    b
}

/// El servidor: lo que sirve, cómo falla (se puede cambiar en marcha) y lo que ha pasado.
pub struct Server {
    pub articles: Mutex<HashMap<String, Arc<[u8]>>>,
    pub user: String,
    pub password: String,
    /// Artículos que no tiene (430) y los retirados (451).
    pub missing: Mutex<HashSet<String>>,
    pub removed: Mutex<HashSet<String>>,
    /// Conexiones que admite; las demás reciben «502 Too many connections».
    pub max_conns: AtomicUsize,
    /// Lo que tarda en llegar cada respuesta, contado desde su petición (la distancia al servidor).
    pub delay_ms: AtomicU64,
    /// Rechaza el usuario aunque sea bueno (un fallo pasajero del proveedor).
    pub deny_login: AtomicBool,
    /// Tira lo que se le pida antes de haber contestado a lo anterior (no admite pipelining).
    pub deaf_while_busy: AtomicBool,
    /// Corta la conexión a mitad de los próximos `n` artículos.
    pub cut_bodies: AtomicUsize,
    /// Artículos que manda con el contenido cambiado: no cuadran con su CRC.
    pub corrupt: Mutex<HashSet<String>>,
    /// Caído: cierra las conexiones que haya y las que lleguen.
    pub down: AtomicBool,
    /// Conexiones a las que contesta desde que empezó; con las demás se queda callado.
    pub answers: AtomicUsize,

    pub active: AtomicUsize,
    /// El máximo de conexiones a la vez que ha visto.
    pub peak: AtomicUsize,
    pub logins: AtomicUsize,
    pub refused: AtomicUsize,
    pub bodies: AtomicU64,
    pub stats: AtomicU64,
    pub sent: AtomicU64,
    /// El máximo de peticiones pendientes a la vez en una conexión.
    pub queued: AtomicUsize,
    /// Órdenes que no son del protocolo (o que no debería mandar un cliente).
    pub strange: Mutex<Vec<String>>,
}

impl Server {
    pub fn new(user: &str, password: &str) -> Arc<Self> {
        Arc::new(Server {
            articles: Default::default(),
            user: user.into(),
            password: password.into(),
            missing: Default::default(),
            removed: Default::default(),
            max_conns: AtomicUsize::new(100),
            delay_ms: AtomicU64::new(0),
            deny_login: AtomicBool::new(false),
            deaf_while_busy: AtomicBool::new(false),
            cut_bodies: AtomicUsize::new(0),
            corrupt: Default::default(),
            down: AtomicBool::new(false),
            answers: AtomicUsize::new(usize::MAX),
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            logins: AtomicUsize::new(0),
            refused: AtomicUsize::new(0),
            bodies: AtomicU64::new(0),
            stats: AtomicU64::new(0),
            sent: AtomicU64::new(0),
            queued: AtomicUsize::new(0),
            strange: Default::default(),
        })
    }

    pub fn publish(&self, post: &Post) {
        self.articles.lock().unwrap().extend(post.articles.iter().map(|(k, v)| (k.clone(), v.clone())));
    }

    fn has(&self, id: &str) -> Result<Arc<[u8]>, &'static [u8]> {
        if self.removed.lock().unwrap().contains(id) {
            return Err(b"451 Article removed\r\n");
        }
        if self.missing.lock().unwrap().contains(id) {
            return Err(b"430 No such article\r\n");
        }
        self.articles.lock().unwrap().get(id).cloned().ok_or(b"430 No such article\r\n")
    }

    /// Atiende conexiones hasta que se suelta el futuro.
    pub async fn serve(self: Arc<Self>, listener: TcpListener) {
        loop {
            let Ok((sock, _)) = listener.accept().await else { continue };
            let _ = sock.set_nodelay(true);
            let me = self.clone();
            tokio::spawn(async move {
                if me.down.load(Ordering::SeqCst) {
                    return;
                }
                if me.answers.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_err() {
                    // Se queda abierta y sin decir nada hasta que el cliente se cansa.
                    let _ = tokio::io::copy(&mut { sock }, &mut tokio::io::sink()).await;
                    return;
                }
                let n = me.active.fetch_add(1, Ordering::SeqCst) + 1;
                if n > me.max_conns.load(Ordering::SeqCst) {
                    me.refused.fetch_add(1, Ordering::SeqCst);
                    let mut sock = sock;
                    let _ = sock.write_all(b"502 Too many connections\r\n").await;
                } else {
                    me.peak.fetch_max(n, Ordering::SeqCst);
                    let _ = me.client(sock).await;
                }
                me.active.fetch_sub(1, Ordering::SeqCst);
            });
        }
    }

    async fn client(&self, sock: TcpStream) -> std::io::Result<()> {
        let (r, w) = sock.into_split();
        let mut r = BufReader::new(r);
        let mut w = BufWriter::with_capacity(64 * 1024, w);
        w.write_all(b"200 nntp-bench ready\r\n").await?;
        w.flush().await?;
        // Una tarea lee las órdenes según llegan y apunta la hora: así la distancia se cuenta desde
        // cada petición, y las pedidas por adelantado se solapan como en la realidad.
        let (tx, mut rx) = mpsc::unbounded_channel::<(Instant, String)>();
        let pending = Arc::new(AtomicUsize::new(0));
        let waiting = pending.clone();
        let reader = tokio::spawn(async move {
            loop {
                let mut line = String::new();
                match r.read_line(&mut line).await {
                    Ok(0) | Err(_) => break,
                    _ => {}
                }
                waiting.fetch_add(1, Ordering::SeqCst);
                if tx.send((Instant::now(), line)).is_err() {
                    break;
                }
            }
        });
        let res = self.answer(&mut rx, &pending, &mut w).await;
        reader.abort();
        res
    }

    async fn answer(&self, rx: &mut mpsc::UnboundedReceiver<(Instant, String)>, pending: &AtomicUsize, w: &mut BufWriter<tokio::net::tcp::OwnedWriteHalf>) -> std::io::Result<()> {
        let (mut authed, mut got_user) = (false, String::new());
        while let Some((at, line)) = rx.recv().await {
            self.queued.fetch_max(pending.load(Ordering::SeqCst), Ordering::SeqCst);
            if self.down.load(Ordering::SeqCst) {
                return Ok(());
            }
            let delay = Duration::from_millis(self.delay_ms.load(Ordering::Relaxed));
            if !delay.is_zero() {
                tokio::time::sleep_until((at + delay).into()).await;
            }
            let cmd = line.trim();
            let up = cmd.to_ascii_uppercase();
            let arg = |n: usize| cmd.get(n..).unwrap_or("").trim().trim_matches(|c| c == '<' || c == '>').to_string();
            if up.starts_with("AUTHINFO USER") {
                got_user = arg(13);
                w.write_all(b"381 Password required\r\n").await?;
            } else if up.starts_with("AUTHINFO PASS") {
                self.logins.fetch_add(1, Ordering::SeqCst);
                authed = got_user == self.user && arg(13) == self.password && !self.deny_login.load(Ordering::SeqCst);
                w.write_all(if authed { b"281 Authentication accepted\r\n" as &[u8] } else { b"481 Authentication failed\r\n" }).await?;
            } else if up == "QUIT" {
                w.write_all(b"205 Bye\r\n").await?;
                return w.flush().await;
            } else if !authed {
                w.write_all(b"480 Authentication required\r\n").await?;
            } else if up.starts_with("STAT <") {
                self.stats.fetch_add(1, Ordering::Relaxed);
                let id = arg(4);
                match self.has(&id) {
                    Ok(_) => w.write_all(format!("223 0 <{id}>\r\n").as_bytes()).await?,
                    Err(e) => w.write_all(e).await?,
                }
            } else if up.starts_with("BODY <") || up.starts_with("ARTICLE <") {
                let art = up.starts_with("ARTICLE");
                let id = arg(if art { 7 } else { 4 });
                match self.has(&id) {
                    Ok(body) => {
                        self.bodies.fetch_add(1, Ordering::Relaxed);
                        self.sent.fetch_add(body.len() as u64, Ordering::Relaxed);
                        if art {
                            w.write_all(format!("220 0 <{id}>\r\nMessage-ID: <{id}>\r\nNewsgroups: alt.binaries.test\r\n\r\n").as_bytes()).await?;
                        } else {
                            w.write_all(format!("222 0 <{id}>\r\n").as_bytes()).await?;
                        }
                        if self.cut_bodies.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
                            w.write_all(&body[..body.len() / 2]).await?;
                            return w.flush().await;
                        }
                        if self.corrupt.lock().unwrap().contains(&id) {
                            w.write_all(&spoiled(&body)).await?;
                        } else {
                            w.write_all(&body).await?;
                        }
                    }
                    Err(e) => w.write_all(e).await?,
                }
            } else if up.starts_with("GROUP") {
                let n = self.articles.lock().unwrap().len();
                w.write_all(format!("211 {n} 1 {n} alt.binaries.test\r\n").as_bytes()).await?;
            } else if up.starts_with("DATE") {
                w.write_all(b"111 20260101000000\r\n").await?;
            } else if up.starts_with("CAPABILITIES") {
                w.write_all(b"101 Capability list:\r\nVERSION 2\r\nREADER\r\nAUTHINFO USER\r\n.\r\n").await?;
            } else if up.starts_with("MODE READER") {
                w.write_all(b"200 Reader mode\r\n").await?;
            } else {
                self.strange.lock().unwrap().push(cmd.to_string());
                w.write_all(b"500 Unknown command\r\n").await?;
            }
            w.flush().await?;
            pending.fetch_sub(1, Ordering::SeqCst);
            if self.deaf_while_busy.load(Ordering::SeqCst) {
                while rx.try_recv().is_ok() {
                    pending.fetch_sub(1, Ordering::SeqCst);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_with_nebula_decoder_rules() {
        // Todos los bytes, con '.' al principio de línea y caracteres críticos.
        let data: Vec<u8> = (0..=255u8).cycle().take(5000).collect();
        let mut enc = Vec::new();
        yenc(&data, &mut enc);
        let mut out = Vec::new();
        for l in enc.split(|&b| b == b'\n') {
            let l = l.strip_suffix(b"\r").unwrap_or(l);
            let l = l.strip_prefix(b"..").map(|r| [b".".as_slice(), r].concat()).unwrap_or(l.to_vec());
            let mut i = 0;
            while i < l.len() {
                if l[i] == b'=' {
                    i += 1;
                    out.push(l[i].wrapping_sub(106));
                } else {
                    out.push(l[i].wrapping_sub(42));
                }
                i += 1;
            }
        }
        assert_eq!(out, data);
        assert!(enc.split(|&b| b == b'\n').all(|l| l.len() <= LINE + 3));
    }
}
