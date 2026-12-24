// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

use regex::Regex;
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Causa de un error de red. El texto de reqwest solo dice que falló la petición; el motivo (nombre que no
/// existe, conexión rechazada, certificado…) va dentro.
pub fn error_chain(e: &dyn std::error::Error) -> String {
    let mut last = e;
    while let Some(cause) = last.source() {
        last = cause;
    }
    last.to_string()
}

pub fn now_secs() -> u64 {
    now_ms() / 1000
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Limpia un nombre para que sea un nombre de archivo válido en Windows.
pub fn sanitize_filename(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if (c as u32) < 32 => '_',
            c => c,
        })
        .collect();
    out = out.trim().trim_end_matches(['.', ' ']).to_string();
    if out.is_empty() {
        out = "descarga".into();
    }
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
        "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let stem = out.split('.').next().unwrap_or("").to_ascii_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        out.insert(0, '_');
    }
    clip_name(&out, 180, MAX_NAME)
}

/// Bytes que puede ocupar un nombre. El límite de Linux, Android y macOS es 255; se deja sitio para
/// lo que se le añade después (« (2)», «.par2», el id de la carpeta temporal).
const MAX_NAME: usize = 236;

/// Acorta un nombre a `chars` letras y `bytes` bytes como mucho, quitando del final del nombre y no
/// de la extensión: sin ella un vídeo deja de serlo, y todos los volúmenes de un RAR se llamarían igual.
pub fn clip_name(name: &str, chars: usize, bytes: usize) -> String {
    if name.len() <= bytes && name.chars().count() <= chars {
        return name.to_string();
    }
    let (stem, ext) = split_ext(name);
    let (chars, bytes) = (chars.saturating_sub(ext.chars().count()), bytes.saturating_sub(ext.len()));
    let mut end = 0;
    for (n, (i, c)) in stem.char_indices().enumerate() {
        if n >= chars || i + c.len_utf8() > bytes {
            break;
        }
        end = i + c.len_utf8();
    }
    format!("{}{}", stem[..end].trim_end_matches(['.', ' ']), ext)
}

/// Separa la extensión (con su punto), contando como parte de ella lo que distingue a los archivos de
/// un mismo conjunto: `.part01.rar`, `.7z.001`, `.vol07+08.par2`, `.es.srt`.
pub fn split_ext(name: &str) -> (&str, &str) {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:\.[a-z]{2,3}(?:-[a-z]{2,4})?\.(?:srt|ass|ssa|sub|idx|vtt|sup)|(?:\.(?:part\d+|vol\d+[+-]\d+|7z|zip|rar|tar))?\.[a-z0-9]{1,10})$").unwrap()
    });
    let at = RE.find(name).map(|m| m.start()).filter(|&i| i > 0).unwrap_or(name.len());
    name.split_at(at)
}

/// Velocímetro: calcula la velocidad media de un contador acumulado en una ventana deslizante.
pub struct Speedo {
    samples: VecDeque<(Instant, u64)>,
    window_ms: u128,
}

impl Speedo {
    pub fn new(window_ms: u128) -> Self {
        Self { samples: VecDeque::new(), window_ms }
    }

    pub fn push(&mut self, total: u64) {
        let now = Instant::now();
        self.samples.push_back((now, total));
        while let Some((t, _)) = self.samples.front() {
            if now.duration_since(*t).as_millis() > self.window_ms && self.samples.len() > 2 {
                self.samples.pop_front();
            } else {
                break;
            }
        }
    }

    pub fn rate(&self) -> u64 {
        let (Some(a), Some(b)) = (self.samples.front(), self.samples.back()) else {
            return 0;
        };
        let dt = b.0.duration_since(a.0).as_secs_f64();
        if dt < 0.2 || b.1 < a.1 {
            return 0;
        }
        ((b.1 - a.1) as f64 / dt) as u64
    }

    pub fn reset(&mut self) {
        self.samples.clear();
    }
}

