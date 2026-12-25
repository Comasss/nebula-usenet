// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Lectura de archivos PAR2: a qué juego pertenece cada uno y qué archivos describe.
//!
//! Un NZB puede traer varios juegos (uno por capítulo, uno por disco…) y sus archivos se pueden
//! llamar de cualquier manera. Lo que dice de qué juego es cada uno es el identificador que llevan
//! dentro todos sus paquetes, no el nombre.
use crate::util;
use md5::{Digest, Md5};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"PAR2\0PKT";
const MAIN: &[u8; 16] = b"PAR 2.0\0Main\0\0\0\0";
const FILE_DESC: &[u8; 16] = b"PAR 2.0\0FileDesc";
const RECOVERY: &[u8; 16] = b"PAR 2.0\0RecvSlic";
/// Cabecera de cada paquete: marca, longitud, MD5, juego y tipo.
const HEADER: u64 = 64;
/// Lo que puede ocupar un paquete de los que se leen enteros (nombres y sumas; los datos se saltan).
const MAX_BODY: u64 = 1024 * 1024;

/// Identificador de un juego PAR2.
pub type SetId = [u8; 16];

/// Un archivo de los que describe un juego.
#[derive(Debug, Clone, PartialEq)]
pub struct Described {
    /// El nombre tal como viene, que es el que busca par2 (puede llevar carpetas).
    pub raw: String,
    /// Solo el nombre, válido para el disco.
    pub name: String,
    pub hash16k: [u8; 16],
    pub size: u64,
}

/// Lo que se saca de un archivo PAR2 sobre uno de los juegos que contiene (lo normal es uno).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Info {
    pub set: SetId,
    /// Tamaño de bloque; 0 si no trae el paquete principal.
    pub block_size: u64,
    /// Bloques de recuperación que lleva.
    pub blocks: u32,
    pub files: Vec<Described>,
}

/// Un juego PAR2 con todos sus archivos presentes en la carpeta.
#[derive(Debug, Clone, Default)]
pub struct Set {
    pub id: SetId,
    pub files: Vec<Described>,
    /// Sus archivos PAR2: primero el que mejor sirve de índice.
    pub par2: Vec<PathBuf>,
}

impl Set {
    /// Con el paquete principal y la lista de archivos se puede verificar; con menos, no.
    pub fn usable(&self) -> bool {
        !self.files.is_empty()
    }
    /// Un nombre para enseñar: el del archivo mayor que describe.
    pub fn label(&self) -> String {
        self.files.iter().max_by_key(|f| f.size).map(|f| f.name.clone()).unwrap_or_default()
    }
}

/// ¿Empieza por la marca de PAR2? (los hay sin extensión en publicaciones ofuscadas).
pub fn has_magic(path: &Path) -> bool {
    let mut b = [0u8; 8];
    File::open(path).and_then(|mut f| f.read_exact(&mut b)).map(|_| &b == MAGIC).unwrap_or(false)
}

pub fn has_extension(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".par2")
}

