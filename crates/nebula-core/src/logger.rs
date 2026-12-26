// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

use parking_lot::Mutex;
use serde::Serialize;
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Clone, Serialize)]
pub struct LogEntry {
    pub ts: u64,
    pub level: &'static str,
    pub msg: String,
}

struct Logger {
    buf: Mutex<VecDeque<LogEntry>>,
    file: Mutex<LogFile>,
}

/// `nebula.log`, con un tope: al pasar de `MAX_FILE` pasa a ser `nebula.old.log` y se empieza otro. Un
/// servidor puede estar meses sin reiniciarse.
struct LogFile {
    path: PathBuf,
    file: Option<File>,
    size: u64,
}

const MAX_FILE: u64 = 5 * 1024 * 1024;

impl LogFile {
    fn open(path: PathBuf) -> Self {
        let file = OpenOptions::new().create(true).append(true).open(&path).ok();
        let size = file.as_ref().and_then(|f| f.metadata().ok()).map_or(0, |m| m.len());
        let mut log = LogFile { path, file, size };
        log.rotate();
        log
    }

    fn rotate(&mut self) {
        if self.size <= MAX_FILE {
            return;
        }
        // Cerrado antes: Windows no deja cambiar el nombre a uno abierto.
        self.file = None;
        let _ = std::fs::rename(&self.path, self.path.with_extension("old.log"));
        self.file = OpenOptions::new().create(true).append(true).open(&self.path).ok();
        // Si no se ha podido, sigue con el mismo; se vuelve a probar dentro de otros 5 MB.
        self.size = 0;
    }

    fn write(&mut self, line: &str) {
        let Some(f) = self.file.as_mut() else { return };
        if f.write_all(line.as_bytes()).is_ok() {
            self.size += line.len() as u64;
        }
        self.rotate();
    }
}

static LOGGER: OnceLock<Logger> = OnceLock::new();
/// Copiar cada línea a la salida estándar (servidor: `docker logs`, journalctl).
static ECHO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn echo(on: bool) {
    ECHO.store(on, std::sync::atomic::Ordering::Relaxed);
}
const MAX_ENTRIES: usize = 2000;

pub fn init(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let _ = LOGGER.set(Logger {
        buf: Mutex::new(VecDeque::with_capacity(MAX_ENTRIES)),
        file: Mutex::new(LogFile::open(dir.join("nebula.log"))),
    });
}

/// Suelta `nebula.log`, para poder borrar su carpeta (Windows no deja con él abierto).
pub fn close() {
    if let Some(l) = LOGGER.get() {
        l.file.lock().file = None;
    }
}

/// Las líneas de más, con sangría: un título con saltos de línea no se puede hacer pasar por otra anotación.
fn indented(msg: &str) -> String {
    msg.replace("\r\n", "\n").replace(['\n', '\r'], "\n    ")
}

pub fn log(level: &'static str, msg: String) {
    let entry = LogEntry { ts: crate::util::now_ms(), level, msg };
    let text = indented(&entry.msg);
    if ECHO.load(std::sync::atomic::Ordering::Relaxed) {
        println!("[{}] {}", level.to_uppercase(), text);
    } else if cfg!(debug_assertions) {
        eprintln!("[{}] {}", level, text);
    }
    let Some(l) = LOGGER.get() else { return };
    let time = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    l.file.lock().write(&format!("{} [{}] {}\n", time, level.to_uppercase(), text));
    {
        let mut b = l.buf.lock();
        if b.len() >= MAX_ENTRIES {
            b.pop_front();
        }
        b.push_back(entry.clone());
    }
    crate::bus::emit(crate::bus::Event::Log(entry));
}

pub fn entries() -> Vec<LogEntry> {
    LOGGER.get().map(|l| l.buf.lock().iter().cloned().collect()).unwrap_or_default()
}

pub fn clear() {
    if let Some(l) = LOGGER.get() {
        l.buf.lock().clear();
    }
}

#[macro_export]
macro_rules! linfo {
    ($($arg:tt)*) => { $crate::logger::log("info", format!($($arg)*)) };
}
#[macro_export]
macro_rules! lwarn {
    ($($arg:tt)*) => { $crate::logger::log("warn", format!($($arg)*)) };
}
#[macro_export]
macro_rules! lerror {
    ($($arg:tt)*) => { $crate::logger::log("error", format!($($arg)*)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_message_is_one_entry() {
        assert_eq!(indented("a\r\n2026-12-25 [ERROR] b\rc"), "a\n    2026-12-25 [ERROR] b\n    c");
    }

    #[test]
    fn the_file_does_not_grow_forever() {
        let dir = std::env::temp_dir().join(format!("nebula-log-{}", crate::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut log = LogFile::open(dir.join("nebula.log"));
        let line = format!("{}\n", "x".repeat(1023));
        for _ in 0..12_000 {
            log.write(&line);
        }
        let size = |n: &str| std::fs::metadata(dir.join(n)).unwrap().len();
        assert!(size("nebula.log") <= MAX_FILE && size("nebula.old.log") <= MAX_FILE + 1024);
        // Al volver a abrir se sigue con el que hay.
        log.write("última\n");
        assert!(LogFile::open(dir.join("nebula.log")).size > 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
