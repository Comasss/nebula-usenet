// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Conexiones que acepta el servidor web: un máximo a la vez, y las que no dicen nada se cierran. Sin
//! esto, cualquiera de la red podría dejar a Nebula sin conexiones ni archivos que abrir.
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{ready, Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Sleep;

const MAX_CONNS: usize = 256;
/// Lo que se espera a que una conexión nueva mande su petición.
const FIRST_BYTE: Duration = Duration::from_secs(30);
/// Y a que pase algo en una abierta. Una petición puede tardar minutos en contestarse.
const IDLE: Duration = Duration::from_secs(15 * 60);

pub struct Capped {
    inner: TcpListener,
    free: Arc<Semaphore>,
}

impl Capped {
    pub fn new(inner: TcpListener) -> Self {
        Self { inner, free: Arc::new(Semaphore::new(MAX_CONNS)) }
    }
}

impl axum::serve::Listener for Capped {
    type Io = Conn;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Conn, SocketAddr) {
        // Con todas ocupadas, las nuevas esperan en la cola del sistema.
        let permit = self.free.clone().acquire_owned().await.expect("semáforo");
        loop {
            match self.inner.accept().await {
                Ok((io, from)) => {
                    let _ = io.set_nodelay(true);
                    return (Conn { io, idle: Box::pin(tokio::time::sleep(FIRST_BYTE)), _permit: permit }, from);
                }
                // Sin archivos libres, o la cortaron antes de aceptarla.
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }
}

/// Una conexión, que deja su sitio al cerrarse y se corta si se queda callada.
pub struct Conn {
    io: TcpStream,
    idle: Pin<Box<Sleep>>,
    _permit: OwnedSemaphorePermit,
}

impl Conn {
    fn busy(&mut self) {
        self.idle.as_mut().reset(tokio::time::Instant::now() + IDLE);
    }
}

impl AsyncRead for Conn {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        if let Poll::Ready(r) = Pin::new(&mut self.io).poll_read(cx, buf) {
            if buf.filled().len() > before {
                self.busy();
            }
            return Poll::Ready(r);
        }
        ready!(self.idle.as_mut().poll(cx));
        Poll::Ready(Err(io::ErrorKind::TimedOut.into()))
    }
}

impl AsyncWrite for Conn {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        let r = ready!(Pin::new(&mut self.io).poll_write(cx, data));
        self.busy();
        Poll::Ready(r)
    }

    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[io::IoSlice<'_>]) -> Poll<io::Result<usize>> {
        let r = ready!(Pin::new(&mut self.io).poll_write_vectored(cx, bufs));
        self.busy();
        Poll::Ready(r)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::serve::Listener;

    #[tokio::test]
    async fn a_closed_connection_leaves_its_place() {
        let mut l = Capped::new(TcpListener::bind("127.0.0.1:0").await.unwrap());
        let addr = l.local_addr().unwrap();
        let mut held = Vec::new();
        let mut clients = Vec::new();
        for _ in 0..MAX_CONNS {
            clients.push(TcpStream::connect(addr).await.unwrap());
            held.push(l.accept().await.0);
        }
        // Llena: la siguiente espera a que se vaya alguna.
        clients.push(TcpStream::connect(addr).await.unwrap());
        assert!(tokio::time::timeout(Duration::from_millis(200), l.accept()).await.is_err());
        held.pop();
        assert!(tokio::time::timeout(Duration::from_secs(5), l.accept()).await.is_ok());
    }
}
