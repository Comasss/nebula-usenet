// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

use crate::config::ServerConfig;
use crate::yenc::YencDecoder;
use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::{timeout, Sleep};

#[derive(Debug, Clone)]
pub enum NntpError {
    Io(String),
    Timeout,
    Tls(String),
    Auth(String),
    TooMany(String),
    NotFound,
    Unavailable(String),
    Protocol(String),
    /// Ha contestado a una petición posterior sin contestar a esta.
    Skipped,
}

impl NntpError {
    pub fn message(&self) -> String {
        match self {
            NntpError::Io(e) => t!("err.connection", error = e),
            NntpError::Timeout => t!("nntp.timeout"),
            NntpError::Tls(e) => t!("nntp.tls", error = e),
            NntpError::Auth(e) => t!("nntp.auth", detail = e),
            NntpError::TooMany(e) => t!("nntp.tooMany", detail = e),
            NntpError::NotFound => t!("nntp.notFound"),
            NntpError::Unavailable(e) => t!("nntp.unavailable", detail = e),
            NntpError::Protocol(e) => t!("nntp.protocol", detail = e),
            NntpError::Skipped => t!("nntp.protocol", detail = "pipelining"),
        }
    }
}

fn io_err(e: io::Error) -> NntpError {
    if e.kind() == io::ErrorKind::TimedOut {
        return NntpError::Timeout;
    }
    let msg = match e.kind() {
        io::ErrorKind::ConnectionRefused => t!("nntp.refused"),
        io::ErrorKind::ConnectionReset => t!("nntp.closed"),
        io::ErrorKind::UnexpectedEof => t!("nntp.closed"),
        _ => e.to_string(),
    };
    NntpError::Io(msg)
}

fn is_too_many(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    m.contains("too many") || m.contains("connection limit") || m.contains("max connections") || (m.contains("connections") && (m.contains("limit") || m.contains("maximum") || m.contains("exceed")))
}

enum Inner {
    Plain(TcpStream),
    Tls(tokio_native_tls::TlsStream<TcpStream>),
}

/// Lo que se acepta como respuesta a una petición. Un artículo no llega a 1 MB: esto es para que un servidor que no
/// calle no llene la memoria.
const MAX_ANSWER: u64 = 64 * 1024 * 1024;

/// Stream con timeout de inactividad: si no llega nada en `idle`, la lectura falla.
struct TimedStream {
    inner: Inner,
    sleep: Pin<Box<Sleep>>,
    idle: Duration,
    /// Bytes que puede traer aún la respuesta que se está leyendo.
    left: u64,
}

impl TimedStream {
    fn bump(&mut self) {
        let deadline = tokio::time::Instant::from_std(Instant::now() + self.idle);
        self.sleep.as_mut().reset(deadline);
    }
}

impl AsyncRead for TimedStream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.left == 0 {
            return Poll::Ready(Err(io::Error::new(io::ErrorKind::InvalidData, t!("nntp.badResponse", detail = "> 64 MB"))));
        }
        let before = buf.filled().len();
        let r = match &mut this.inner {
            Inner::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Inner::Tls(s) => Pin::new(s).poll_read(cx, buf),
        };
        match r {
            Poll::Ready(res) => {
                this.bump();
                this.left = this.left.saturating_sub((buf.filled().len() - before) as u64);
                Poll::Ready(res)
            }
            Poll::Pending => {
                if this.sleep.as_mut().poll(cx).is_ready() {
                    Poll::Ready(Err(io::Error::new(io::ErrorKind::TimedOut, "timeout")))
                } else {
                    Poll::Pending
                }
            }
        }
    }
}