impl Default for Speedo {
    fn default() -> Self {
        Self::new(3000)
    }
}

pub fn fmt_bytes(b: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{} {}", b, U[0])
    } else {
        format!("{:.1} {}", v, U[i])
    }
}

/// Avisa del avance de una copia (archivo y bytes copiados desde la vez anterior). Si devuelve
/// `false`, se deja a medias.
pub type Progress<'a> = &'a mut dyn FnMut(&Path, u64) -> bool;

/// Lo que lleva detrás el nombre de un archivo mientras se copia.
pub const COPYING: &str = ".nebula~";

/// Mueve un archivo a un sitio que no existe; si está en otra unidad, copia y borra. El nombre
/// definitivo solo aparece cuando la copia está entera: nunca queda un archivo a medias que parezca bueno.
pub fn move_file(src: &Path, dst: &Path, progress: Progress) -> io::Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    if exists(dst) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, dst.display().to_string()));
    }
    let meta = fs::symlink_metadata(src)?;
    if fs::rename(src, dst).is_ok() {
        progress(src, meta.len());
        return Ok(());
    }
    #[cfg(unix)]
    if meta.file_type().is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(src)?, dst)?;
        return fs::remove_file(src);
    }
    let mut tmp = dst.as_os_str().to_os_string();
    tmp.push(COPYING);
    let tmp = PathBuf::from(tmp);
    let copied = copy_file(src, &tmp, progress).and_then(|()| fs::rename(&tmp, dst));
    if copied.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    copied?;
    fs::remove_file(src)
}

fn copy_file(src: &Path, dst: &Path, progress: Progress) -> io::Result<()> {
    /// Lo que se copia entre aviso y aviso.
    const STEP: u64 = 32 * 1024 * 1024;
    let from = fs::File::open(src)?;
    let mut to = fs::File::create(dst)?;
    let mut left = from.metadata()?.len();
    while left > 0 {
        let n = io::copy(&mut io::Read::take(&from, STEP.min(left)), &mut to)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        left -= n;
        if !progress(src, n) {
            return Err(io::ErrorKind::Interrupted.into());
        }
    }
    // El original se borra justo después: que la copia esté en el disco y no solo en memoria.
    to.sync_all()?;
    if let Ok(m) = from.metadata().and_then(|m| m.modified()) {
        let _ = to.set_modified(m);
    }
    Ok(())
}

/// Mueve lo que hay dentro de una carpeta a otra, juntándolo con lo que ya tuviera y sin sustituir
/// nada: si un nombre está cogido, el que llega pasa a ser «nombre (2)». Dos archivos del mismo
/// tamaño y contenido se quedan en uno. Al primer error se para, y lo que falta sigue en `src`.
pub fn move_tree(src: &Path, dst: &Path, progress: Progress) -> io::Result<()> {
    move_tree_except(src, dst, &HashSet::new(), progress)
}

/// `move_tree` sin mover los archivos de `src` (los de fuera, no los de sus carpetas) que estén en `skip`.
pub fn move_tree_except(src: &Path, dst: &Path, skip: &HashSet<&str>, progress: Progress) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    let mut entries = fs::read_dir(src)?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let (from, to) = (entry.path(), dst.join(entry.file_name()));
        let is_dir = entry.file_type()?.is_dir();
        if !is_dir && skip.contains(entry.file_name().to_string_lossy().as_ref()) {
            continue;
        }
        if is_dir {
            // Entera y de una vez, si se puede.
            if !exists(&to) && fs::rename(&from, &to).is_ok() {
                continue;
            }
            let to = if exists(&to) && !to.is_dir() { free_dir(&to) } else { to };
            move_tree(&from, &to, progress)?;
            fs::remove_dir(&from)?;
        } else if !exists(&to) {
            move_file(&from, &to, progress)?;
        } else if same_content(&from, &to) {
            fs::remove_file(&from)?;
        } else {
            move_file(&from, &free_name(&to), progress)?;
        }
    }
    Ok(())
}

