// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Desofuscación: muchos releases llegan con nombres aleatorios ("a8f3c1….mkv" o sin extensión).
//! 1) Con el `.par2`: cada archivo descrito allí lleva su nombre real y el MD5 de sus primeros
//!    16 KB; los archivos que coinciden recuperan ese nombre.
//! 2) Al terminar: si el archivo principal sigue con un nombre aleatorio, toma el del trabajo.
use crate::par2::{self, Described};
use crate::util;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Renombra los archivos de `dir` con los nombres que traen sus PAR2. Devuelve los cambios (de, a).
pub fn rename_from_par2(dir: &Path) -> Vec<(String, String)> {
    let described: Vec<Described> = par2::sets_in(dir).into_iter().flat_map(|s| s.files).collect();
    if described.is_empty() {
        return Vec::new();
    }
    let files = util::list_files(dir);
    let known: HashSet<&str> = described.iter().map(|d| d.name.as_str()).collect();
    let present: HashSet<String> = files.iter().map(|(p, _)| util::file_name(p)).collect();
    let mut wanted: HashMap<([u8; 16], u64), Vec<&Described>> = HashMap::new();
    for d in described.iter().filter(|d| !present.contains(&d.name)) {
        wanted.entry((d.hash16k, d.size)).or_default().push(d);
    }
    let sizes: HashSet<u64> = wanted.keys().map(|(_, s)| *s).collect();
    let mut renamed = Vec::new();
    for (p, size) in &files {
        let name = util::file_name(p);
        if par2::has_extension(&name) || known.contains(name.as_str()) || !sizes.contains(size) {
            continue;
        }
        let Some(h) = par2::hash16k(p) else { continue };
        let Some(d) = wanted.get_mut(&(h, *size)).and_then(|v| (!v.is_empty()).then(|| v.remove(0))) else { continue };
        let to = dir.join(&d.name);
        if !util::exists(&to) && std::fs::rename(p, &to).is_ok() {
            crate::linfo!("{}", t!("log.pp.deobfuscated", from = name, to = d.name));
            renamed.push((name, d.name.clone()));
        }
    }
    renamed
}

/// ¿Parece un nombre aleatorio? (sin contar la extensión).
pub fn is_random_name(name: &str) -> bool {
    if util::looks_obfuscated(name) {
        return true;
    }
    let stem = match name.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s,
        _ => name,
    };
    if stem.len() < 16 || stem.chars().any(|c| matches!(c, ' ' | '.' | '_' | '-' | '(' | '[')) {
        return false;
    }
    let hex = stem.chars().all(|c| c.is_ascii_hexdigit());
    let mixed = stem.chars().any(|c| c.is_ascii_digit()) && stem.chars().any(|c| c.is_ascii_uppercase()) && stem.chars().any(|c| c.is_ascii_lowercase());
    hex || mixed
}