impl AsyncWrite for TimedStream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        this.bump();
        match &mut this.inner {
            Inner::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Inner::Tls(s) => Pin::new(s).poll_write(cx, buf),
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut().inner {
            Inner::Plain(s) => Pin::new(s).poll_flush(cx),
            Inner::Tls(s) => Pin::new(s).poll_flush(cx),
        }
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut().inner {
            Inner::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Inner::Tls(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

/// Una conexión. Los artículos se pueden pedir por adelantado (NNTP pipelining): varios `request`,
/// un `flush` y después un `read_body` o `read_stat` por cada uno, en el mismo orden.
pub struct NntpConn {
    r: BufReader<TimedStream>,
    line: Vec<u8>,
    /// Peticiones sin mandar.
    out: Vec<u8>,
    /// Identificadores pedidos y sin contestar, en orden.
    asked: VecDeque<Vec<u8>>,
    /// Las respuestas dicen de qué artículo son. Sin eso no se puede saber si alguna se ha perdido
    /// por el camino, y pedir por adelantado no es seguro.
    pub names_articles: bool,
    user: String,
    pass: String,
    /// Ya ha contestado a alguna petición de artículo.
    served: bool,
    pub greeting: String,
}

impl NntpConn {
    pub async fn connect(cfg: &ServerConfig, idle: Duration) -> Result<Self, NntpError> {
        let host = cfg.host.trim();
        if host.is_empty() {
            return Err(NntpError::Io(t!("nntp.noHost")));
        }
        let tcp = connect_tcp(host, cfg.port).await?;
        let _ = tcp.set_nodelay(true);
        let inner = if cfg.ssl {
            let mut b = native_tls::TlsConnector::builder();
            if !cfg.verify_cert {
                b.danger_accept_invalid_certs(true).danger_accept_invalid_hostnames(true);
            }
            let connector = tokio_native_tls::TlsConnector::from(b.build().map_err(|e| NntpError::Tls(e.to_string()))?);
            let tls = timeout(Duration::from_secs(20), connector.connect(host, tcp))
                .await
                .map_err(|_| NntpError::Timeout)?
                .map_err(|e| NntpError::Tls(e.to_string()))?;
            Inner::Tls(tls)
        } else {
            Inner::Plain(tcp)
        };
        let stream = TimedStream {
            inner,
            sleep: Box::pin(tokio::time::sleep(idle)),
            idle,
            left: MAX_ANSWER,
        };
        let mut conn = NntpConn {
            r: BufReader::with_capacity(256 * 1024, stream),
            line: Vec::with_capacity(16 * 1024),
            out: Vec::new(),
            asked: VecDeque::new(),
            names_articles: true,
            user: cfg.username.clone(),
            pass: cfg.password.clone(),
            served: false,
            greeting: String::new(),
        };
        conn.r.get_mut().bump();
        let (code, msg) = conn.read_status().await?;
        conn.greeting = msg.clone();
        match code {
            200 | 201 => {}
            400 | 502 => {
                return Err(if is_too_many(&msg) { NntpError::TooMany(msg) } else { NntpError::Unavailable(msg) })
            }
            _ => return Err(NntpError::Protocol(format!("{} {}", code, msg))),
        }
        if !conn.user.is_empty() {
            conn.auth().await?;
        }
        Ok(conn)
    }

    async fn auth(&mut self) -> Result<(), NntpError> {
        let cmd = format!("AUTHINFO USER {}\r\n", self.user);
        let (code, msg) = self.command(&cmd).await?;
        match code {
            281 => return Ok(()),
            381 => {}
            _ => return Err(classify_auth(code, msg)),
        }
        let cmd = format!("AUTHINFO PASS {}\r\n", self.pass);
        let (code, msg) = self.command(&cmd).await?;
        match code {
            281 => Ok(()),
            _ => Err(classify_auth(code, msg)),
        }
    }

    async fn command(&mut self, cmd: &str) -> Result<(u16, String), NntpError> {
        let w = self.r.get_mut();
        w.write_all(cmd.as_bytes()).await.map_err(io_err)?;
        w.flush().await.map_err(io_err)?;
        self.read_status().await
    }

    async fn read_line(&mut self) -> Result<usize, NntpError> {
        self.line.clear();
        let n = self.r.read_until(b'\n', &mut self.line).await.map_err(io_err)?;
        if n == 0 {
            return Err(NntpError::Io(t!("nntp.closed")));
        }
        Ok(n)
    }

    async fn read_status(&mut self) -> Result<(u16, String), NntpError> {
        self.read_line().await?;
        let s = String::from_utf8_lossy(&self.line).trim().to_string();
        let code: u16 = s
            .get(..3)
            .and_then(|c| c.parse().ok())
            .ok_or_else(|| NntpError::Protocol(t!("nntp.badResponse", detail = s.chars().take(80).collect::<String>())))?;
        Ok((code, s.get(4..).unwrap_or("").to_string()))
    }

    /// Apunta la petición de un artículo (o, con `stat`, de si existe) para mandarla con `flush`.
    pub fn request(&mut self, msgid: &str, stat: bool) {
        // Los identificadores salen de un NZB, que puede traer cualquier cosa: un salto de línea
        // sería otra orden para el servidor. `nzb::parse` ya los limpia; esto es por si acaso.
        let id: Vec<u8> = msgid.bytes().filter(|b| *b > b' ' && !matches!(b, 0x7f | b'<' | b'>')).collect();
        self.out.extend_from_slice(if stat { b"STAT <" } else { b"BODY <" });
        self.out.extend_from_slice(&id);
        self.out.extend_from_slice(b">\r\n");
        self.asked.push_back(id);
    }

    pub async fn flush(&mut self) -> Result<(), NntpError> {
        if self.out.is_empty() {
            return Ok(());
        }
        let w = self.r.get_mut();
        w.write_all(&self.out).await.map_err(io_err)?;
        w.flush().await.map_err(io_err)?;
        self.out.clear();
        Ok(())
    }

    /// Lee la primera línea de la respuesta a un artículo. `Ok` si es `want`.
    async fn article_status(&mut self, want: u16) -> Result<(), NntpError> {
        // El tiempo de espera cuenta desde ahora: puede que se pidiera hace rato.
        let stream = self.r.get_mut();
        stream.bump();
        stream.left = MAX_ANSWER;
        let (code, msg) = self.read_status().await?;
        let served = std::mem::replace(&mut self.served, true);
        let id = self.asked.pop_front().unwrap_or_default();
        match code {
            c if c == want => {
                // «222 0 <id>». Si es la de otro que también se ha pedido, el servidor se ha saltado
                // alguno: guardarla como si fuera este estropearía el archivo.
                let named = msg.split_once('<').and_then(|(_, r)| r.split_once('>')).map(|(n, _)| n.as_bytes());
                if named == Some(&id[..]) {
                    return Ok(());
                }
                if named.is_some_and(|n| self.asked.iter().any(|a| a == n)) {
                    return Err(NntpError::Skipped);
                }
                self.names_articles = false;
                Ok(())
            }
            // 451: retirado por el proveedor (DMCA). 501: no entiende el identificador.
            411 | 420 | 423 | 430 | 451 | 501 => Err(NntpError::NotFound),
            // La sesión ha caducado: con una conexión nueva se vuelve a entrar.
            480 if served && !self.user.is_empty() => Err(NntpError::Io(t!("nntp.closed"))),
            480..=482 => Err(classify_auth(code, msg)),
            400 | 502 | 503 if is_too_many(&msg) => Err(NntpError::TooMany(msg)),
            400 | 502 => Err(NntpError::Unavailable(msg)),
            _ => Err(NntpError::Protocol(format!("{} {}", code, msg))),
        }
    }

    /// Lee el cuerpo del siguiente artículo pedido y lo decodifica (yEnc). Devuelve los bytes recibidos.
    pub async fn read_body(&mut self, dec: &mut YencDecoder) -> Result<u64, NntpError> {
        self.article_status(222).await?;
        let mut raw = 0u64;
        loop {
            let n = self.read_line().await?;
            raw += n as u64;
            let mut l: &[u8] = &self.line;
            while let Some((&last, rest)) = l.split_last() {
                if last == b'\n' || last == b'\r' {
                    l = rest;
                } else {
                    break;
                }
            }
            if l == b"." {
                break;
            }
            if l.starts_with(b"..") {
                l = &l[1..];
            }
            dec.feed_line(l);
        }
        Ok(raw)
    }

    /// Lee si existe el siguiente artículo preguntado (STAT).
    pub async fn read_stat(&mut self) -> Result<bool, NntpError> {
        match self.article_status(223).await {
            Ok(()) => Ok(true),
            Err(NntpError::NotFound) => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub async fn date(&mut self) -> Result<String, NntpError> {
        let (code, msg) = self.command("DATE\r\n").await?;
        if code == 111 {
            Ok(msg)
        } else {
            Err(NntpError::Protocol(format!("{} {}", code, msg)))
        }
    }

    pub async fn quit(mut self) {
        let _ = timeout(Duration::from_secs(2), self.command("QUIT\r\n")).await;
    }
}

/// Conecta por TCP probando todas las direcciones del host (IPv4 primero) de forma escalonada:
/// si una ruta (típicamente IPv6 tras una VPN) no responde, no bloquea a las demás.
async fn connect_tcp(host: &str, port: u16) -> Result<TcpStream, NntpError> {
    let not_found = || NntpError::Io(t!("nntp.hostNotFound", host = host));
    let addrs: Vec<std::net::SocketAddr> = timeout(Duration::from_secs(10), tokio::net::lookup_host((host, port)))
        .await
        .map_err(|_| NntpError::Io(t!("nntp.dns", host = host)))?
        .map_err(|_| not_found())?
        .collect();
    let (v4, v6): (Vec<_>, Vec<_>) = addrs.into_iter().partition(|a| a.is_ipv4());
    let mut ordered: Vec<std::net::SocketAddr> = Vec::with_capacity(v4.len() + v6.len());
    for i in 0..v4.len().max(v6.len()) {
        ordered.extend(v4.get(i).copied());
        ordered.extend(v6.get(i).copied());
    }
    if ordered.is_empty() {
        return Err(not_found());
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let mut set = tokio::task::JoinSet::new();
    let mut next = 0;
    let mut last_err: Option<NntpError> = None;
    loop {
        if next < ordered.len() {
            let a = ordered[next];
            next += 1;
            set.spawn(async move { timeout(Duration::from_secs(15), TcpStream::connect(a)).await });
        }
        let wait = if next < ordered.len() {
            Duration::from_millis(250)
        } else {
            deadline.saturating_duration_since(tokio::time::Instant::now())
        };
        match timeout(wait, set.join_next()).await {
            Ok(Some(Ok(Ok(Ok(stream))))) => {
                set.abort_all();
                return Ok(stream);
            }
            Ok(Some(Ok(Ok(Err(e))))) => last_err = Some(io_err(e)),
            Ok(Some(Ok(Err(_)))) => last_err = Some(NntpError::Timeout),
            Ok(Some(Err(_))) => {}
            Ok(None) => {
                if next >= ordered.len() {
                    break;
                }
            }
            Err(_) => {
                if next >= ordered.len() {
                    break;
                }
            }
        }
    }
    set.abort_all();
    Err(match last_err {
        Some(NntpError::Timeout) | None => NntpError::Io(t!("nntp.noResponse", host = host, port = port)),
        Some(e) => e,
    })
}

fn classify_auth(code: u16, msg: String) -> NntpError {
    if is_too_many(&msg) {
        NntpError::TooMany(msg)
    } else {
        NntpError::Auth(format!("{} {}", code, msg).trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un servidor que contesta sin acabar nunca, ni siquiera la línea, no llena la memoria.
    #[tokio::test]
    async fn an_endless_answer_is_cut() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cfg = ServerConfig { host: "127.0.0.1".into(), port: l.local_addr().unwrap().port(), ssl: false, username: String::new(), ..Default::default() };
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            s.write_all(b"200 hola\r\n222 0 <a@x>\r\n=ybegin line=128 size=9 name=x\r\n").await.unwrap();
            let zeros = vec![b'x'; 1 << 20];
            while s.write_all(&zeros).await.is_ok() {}
        });
        let mut c = NntpConn::connect(&cfg, Duration::from_secs(5)).await.unwrap();
        c.request("a@x", false);
        c.flush().await.unwrap();
        assert!(matches!(c.read_body(&mut YencDecoder::new()).await, Err(NntpError::Io(_))));
        assert!(c.line.len() as u64 <= MAX_ANSWER + (1 << 20));
    }

    /// Sondeo real sin credenciales: NEBULA_PROBE=host:puerto[:ssl] cargo test probe -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn probe() {
        let spec = std::env::var("NEBULA_PROBE").expect("NEBULA_PROBE=host:puerto[:ssl]");
        let parts: Vec<&str> = spec.split(':').collect();
        let cfg = ServerConfig {
            host: parts[0].into(),
            port: parts[1].parse().unwrap(),
            ssl: parts.get(2) == Some(&"ssl"),
            username: String::new(),
            ..Default::default()
        };
        let t = std::time::Instant::now();
        match NntpConn::connect(&cfg, Duration::from_secs(20)).await {
            Ok(c) => println!("OK en {} ms · saludo: {}", t.elapsed().as_millis(), c.greeting),
            Err(e) => panic!("fallo tras {} ms: {}", t.elapsed().as_millis(), e.message()),
        }
    }
}