/// ¿Hay algo con ese nombre? También un enlace roto, que `Path::exists` no ve y se sobrescribiría.
pub fn exists(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

fn first_free(p: &Path, name: impl Fn(&str, u32) -> String) -> PathBuf {
    let own = file_name(p);
    let mut out = p.to_path_buf();
    let mut n = 2;
    while exists(&out) {
        out = p.with_file_name(name(&own, n));
        n += 1;
    }
    out
}

/// El primer nombre libre para un archivo: `p`, «p (2)», «p (3)»… con la extensión en su sitio.
pub fn free_name(p: &Path) -> PathBuf {
    first_free(p, numbered)
}

/// Lo mismo para una carpeta, que no tiene extensión: «Serie.1080p (2)».
pub fn free_dir(p: &Path) -> PathBuf {
    first_free(p, |name, n| format!("{} ({})", name, n))
}

/// «Peli.es.srt» con el 2 es «Peli (2).es.srt».
pub fn numbered(name: &str, n: u32) -> String {
    let (stem, ext) = split_ext(name);
    format!("{} ({}){}", stem, n, ext)
}

fn same_content(a: &Path, b: &Path) -> bool {
    use std::io::Read;
    let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) else { return false };
    if !ma.is_file() || !mb.is_file() || ma.len() != mb.len() {
        return false;
    }
    let (Ok(fa), Ok(fb)) = (fs::File::open(a), fs::File::open(b)) else { return false };
    let (mut fa, mut fb) = (io::BufReader::with_capacity(1 << 20, fa), io::BufReader::with_capacity(1 << 20, fb));
    let (mut x, mut y) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    let mut left = ma.len();
    while left > 0 {
        let n = left.min(1 << 20) as usize;
        if fa.read_exact(&mut x[..n]).is_err() || fb.read_exact(&mut y[..n]).is_err() || x[..n] != y[..n] {
            return false;
        }
        left -= n as u64;
    }
    true
}

/// Todos los archivos de una carpeta y de las que tenga dentro. Los enlaces no se siguen.
pub fn tree_files(dir: &Path) -> Vec<(PathBuf, u64)> {
    fn add(dir: &Path, depth: u32, out: &mut Vec<(PathBuf, u64)>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let Ok(md) = e.metadata() else { continue };
            if md.is_file() {
                out.push((e.path(), md.len()));
            } else if md.is_dir() && depth < 64 {
                add(&e.path(), depth + 1, out);
            }
        }
    }
    let mut out = Vec::new();
    add(dir, 0, &mut out);
    out.sort();
    out
}

pub fn list_files(dir: &Path) -> Vec<(PathBuf, u64)> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            if let Ok(md) = e.metadata() {
                if md.is_file() {
                    out.push((e.path(), md.len()));
                }
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

pub fn file_name(p: &Path) -> String {
    p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
}

/// ¿Parece un nombre ofuscado? Sin extensión reconocible (`a6a50c…c81e`) o una ristra larga
/// de letras y números sin separadores. Sirve para no cambiar un buen nombre por uno así.
pub fn looks_obfuscated(name: &str) -> bool {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, e),
        _ => return true,
    };
    let ext_ok = (1..=5).contains(&ext.len())
        && ext.chars().all(|c| c.is_ascii_alphanumeric())
        && ext.chars().any(|c| c.is_ascii_alphabetic() || ext.len() == 3);
    if !ext_ok {
        return true;
    }
    stem.len() >= 24 && stem.chars().all(|c| c.is_ascii_alphanumeric())
}

/// Clave para comparar nombres de descargas: minúsculas, solo letras y números.
pub fn dup_key(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

/// ¿Termina `name` en alguna de las extensiones (sin punto, da igual mayúsculas)?
pub fn has_extension(name: &str, exts: &[String]) -> bool {
    let Some((_, ext)) = name.rsplit_once('.') else { return false };
    let ext = ext.trim().to_ascii_lowercase();
    exts.iter().any(|e| e.trim().trim_start_matches('.').eq_ignore_ascii_case(&ext))
}

/// Borra las carpetas vacías de `dir` y, si no queda nada dentro, también `dir`.
pub fn remove_empty(dir: &Path) {
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                remove_empty(&e.path());
            }
        }
    }
    let _ = fs::remove_dir(dir);
}

