// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Escritura a disco de los artículos descargados.
//!
//! Antes cada conexión escribía su artículo con `spawn_blocking` y esperaba: con 20 o más
//! conexiones escribiendo en el mismo archivo, el núcleo las serializa con el cerrojo del inodo y
//! se iba mucha CPU girando en él (perfil de dev/bench.py). Ahora un único hilo escribe en orden
//! de llegada y marca cada segmento como hecho; la conexión no espera y sigue con el siguiente
//! artículo con otro búfer. La cola está limitada para que un disco lento frene la descarga en
//! vez de llenar la memoria.
//!
//! Ese hilo también abre y cierra los archivos. Con el estado del motor bloqueado no se toca el disco:
//! si la carpeta está en un NAS dormido, la interfaz y la API seguirían sin responder hasta que despierte.
use crate::engine::{Engine, Outcome, Task};
use parking_lot::Mutex;
use std::fs::{File, OpenOptions};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// Artículos esperando a escribirse (unos 25 MB con artículos de 750 KB).
const QUEUE: usize = 32;
/// Búferes que se guardan para reutilizar.
const POOL: usize = 48;

/// ¿Ha fallado porque no queda sitio (o cuota de disco)? El número cambia con el sistema: 28 en
/// Linux, Android y macOS; 112 y 39 en Windows, que en Linux son otras cosas.
pub fn is_full(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{QuotaExceeded, StorageFull};
    matches!(e.kind(), StorageFull | QuotaExceeded) || (cfg!(windows) && matches!(e.raw_os_error(), Some(112) | Some(39)))
}

#[cfg(unix)]
fn write_all_at(f: &File, buf: &[u8], off: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(f, buf, off)
}

#[cfg(windows)]
fn write_all_at(f: &File, mut buf: &[u8], mut off: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_write(buf, off)?;
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::WriteZero, t!("err.emptyWrite")));
        }
        buf = &buf[n..];
        off += n as u64;
    }
    Ok(())
}

/// Un archivo de la carpeta temporal. Se abre al escribir en él por primera vez.
pub struct OutFile {
    path: PathBuf,
    /// Cómo se llama si ya se le había cambiado el nombre.
    renamed: Option<PathBuf>,
    /// Tamaño que tendrá, para reservarlo (0 = no se sabe).
    size: u64,
    /// Ya consta algo descargado en él: tiene que existir.
    had_data: bool,
    file: Mutex<Option<File>>,
    lost: AtomicBool,
}

impl OutFile {
    pub fn new(path: PathBuf, renamed: Option<PathBuf>, size: u64, had_data: bool) -> Arc<Self> {
        Arc::new(OutFile { path, renamed, size, had_data, file: Mutex::new(None), lost: AtomicBool::new(false) })
    }

    pub fn write(&self, data: &[u8], offset: u64) -> std::io::Result<()> {
        let mut g = self.file.lock();
        let file = match &mut *g {
            Some(f) => f,
            slot => slot.insert(self.open()?),
        };
        write_all_at(file, data, offset)
    }

    fn open(&self) -> std::io::Result<File> {
        // Se conserva el tipo de error: si es que no queda sitio, se para la cola entera.
        let context = |e: std::io::Error, msg: String| std::io::Error::new(e.kind(), msg);
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| {
                let msg = t!("err.createTemp", path = dir.display(), error = e);
                context(e, msg)
            })?;
        }
        if let Some(real) = self.renamed.as_ref().filter(|r| self.had_data && !crate::util::exists(&self.path) && crate::util::exists(r)) {
            let _ = std::fs::rename(real, &self.path);
        }
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&self.path).map_err(|e| {
            let msg = t!("err.create", path = self.path.display(), error = e);
            context(e, msg)
        })?;
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        if len == 0 && self.had_data {
            self.lost.store(true, Ordering::Relaxed);
        }
        if len < self.size {
            let _ = file.set_len(self.size);
        }
        Ok(file)
    }

    /// ¿Se había descargado algo en este archivo y al abrirlo ya no estaba? Se dice una sola vez.
    pub fn was_lost(&self) -> bool {
        self.lost.swap(false, Ordering::Relaxed)
    }

    /// Lo cierra aunque alguien lo siga teniendo: en Windows, 7-Zip y par2 no pueden leer un archivo
    /// abierto para escribir.
    pub fn close(&self) {
        *self.file.lock() = None;
    }
}

/// Fuerza el paso al disco de un archivo ya escrito.
pub fn sync(path: &std::path::Path) -> std::io::Result<()> {
    OpenOptions::new().write(true).open(path)?.sync_data()
}

pub struct Write {
    pub file: Arc<OutFile>,
    pub data: Vec<u8>,
    pub offset: u64,
    pub task: Task,
    pub sidx: usize,
    pub gen: u64,
    pub crc_ok: bool,
}

#[derive(Default)]
pub struct DiskWriter {
    tx: Mutex<Option<mpsc::Sender<Write>>>,
    pool: Arc<Mutex<Vec<Vec<u8>>>>,
    /// Lo que se ha dado a escribir y aún no consta como hecho.
    waiting: Arc<AtomicUsize>,
}

impl DiskWriter {
    /// Un búfer vacío (reutilizado si hay alguno).
    pub fn buffer(&self) -> Vec<u8> {
        let mut b = self.pool.lock().pop().unwrap_or_default();
        b.clear();
        b
    }