/// Si el archivo principal de los nuevos (`files`) tiene nombre aleatorio, le pone `job_name`
/// (y lo mismo a sus acompañantes con el mismo nombre: subtítulos, .nfo…). Devuelve el nuevo nombre.
pub fn rename_main(files: &[(PathBuf, u64)], job_name: &str) -> Option<String> {
    let mut sorted: Vec<&(PathBuf, u64)> = files.iter().filter(|(p, _)| !par2::has_extension(&util::file_name(p))).collect();
    sorted.sort_by_key(|(_, size)| std::cmp::Reverse(*size));
    let (main, size) = sorted.first()?;
    // Varios archivos parecidos (una temporada): no se sabe cuál es cuál.
    if sorted.get(1).is_some_and(|(_, s2)| *s2 * 2 > *size) {
        return None;
    }
    let name = util::file_name(main);
    if !is_random_name(&name) {
        return None;
    }
    let stem_of = |n: &str| n.rsplit_once('.').map(|(s, _)| s.to_string()).unwrap_or_else(|| n.to_string());
    let old_stem = stem_of(&name);
    let new_stem = util::sanitize_filename(job_name.trim());
    if new_stem.is_empty() {
        return None;
    }
    let mut result = None;
    for (p, _) in &sorted {
        let n = util::file_name(p);
        if stem_of(&n) != old_stem || p.parent() != main.parent() {
            continue;
        }
        let ext = n.rsplit_once('.').map(|(_, e)| format!(".{}", e)).unwrap_or_default();
        let to = p.with_file_name(format!("{}{}", new_stem, ext));
        if !util::exists(&to) && std::fs::rename(p, &to).is_ok() {
            crate::linfo!("{}", t!("log.pp.deobfuscated", from = n, to = util::file_name(&to)));
            if p == main {
                result = Some(util::file_name(&to));
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::par2::tests::{desc, main};

    #[test]
    fn renames_from_par2() {
        let dir = std::env::temp_dir().join(format!("nebula-deob-{}", util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let movie: Vec<u8> = (0..40000u32).map(|i| (i * 7 % 251) as u8).collect();
        let nfo = b"hello".to_vec();
        let set = [1u8; 16];
        let mut par2 = main(set, 4096);
        par2.extend(desc(set, "Real.Movie.2020.mkv", &movie));
        par2.extend(b"junk");
        par2.extend(desc(set, "Real.Movie.2020.nfo", &nfo));
        std::fs::write(dir.join("a8f3c1d2e4b5a6978877.par2"), &par2).unwrap();
        std::fs::write(dir.join("a8f3c1d2e4b5a6978877"), &movie).unwrap();
        std::fs::write(dir.join("zz.bin"), &nfo).unwrap();
        std::fs::write(dir.join("other.txt"), b"other").unwrap();
        // Otro juego en la misma descarga: antes solo se miraba uno.
        let second = [2u8; 16];
        std::fs::write(dir.join("b1.par2"), [main(second, 4096), desc(second, "Real.Movie.2021.mkv", b"dos")].concat()).unwrap();
        std::fs::write(dir.join("b2"), b"dos").unwrap();
        let mut done = rename_from_par2(&dir);
        done.sort();
        let want = [("a8f3c1d2e4b5a6978877", "Real.Movie.2020.mkv"), ("b2", "Real.Movie.2021.mkv"), ("zz.bin", "Real.Movie.2020.nfo")];
        assert_eq!(done, want.map(|(a, b)| (a.to_string(), b.to_string())));
        for (_, to) in &done {
            assert!(dir.join(to).exists());
        }
        assert!(dir.join("other.txt").exists());
        assert!(rename_from_par2(&dir).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn random_names() {
        assert!(is_random_name("6a9d9cde8057274c68ee918fa1f8dbbf.mkv"));
        assert!(is_random_name("Xk3mQ9pLz7Rt2Wv8Ny.mkv"));
        assert!(is_random_name("abc"));
        assert!(!is_random_name("Some.Show.S01E01.1080p.mkv"));
        assert!(!is_random_name("Movie (2020).mkv"));
        assert!(!is_random_name("BigBuckBunny.mkv"));
    }

    #[test]
    fn renames_main() {
        let dir = std::env::temp_dir().join(format!("nebula-deob-{}", util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Xk3mQ9pLz7Rt2Wv8Ny.mkv"), vec![0u8; 5000]).unwrap();
        std::fs::write(dir.join("Xk3mQ9pLz7Rt2Wv8Ny.srt"), vec![0u8; 50]).unwrap();
        std::fs::write(dir.join("sample.mkv"), vec![0u8; 500]).unwrap();
        let files = util::tree_files(&dir);
        assert_eq!(rename_main(&files, "My Movie (2020)").as_deref(), Some("My Movie (2020).mkv"));
        assert!(dir.join("My Movie (2020).srt").exists());
        assert!(dir.join("sample.mkv").exists());
        // Dos archivos grandes parecidos: no se toca nada.
        std::fs::write(dir.join("Ab3mQ9pLz7Rt2Wv8Ny.mkv"), vec![0u8; 4000]).unwrap();
        assert_eq!(rename_main(&util::tree_files(&dir), "X"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