/// Borra un directorio con reintentos (Windows puede tardar en liberar handles).
pub fn remove_dir_retry(dir: &Path) {
    for i in 0..5 {
        match fs::remove_dir_all(dir) {
            Ok(()) => return,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return,
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(200 * (i + 1))),
        }
    }
}

/// Extrae una contraseña con la convención "Nombre {{password}}".
pub fn split_password(name: &str) -> (String, Option<String>) {
    if let (Some(a), Some(b)) = (name.find("{{"), name.rfind("}}")) {
        if b > a + 2 {
            let pw = name[a + 2..b].trim().to_string();
            let clean = format!("{}{}", &name[..a], &name[b + 2..]).trim().to_string();
            if !pw.is_empty() {
                return (clean, Some(pw));
            }
        }
    }
    (name.to_string(), None)
}

/// Busca enlaces a NZB en un texto (una o varias líneas).
pub fn detect_nzb_urls(text: &str, patterns: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    if text.len() > 20_000 {
        return out;
    }
    for line in text.lines() {
        let t = line.trim().trim_matches(['"', '\'', '<', '>']);
        if t.is_empty() || t.len() > 4096 || t.contains(char::is_whitespace) {
            continue;
        }
        let lower = t.to_ascii_lowercase();
        if !(lower.starts_with("http://") || lower.starts_with("https://")) {
            continue;
        }
        let path = lower.split(['?', '#']).next().unwrap_or("");
        let hit = path.ends_with(".nzb")
            || path.ends_with(".nzb.gz")
            || patterns.iter().any(|p| !p.trim().is_empty() && lower.contains(&p.trim().to_ascii_lowercase()));
        if hit && !out.contains(&t.to_string()) {
            out.push(t.to_string());
        }
    }
    out
}