    /// Encola la escritura. Cuando termina se llama a `Engine::complete` (o a `write_error`).
    /// Espera solo si la cola está llena.
    pub async fn submit(&self, e: &Arc<Engine>, w: Write) {
        self.waiting.fetch_add(1, Ordering::SeqCst);
        if let Some(w) = self.send(e, w).await {
            write_now(e, w);
            self.waiting.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// Espera, como mucho `max`, a que se escriba todo lo que está en la cola.
    pub fn flush(&self, max: Duration) {
        let start = Instant::now();
        while self.waiting.load(Ordering::SeqCst) > 0 && start.elapsed() < max {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Lo pasa al hilo de disco. Si no puede, lo devuelve.
    async fn send(&self, e: &Arc<Engine>, w: Write) -> Option<Write> {
        let tx = {
            let mut g = self.tx.lock();
            match g.as_ref().filter(|t| !t.is_closed()) {
                Some(t) => t.clone(),
                None => {
                    let (tx, rx) = mpsc::channel(QUEUE);
                    let weak = Arc::downgrade(e);
                    let (pool, waiting) = (self.pool.clone(), self.waiting.clone());
                    let spawned = std::thread::Builder::new().name("nebula-disk".into()).spawn(move || run(weak, rx, pool, waiting));
                    if spawned.is_err() {
                        // Sin hilo (no debería pasar): se escribe donde esté.
                        return Some(w);
                    }
                    *g = Some(tx.clone());
                    tx
                }
            }
        };
        tx.send(w).await.err().map(|mpsc::error::SendError(w)| w)
    }
}

/// Escribe y marca el segmento; devuelve el búfer para reutilizarlo.
fn write_now(e: &Arc<Engine>, w: Write) -> Vec<u8> {
    let done = w.file.write(&w.data, w.offset);
    if w.file.was_lost() {
        e.file_lost(&w.task.job_id, w.task.file as usize);
    }
    match done {
        Ok(()) => e.complete(&w.task, w.sidx, w.gen, Outcome::Ok { crc_ok: w.crc_ok }),
        Err(err) => e.write_error(&w.task, w.sidx, w.gen, err),
    }
    w.data
}

fn run(engine: Weak<Engine>, mut rx: mpsc::Receiver<Write>, pool: Arc<Mutex<Vec<Vec<u8>>>>, waiting: Arc<AtomicUsize>) {
    while let Some(w) = rx.blocking_recv() {
        let Some(e) = engine.upgrade() else { break };
        let buf = write_now(&e, w);
        waiting.fetch_sub(1, Ordering::SeqCst);
        drop(e);
        let mut p = pool.lock();
        if p.len() < POOL && buf.capacity() > 0 {
            p.push(buf);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AppPaths, Settings};
    use crate::engine::{AddRequest, SegState};

    /// Con el disco ocupado, al cerrar se espera a lo que ya había llegado y consta como descargado. Si el disco no
    /// contesta, se cierra igual.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn closing_waits_for_a_busy_disk() {
        let dir = std::env::temp_dir().join(format!("nebula-disk-{}", crate::util::new_id()));
        let paths = AppPaths::with(dir.join("datos"), dir.join("tools"));
        let settings = Settings { download_dir: dir.join("bajadas").to_string_lossy().into(), ..Default::default() };
        let e = Engine::new(Arc::new(crate::Headless), paths.clone(), settings);
        let segments: String = (1..=5).map(|n| format!(r#"<segment bytes="4" number="{n}">{n}@x</segment>"#)).collect();
        let nzb = format!(r#"<nzb><file subject="&quot;a.bin&quot;"><segments>{segments}</segments></file></nzb>"#);
        let p = e.register_pending(nzb.into_bytes(), "a.nzb", false, "a".into()).unwrap();
        let job_id = e.add_job(AddRequest::with_defaults(&p, true)).unwrap();
        for s in &mut e.st.lock().jobs[0].files[0].segments {
            s.state = SegState::Active;
        }
        let file = OutFile::new(dir.join("a.bin"), None, 0, false);
        let write = |seg: u32| Write {
            file: file.clone(),
            data: vec![b'0' + seg as u8; 4],
            offset: seg as u64 * 4,
            task: Task { job_id: job_id.clone(), file: 0, seg, message_id: String::new(), bytes: 4, stat: false },
            sidx: 0,
            gen: 0,
            crc_ok: true,
        };
        // Un disco que tarda en contestar.
        let busy = |ms: u64| {
            let (file, (tx, rx)) = (file.clone(), std::sync::mpsc::channel());
            std::thread::spawn(move || {
                let _held = file.file.lock();
                tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(ms));
            });
            rx.recv().unwrap();
        };
        busy(1500);
        e.disk.submit(&e, write(0)).await;
        let start = Instant::now();
        e.disk.flush(Duration::from_millis(100));
        assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
        for seg in 1..5 {
            e.disk.submit(&e, write(seg)).await;
        }
        e.shutdown();
        let queue: serde_json::Value = serde_json::from_slice(&std::fs::read(paths.queue_file()).unwrap()).unwrap();
        assert_eq!(queue["jobs"][0]["files"][0]["done"], "1f");
        assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), b"00001111222233334444");
        // Lo que se guarde después no lo pierde, aunque no se haya forzado al disco.
        e.save_queue();
        let queue: serde_json::Value = serde_json::from_slice(&std::fs::read(paths.queue_file()).unwrap()).unwrap();
        assert_eq!(queue["jobs"][0]["files"][0]["done"], "1f");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