/// Busca la marca a partir de donde está el lector. Devuelve su posición, con el lector en cualquier sitio.
fn next_magic<R: Read + Seek>(r: &mut R, from: u64) -> Option<u64> {
    const BLOCK: usize = 64 * 1024;
    r.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = vec![0u8; BLOCK + 7];
    let mut kept = 0usize;
    let mut base = from;
    loop {
        let mut n = kept;
        while n < buf.len() {
            match r.read(&mut buf[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(_) => return None,
            }
        }
        if n < MAGIC.len() {
            return None;
        }
        if let Some(p) = memchr::memmem::find(&buf[..n], MAGIC) {
            return Some(base + p as u64);
        }
        if n < buf.len() {
            return None;
        }
        // La marca puede quedar partida entre dos lecturas.
        buf.copy_within(n - 7..n, 0);
        base += (n - 7) as u64;
        kept = 7;
    }
}

/// Lee los paquetes de un archivo PAR2. Los de datos se saltan sin leerlos, y los dañados también.
pub fn read(path: &Path) -> Vec<Info> {
    let Ok(f) = File::open(path) else { return Vec::new() };
    let Ok(len) = f.metadata().map(|m| m.len()) else { return Vec::new() };
    parse(&mut BufReader::new(f), len)
}

fn parse<R: Read + Seek>(r: &mut R, len: u64) -> Vec<Info> {
    let mut out: Vec<Info> = Vec::new();
    let mut pos = 0u64;
    while pos + HEADER <= len {
        let mut head = [0u8; HEADER as usize];
        if r.seek(SeekFrom::Start(pos)).is_err() || r.read_exact(&mut head).is_err() {
            break;
        }
        let size = u64::from_le_bytes(head[8..16].try_into().unwrap_or_default());
        // El resto del archivo, no una suma: la longitud la pone quien hizo el archivo.
        if &head[..8] != MAGIC || size < HEADER || size % 4 != 0 || size > len - pos {
            match next_magic(r, pos + 1) {
                Some(p) => {
                    pos = p;
                    continue;
                }
                None => break,
            }
        }
        let set: SetId = head[32..48].try_into().unwrap_or_default();
        let kind = &head[48..64];
        let at = |out: &mut Vec<Info>| match out.iter().position(|i| i.set == set) {
            Some(i) => i,
            None => {
                out.push(Info { set, ..Default::default() });
                out.len() - 1
            }
        };
        if kind == RECOVERY {
            let i = at(&mut out);
            out[i].blocks = out[i].blocks.saturating_add(1);
        } else if (kind == MAIN || kind == FILE_DESC) && size <= MAX_BODY {
            let mut body = vec![0u8; (size - HEADER) as usize];
            if r.read_exact(&mut body).is_err() {
                break;
            }
            let mut md5 = Md5::new();
            md5.update(&head[32..]);
            md5.update(&body);
            let good = md5.finalize().as_slice() == &head[16..32];
            if !good {
                // Un paquete con huecos: el que haya después puede empezar antes de lo que dice este.
                match next_magic(r, pos + 1) {
                    Some(p) => {
                        pos = p;
                        continue;
                    }
                    None => break,
                }
            }
            let i = at(&mut out);
            if kind == MAIN {
                if body.len() >= 8 {
                    out[i].block_size = u64::from_le_bytes(body[..8].try_into().unwrap_or_default());
                }
            } else if let Some(d) = described(&body) {
                if !out[i].files.iter().any(|f| f.raw == d.raw) {
                    out[i].files.push(d);
                }
            }
        }
        pos += size;
    }
    out
}

/// Cuerpo de un paquete FileDesc: identificador, MD5 entero, MD5 de los primeros 16 KB, tamaño y nombre.
fn described(body: &[u8]) -> Option<Described> {
    if body.len() < 57 {
        return None;
    }
    let hash16k = body[32..48].try_into().ok()?;
    let size = u64::from_le_bytes(body[48..56].try_into().ok()?);
    let name = &body[56..];
    let end = name.iter().position(|b| *b == 0).unwrap_or(name.len());
    let raw = String::from_utf8_lossy(&name[..end]).to_string();
    let last = raw.rsplit(['/', '\\']).next().unwrap_or("").trim();
    if last.is_empty() {
        return None;
    }
    Some(Described { name: util::sanitize_filename(last), raw: raw.clone(), hash16k, size })
}

/// MD5 de los primeros 16 KB de un archivo.
pub fn hash16k(path: &Path) -> Option<[u8; 16]> {
    let mut buf = Vec::with_capacity(16 * 1024);
    File::open(path).ok()?.take(16 * 1024).read_to_end(&mut buf).ok()?;
    Some(Md5::digest(&buf).into())
}

/// Los archivos PAR2 de una carpeta, por extensión o por contenido.
pub fn files_in(dir: &Path) -> Vec<PathBuf> {
    util::list_files(dir).into_iter().map(|(p, _)| p).filter(|p| has_extension(&util::file_name(p)) || has_magic(p)).collect()
}

/// Los juegos PAR2 que hay en una carpeta, por orden de nombre.
pub fn sets_in(dir: &Path) -> Vec<Set> {
    struct Part {
        path: PathBuf,
        size: u64,
        info: Info,
    }
    let mut parts: Vec<Part> = Vec::new();
    for path in files_in(dir) {
        let size = path.metadata().map(|m| m.len()).unwrap_or(0);
        parts.extend(read(&path).into_iter().map(|info| Part { path: path.clone(), size, info }));
    }
    let mut out: Vec<Set> = Vec::new();
    // El primero de cada juego es el que se le da a par2 como índice: mejor con la lista completa de
    // archivos, sin datos de recuperación y pequeño.
    parts.sort_by_key(|p| (p.info.files.is_empty(), p.info.block_size == 0, p.info.blocks > 0, p.size));
    for p in parts {
        let i = match out.iter().position(|s| s.id == p.info.set) {
            Some(i) => i,
            None => {
                out.push(Set { id: p.info.set, ..Default::default() });
                out.len() - 1
            }
        };
        let set = &mut out[i];
        for d in p.info.files {
            if !set.files.iter().any(|f| f.raw == d.raw) {
                set.files.push(d);
            }
        }
        set.par2.push(p.path);
    }
    out.sort_by_key(|s| s.label());
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn packet(set: SetId, kind: &[u8; 16], body: &[u8]) -> Vec<u8> {
        let mut body = body.to_vec();
        while !body.len().is_multiple_of(4) {
            body.push(0);
        }
        let mut rest = set.to_vec();
        rest.extend_from_slice(kind);
        rest.extend_from_slice(&body);
        let mut v = MAGIC.to_vec();
        v.extend_from_slice(&(HEADER + body.len() as u64).to_le_bytes());
        v.extend_from_slice(&Md5::digest(&rest));
        v.extend_from_slice(&rest);
        v
    }

    pub fn main(set: SetId, block: u64) -> Vec<u8> {
        let mut b = block.to_le_bytes().to_vec();
        b.extend_from_slice(&[0u8; 4]);
        packet(set, MAIN, &b)
    }

    pub fn desc(set: SetId, name: &str, content: &[u8]) -> Vec<u8> {
        let mut b = vec![0u8; 32];
        b.extend_from_slice(&Md5::digest(&content[..content.len().min(16384)]));
        b.extend_from_slice(&(content.len() as u64).to_le_bytes());
        b.extend_from_slice(name.as_bytes());
        packet(set, FILE_DESC, &b)
    }

    fn all(data: &[u8]) -> Vec<Info> {
        parse(&mut std::io::Cursor::new(data), data.len() as u64)
    }

    #[test]
    fn reads_packets_and_skips_what_is_damaged() {
        let (a, b) = ([1u8; 16], [2u8; 16]);
        let mut data = main(a, 4096);
        data.extend(desc(a, "Capítulo 1.mkv", b"uno"));
        data.extend(packet(a, RECOVERY, &[7u8; 400]));
        data.extend(b"basura entre paquetes");
        // Un hueco (artículo que falta) que se lleva por delante un paquete y medio.
        let mut hole = desc(a, "perdido.mkv", b"x");
        let half = hole.len() / 2;
        hole[half..].fill(0);
        data.extend(hole);
        data.extend(vec![0u8; 70_000]);
        data.extend(desc(b, "carpeta/Capítulo 2.mkv", b"dos"));
        data.extend(packet(b, RECOVERY, &[7u8; 400]));
        data.extend(packet(b, RECOVERY, &[7u8; 400]));
        let got = all(&data);
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].block_size, got[0].blocks), (4096, 1));
        assert_eq!(got[0].files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["Capítulo 1.mkv"]);
        assert_eq!((got[1].block_size, got[1].blocks), (0, 2));
        assert_eq!((got[1].files[0].raw.as_str(), got[1].files[0].name.as_str()), ("carpeta/Capítulo 2.mkv", "Capítulo 2.mkv"));
    }

    /// Longitudes imposibles: ni bucles sin fin ni lecturas fuera del archivo.
    #[test]
    fn a_crafted_length_ends() {
        let good = desc([3u8; 16], "bueno.mkv", b"x");
        for len in [0u64, 63, 64, 66, 1 << 20, u64::MAX, u64::MAX - 3, i64::MAX as u64 - 3, u64::MAX - 100] {
            let mut data = packet([3u8; 16], FILE_DESC, &[0u8; 80]);
            data[8..16].copy_from_slice(&len.to_le_bytes());
            data.extend(&good);
            let got = all(&data);
            assert_eq!(got.last().and_then(|i| i.files.last()).map(|f| f.name.as_str()), Some("bueno.mkv"), "longitud {}", len);
        }
        assert!(all(&vec![b'P'; 200_000]).is_empty());
        assert!(all(&MAGIC.repeat(20_000)).is_empty());
    }

    #[test]
    fn groups_files_by_set_whatever_they_are_called() {
        let dir = std::env::temp_dir().join(format!("nebula-par2-{}", util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = ([1u8; 16], [2u8; 16]);
        let index = |set, name: &str| [main(set, 4096), desc(set, name, b"x")].concat();
        let vol = |set, name: &str, n: usize| [index(set, name), packet(set, RECOVERY, &[9u8; 4100]).repeat(n)].concat();
        for (name, data) in [
            ("9f3.par2", vol(a, "S01E01.mkv", 1)),
            ("0c1.par2", index(a, "S01E01.mkv")),
            ("sinextension", vol(a, "S01E01.mkv", 4)),
            ("77e.par2", vol(b, "S01E02.mkv", 2)),
            ("otro.mkv", b"no es un par2".to_vec()),
            ("roto.par2", vec![0u8; 500]),
        ] {
            std::fs::write(dir.join(name), data).unwrap();
        }
        let sets = sets_in(&dir);
        let names = |s: &Set| s.par2.iter().map(|p| util::file_name(p)).collect::<Vec<_>>();
        assert_eq!(sets.len(), 2);
        assert_eq!((sets[0].id, names(&sets[0])), (a, vec!["0c1.par2".to_string(), "9f3.par2".into(), "sinextension".into()]));
        assert_eq!((sets[1].id, names(&sets[1])), (b, vec!["77e.par2".to_string()]));
        assert!(sets.iter().all(Set::usable));
        assert_eq!(files_in(&dir).len(), 5);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