/// Deshace encodeURIComponent (%XX en UTF-8).
pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() && s.is_char_boundary(i + 1) && s.is_char_boundary(i + 3) {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obfuscated_names() {
        assert!(looks_obfuscated("6a9d9cde8057274c68ee918fa1f8dbbfb855bc387a236d197e49d6764285"));
        assert!(looks_obfuscated("a6a50c17a23322d596c91488a858b8b51d5c4decc0224d4976de1182c81e.par2"));
        assert!(!looks_obfuscated("Zero.Day.S01E03.2025.1080p.NF.MULTI.WEB-DL.DDP5.1.H.264-SPWEB.mkv"));
        assert!(!looks_obfuscated("movie.part01.rar"));
        assert!(!looks_obfuscated("movie.7z.001"));
        assert!(!looks_obfuscated("x.vol07+08.par2"));
    }

    #[test]
    fn long_names_keep_their_extension() {
        let long = "Очень длинное название фильма ".repeat(9);
        for ext in [".part01.rar", ".7z.001", ".vol07+08.par2", ".es.srt", ".mkv"] {
            let out = sanitize_filename(&format!("{}{}", long, ext));
            assert!(out.ends_with(ext) && out.len() <= MAX_NAME && out.starts_with("Очень"), "{}", out);
        }
        // El volumen 1 y el 2 siguen siendo distintos, y sin extensión también se acorta.
        assert_ne!(sanitize_filename(&format!("{}.r00", long)), sanitize_filename(&format!("{}.r01", long)));
        assert!(sanitize_filename(&long).len() <= MAX_NAME);
        assert_eq!(sanitize_filename("Corto.mkv"), "Corto.mkv");
        assert_eq!(sanitize_filename(&"a".repeat(400)).len(), 180);
        assert_eq!((split_ext("Peli.es.srt"), split_ext(".config"), split_ext("nada")), (("Peli", ".es.srt"), (".config", ""), ("nada", "")));
        assert_eq!(numbered("Peli.2020.WEB.mkv", 2), "Peli.2020.WEB (2).mkv");
        assert_eq!(numbered("Peli.pt-BR.srt", 2), "Peli (2).pt-BR.srt");
        assert_eq!(numbered("nada", 3), "nada (3)");
    }

    #[test]
    fn moving_never_replaces_anything() {
        let dir = std::env::temp_dir().join(format!("nebula-move-{}", new_id()));
        let (src, dst) = (dir.join("a"), dir.join("b"));
        let put = |p: &Path, d: &[u8]| {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, d).unwrap();
        };
        put(&src.join("peli.mkv"), b"nueva");
        put(&src.join("igual.nfo"), b"mismo texto");
        put(&src.join("Subs/es.srt"), b"uno");
        put(&src.join("Extras/x.txt"), b"x");
        put(&dst.join("peli.mkv"), b"de antes");
        put(&dst.join("igual.nfo"), b"mismo texto");
        put(&dst.join("Subs/en.srt"), b"dos");
        let mut seen = 0;
        move_tree(&src, &dst, &mut |_, n| {
            seen += n;
            true
        })
        .unwrap();
        let read = |p: &str| fs::read(dst.join(p)).unwrap();
        assert_eq!(read("peli.mkv"), b"de antes");
        assert_eq!(read("peli (2).mkv"), b"nueva");
        assert_eq!((read("Subs/es.srt"), read("Subs/en.srt"), read("Extras/x.txt")), (b"uno".to_vec(), b"dos".to_vec(), b"x".to_vec()));
        assert_eq!(tree_files(&dst).len(), 6);
        assert_eq!(seen, 8);
        assert!(tree_files(&src).is_empty());
        remove_empty(&src);
        assert!(!src.exists());
        assert!(move_file(&dst.join("peli.mkv"), &dst.join("igual.nfo"), &mut |_, _| true).is_err());
        assert_eq!(read("peli.mkv"), b"de antes");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_copy_shows_up_only_when_it_is_whole() {
        let dir = std::env::temp_dir().join(format!("nebula-copy-{}", new_id()));
        fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a"), dir.join("b"));
        fs::write(&a, vec![7u8; 100_000]).unwrap();
        assert!(copy_file(&a, &b, &mut |_, _| false).is_err());
        assert!(copy_file(&a, &b, &mut |_, _| true).is_ok());
        assert_eq!(fs::read(&b).unwrap(), vec![7u8; 100_000]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dup_and_ext() {
        assert_eq!(dup_key("Show.S01E01.1080p-GRP"), dup_key("show s01e01 1080p GRP"));
        let ex = vec!["exe".to_string(), ".LNK".to_string()];
        assert!(has_extension("setup.EXE", &ex));
        assert!(has_extension("a.lnk", &ex));
        assert!(!has_extension("movie.mkv", &ex));
        assert!(!has_extension("exe", &ex));
    }

    #[test]
    fn detect() {
        let p = crate::config::default_patterns();
        assert_eq!(detect_nzb_urls("https://x.org/file.nzb", &p).len(), 1);
        assert_eq!(detect_nzb_urls("https://x.org/getnzb/abc?i=1&r=k", &p).len(), 1);
        assert_eq!(detect_nzb_urls("https://x.org/api?t=get&id=abc&apikey=z", &p).len(), 1);
        assert!(detect_nzb_urls("https://google.com/search?q=nzb", &p).is_empty());
        assert!(detect_nzb_urls("hola que tal", &p).is_empty());
    }

    #[test]
    fn percent() {
        assert_eq!(percent_decode("Pel%C3%ADcula%20(2024).nzb"), "Película (2024).nzb");
        assert_eq!(percent_decode("a%2"), "a%2");
        assert_eq!(percent_decode("100%"), "100%");
    }
}
