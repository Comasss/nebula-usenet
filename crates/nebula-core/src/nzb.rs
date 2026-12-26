// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

use regex::Regex;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::LazyLock;

#[derive(Debug, Clone)]
pub struct NzbSegment {
    pub number: u32,
    pub bytes: u64,
    pub message_id: String,
}

#[derive(Debug, Clone)]
pub struct NzbFile {
    pub filename: String,
    pub date: u64,
    pub groups: Vec<String>,
    pub segments: Vec<NzbSegment>,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Nzb {
    pub title: Option<String>,
    pub password: Option<String>,
    pub category: Option<String>,
    pub files: Vec<NzbFile>,
}

static RE_VOL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.vol\d+[+-](\d+)\.par2$").unwrap());
static RE_QUOTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""([^"]+)""#).unwrap());
static RE_FNAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([^\s\[\]\(\)<>]+\.[A-Za-z0-9]{2,5}(?:\.\d{3})?)(?:\s|$|\))").unwrap());

impl NzbFile {
    pub fn is_par2(&self) -> bool {
        self.filename.to_ascii_lowercase().ends_with(".par2")
    }
    /// Número de bloques de recuperación si es un volumen PAR2 (name.vol07+08.par2).
    pub fn vol_blocks(&self) -> Option<u32> {
        RE_VOL.captures(&self.filename).and_then(|c| c[1].parse().ok())
    }
    /// ¿Es un volumen de recuperación? Además de los `name.volNN+MM.par2`, cuenta como volumen
    /// cualquier `.par2` grande: los NZB ofuscados nombran los volúmenes como `hash.par2`, y el
    /// índice (solo sumas de control) casi nunca pasa de unos cientos de KB.
    pub fn is_recovery_vol(&self) -> bool {
        self.is_par2() && (self.vol_blocks().is_some() || self.bytes > PAR2_INDEX_MAX)
    }
}

/// Tamaño máximo que se espera de un PAR2 índice; por encima se trata como volumen.
pub const PAR2_INDEX_MAX: u64 = 2 * 1024 * 1024;

pub fn vol_blocks_of(name: &str) -> Option<u32> {
    RE_VOL.captures(name).and_then(|c| c[1].parse().ok())
}

/// Lo que comparten los nombres de un juego PAR2: `Serie.S01E01.vol07+08.par2` y
/// `Serie.S01E01.par2` dan `serie.s01e01`.
pub fn par2_base(name: &str) -> String {
    let end = RE_VOL.find(name).map(|m| m.start()).unwrap_or_else(|| {
        let ext = name.len().saturating_sub(5);
        if name.is_char_boundary(ext) && name[ext..].eq_ignore_ascii_case(".par2") { ext } else { name.len() }
    });
    name[..end].to_lowercase()
}

/// Obtiene el nombre de archivo a partir del "subject" de Usenet.
pub fn filename_from_subject(subject: &str) -> String {
    if let Some(c) = RE_QUOTED.captures(subject) {
        let s = c[1].trim();
        if !s.is_empty() {
            return crate::util::sanitize_filename(s);
        }
    }
    // Quitar el sufijo "yEnc (1/50)" y buscar algo con pinta de nombre de archivo
    let cut = subject.find("yEnc").map(|i| &subject[..i]).unwrap_or(subject);
    if let Some(m) = RE_FNAME.captures_iter(cut).last() {
        return crate::util::sanitize_filename(&m[1]);
    }
    crate::util::sanitize_filename(cut.trim())
}

fn decode_text(data: &[u8]) -> String {
    let data = data.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(data);
    match std::str::from_utf8(data) {
        Ok(s) => s.to_string(),
        // Latin-1 como alternativa
        Err(_) => data.iter().map(|&b| b as char).collect(),
    }
}

/// Huella de un NZB: los primeros artículos de cada archivo, ordenados. Dos NZB del mismo
/// release (aunque vengan de indexadores distintos o con otro nombre) dan la misma.
pub fn fingerprint(nzb: &Nzb) -> String {
    use sha2::{Digest, Sha256};
    let mut ids: Vec<&str> = nzb.files.iter().filter_map(|f| f.segments.first().map(|s| s.message_id.as_str())).collect();
    if ids.is_empty() {
        return String::new();
    }
    ids.sort_unstable();
    let h = Sha256::digest(ids.join("\n").as_bytes());
    h.iter().take(12).map(|b| format!("{:02x}", b)).collect()
}

/// Lo que puede ocupar un NZB descomprimido. El de una subida de varios TB no llega a 200 MB, y sin
/// límite uno hecho a propósito, de pocos KB, llenaría la memoria.
const MAX_NZB: u64 = 512 * 1024 * 1024;

pub fn maybe_gunzip(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() > 2 && data[0] == 0x1f && data[1] == 0x8b {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(data)
            .take(MAX_NZB + 1)
            .read_to_end(&mut out)
            .map_err(|e| t!("nzb.gzCorrupt", error = e))?;
        if out.len() as u64 > MAX_NZB {
            return Err(t!("nzb.tooBig"));
        }
        Ok(out)
    } else {
        Ok(data.to_vec())
    }
}

pub fn looks_like_nzb(data: &[u8]) -> bool {
    let head = &data[..data.len().min(4096)];
    let s = String::from_utf8_lossy(head).to_ascii_lowercase();
    s.contains("<nzb")
}

/// Identificador de un artículo, listo para una orden NNTP. Un NZB puede traer cualquier cosa dentro
/// de `<segment>`: con un salto de línea, lo que siguiera sería otra orden para el servidor.
fn message_id(text: &str) -> String {
    text.chars().filter(|c| !c.is_control() && !c.is_whitespace() && !matches!(c, '<' | '>')).take(MAX_ID).collect()
}

/// Lo que admite el protocolo (RFC 3977, 3.6), con los `<>`.
const MAX_ID: usize = 248;

/// Lo que puede decir que ocupa un artículo. Los de verdad no llegan a 1 MB; con un número absurdo, la suma
/// de todos daría la vuelta y el tamaño de la descarga no tendría sentido.
const MAX_SEGMENT: u64 = u32::MAX as u64;

/// Un XML puede definir entidades y repetirlas: pocos KB que al leerlos son gigas. Ni los NZB ni los feeds las necesitan,
/// así que se quita la declaración que las trae. Nada si no se puede.
pub fn plain_xml(text: &str) -> Option<Cow<'_, str>> {
    let Some(start) = text.find("<!DOCTYPE").filter(|_| text.contains("<!ENTITY")) else { return Some(Cow::Borrowed(text)) };
    // El final de la declaración, sin contar lo que va entre comillas.
    let (mut quote, mut inside, mut end) = (None, false, None);
    for (i, b) in text.bytes().enumerate().skip(start) {
        match (quote, b) {
            (Some(q), _) if q == b => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(b),
            (None, b'[') => inside = true,
            (None, b']') => inside = false,
            (None, b'>') if !inside => {
                end = Some(i + 1);
                break;
            }
            _ => {}
        }
    }
    let clean = format!("{}{}", &text[..start], &text[end?..]);
    // Si queda otra, está escrito para engañar.
    (!clean.contains("<!DOCTYPE")).then_some(Cow::Owned(clean))
}

pub fn parse(raw: &[u8]) -> Result<Nzb, String> {
    let data = maybe_gunzip(raw)?;
    let text = decode_text(&data);
    drop(data);
    let text = plain_xml(&text).ok_or_else(|| t!("nzb.invalidXml", error = "<!ENTITY>"))?;
    // Un artículo necesita unos 60 bytes para tres nodos. Uno lleno de etiquetas vacías ocuparía mucho más en memoria.
    let nodes_limit = (text.len() / 10).clamp(1_000_000, u32::MAX as usize) as u32;
    let opts = roxmltree::ParsingOptions { allow_dtd: true, nodes_limit, ..Default::default() };
    let doc = roxmltree::Document::parse_with_options(&text, opts)
        .map_err(|e| t!("nzb.invalidXml", error = e))?;
    let root = doc.root_element();
    if !root.tag_name().name().eq_ignore_ascii_case("nzb") {
        return Err(t!("nzb.notNzb"));
    }
    let mut nzb = Nzb::default();
    for node in root.children().filter(|n| n.is_element()) {
        match node.tag_name().name() {
            "head" => {
                for meta in node.children().filter(|n| n.tag_name().name() == "meta") {
                    let kind = meta.attribute("type").unwrap_or("").to_ascii_lowercase();
                    let value = meta.text().unwrap_or("").trim().to_string();
                    if value.is_empty() {
                        continue;
                    }
                    match kind.as_str() {
                        "title" | "name" => nzb.title = Some(value),
                        "password" => nzb.password = Some(value),
                        "category" => nzb.category = Some(value),
                        _ => {}
                    }
                }
            }
            "file" => {
                let subject = node.attribute("subject").unwrap_or("").to_string();
                let date = node.attribute("date").and_then(|d| d.parse().ok()).unwrap_or(0);
                let mut groups = Vec::new();
                let mut segments = Vec::new();
                for child in node.children().filter(|n| n.is_element()) {
                    match child.tag_name().name() {
                        "groups" => {
                            for g in child.children().filter(|n| n.is_element()) {
                                if let Some(t) = g.text() {
                                    groups.push(t.trim().to_string());
                                }
                            }
                        }
                        "segments" => {
                            for s in child.children().filter(|n| n.is_element()) {
                                let id = message_id(s.text().unwrap_or(""));
                                if id.is_empty() {
                                    continue;
                                }
                                segments.push(NzbSegment {
                                    number: s.attribute("number").and_then(|n| n.parse().ok()).unwrap_or(0),
                                    bytes: s.attribute("bytes").and_then(|n| n.parse::<u64>().ok()).unwrap_or(0).min(MAX_SEGMENT),
                                    message_id: id,
                                });
                            }
                        }
                        _ => {}
                    }
                }
                if segments.is_empty() {
                    continue;
                }
                segments.sort_by_key(|s| s.number);
                segments.dedup_by_key(|s| s.number);
                let bytes = segments.iter().map(|s| s.bytes).sum();
                nzb.files.push(NzbFile {
                    filename: filename_from_subject(&subject),
                    date,
                    groups,
                    segments,
                    bytes,
                });
            }
            _ => {}
        }
    }
    if nzb.files.is_empty() {
        return Err(t!("nzb.empty"));
    }
    // Nombres únicos. Se apunta por qué número va cada uno: los hay con miles de archivos que se llaman igual.
    let mut seen = HashSet::new();
    let mut next: HashMap<String, u32> = HashMap::new();
    for f in &mut nzb.files {
        let mut name = f.filename.clone();
        while !seen.insert(name.to_ascii_lowercase()) {
            let n = next.entry(f.filename.to_ascii_lowercase()).or_insert(2);
            name = format!("{} ({})", f.filename, n);
            *n += 1;
        }
        f.filename = name;
    }
    // Orden: par2 principal primero, después datos por nombre, volúmenes par2 al final
    nzb.files.sort_by(|a, b| {
        let class = |f: &NzbFile| {
            if f.is_recovery_vol() {
                2
            } else if f.is_par2() {
                0
            } else {
                1
            }
        };
        class(a).cmp(&class(b)).then_with(|| a.filename.to_ascii_lowercase().cmp(&b.filename.to_ascii_lowercase()))
    });
    Ok(nzb)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subject_names() {
        assert_eq!(filename_from_subject(r#"[1/5] - "movie.part01.rar" yEnc (1/100)"#), "movie.part01.rar");
        assert_eq!(filename_from_subject("Some.Release.Name.mkv yEnc (1/20)"), "Some.Release.Name.mkv");
        assert_eq!(filename_from_subject("abc [01/10] - file.r00 yEnc (3/40)"), "file.r00");
    }

    #[test]
    fn parse_basic() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE nzb PUBLIC "-//newzBin//DTD NZB 1.1//EN" "http://www.newzbin.com/DTD/nzb/nzb-1.1.dtd">
<nzb xmlns="http://www.newzbin.com/DTD/2003/nzb">
 <head><meta type="title">Mi Descarga</meta><meta type="password">secreto</meta></head>
 <file poster="a@b" date="1700000000" subject="&quot;test.rar&quot; yEnc (1/2)">
  <groups><group>alt.binaries.test</group></groups>
  <segments>
   <segment bytes="100" number="2">b@x</segment>
   <segment bytes="200" number="1">&lt;a@x&gt;</segment>
  </segments>
 </file>
 <file poster="a@b" date="1700000000" subject="&quot;test.par2&quot; yEnc (1/1)">
  <groups><group>alt.binaries.test</group></groups>
  <segments><segment bytes="50" number="1">c@x</segment></segments>
 </file>
</nzb>"#;
        let n = parse(xml.as_bytes()).unwrap();
        assert_eq!(n.title.as_deref(), Some("Mi Descarga"));
        assert_eq!(n.password.as_deref(), Some("secreto"));
        assert_eq!(n.files.len(), 2);
        assert_eq!(n.files[0].filename, "test.par2");
        assert_eq!(n.files[1].segments[0].message_id, "a@x");
        assert_eq!(n.files[1].bytes, 300);
        // Un identificador con saltos de línea no cuela otra orden al servidor.
        let n = parse(xml.replace("b@x", "\n b@x&gt;&#13;&#10;QUIT\t").as_bytes()).unwrap();
        assert_eq!(n.files[1].segments[1].message_id, "b@xQUIT");
        assert_eq!(message_id(&"a".repeat(600)).len(), 248);
        assert_eq!(message_id("< señal@x >"), "señal@x");
    }

    #[test]
    fn obfuscated_par2_volumes_go_last() {
        let file = |name: &str, bytes: u64| NzbFile {
            filename: name.into(),
            date: 0,
            groups: vec![],
            segments: vec![],
            bytes,
        };
        let idx = file("a6a50c.par2", 5_000);
        let vol = file("af0627.par2", 118_000_000);
        let named = file("x.vol07+08.par2", 4_000);
        let data = file("movie.mkv", 3_000_000_000);
        assert!(!idx.is_recovery_vol());
        assert!(vol.is_recovery_vol());
        assert!(named.is_recovery_vol());
        assert!(!data.is_recovery_vol());
    }

    #[test]
    fn par2_names_of_the_same_set() {
        for n in ["Serie.S01E01.par2", "Serie.S01E01.vol07+08.par2", "serie.s01e01.VOL000-01.PAR2"] {
            assert_eq!(par2_base(n), "serie.s01e01");
        }
        assert_eq!(par2_base("Canción.par2"), "canción");
        assert_eq!(par2_base("ñ"), "ñ");
        assert_ne!(par2_base("a.vol0+1.par2"), par2_base("b.par2"));
    }

    /// Unas entidades que se repiten llenarían la memoria con un NZB de pocos KB.
    #[test]
    fn entities_are_not_expanded() {
        let nzb = |doctype: &str, title: &str| {
            format!(
                r#"<?xml version="1.0"?>{}<nzb><head><meta type="title">{}</meta></head><file subject="a.rar"><segments><segment bytes="1" number="1">a@x</segment></segments></file></nzb>"#,
                doctype, title
            )
        };
        let bomb = nzb(&format!(r#"<!DOCTYPE nzb PUBLIC "a[" "b" [ <!ENTITY a "{}]>"> ]>"#, "x".repeat(100_000)), &"&a;".repeat(100_000));
        assert!(parse(bomb.as_bytes()).is_err());
        // Sin usarlas, se lee igual.
        assert_eq!(parse(nzb(r#"<!DOCTYPE nzb [ <!ENTITY a "x"> ]>"#, "Hola").as_bytes()).unwrap().title.as_deref(), Some("Hola"));
        // Una declaración partida no cuela otra.
        assert!(plain_xml(r#"<!DOCTYPE a [ <!-- " --> <!ENTITY a "x"> ]><!DOCTYPE b [ <!ENTITY b "y"> ]><a/>"#).is_none());
        assert!(plain_xml("<!DOCTYPE a [ <!ENTITY").is_none());
        // Que lo mencione un título no cambia nada.
        let normal = nzb(r#"<!DOCTYPE nzb PUBLIC "a" "b">"#, "x").replace("a.rar", "<![CDATA[<!ENTITY]]>");
        assert!(matches!(plain_xml(&nzb("", "<!ENTITY")), Some(Cow::Borrowed(_))));
        assert!(plain_xml(&normal).is_some_and(|t| t.contains("<nzb>")));
    }

    /// Con un tamaño absurdo la suma no da la vuelta, y miles de archivos que se llaman igual se leen en un momento.
    #[test]
    fn absurd_files() {
        let file = |bytes: u64, n: u32| {
            format!(r#"<file subject="&quot;a.rar&quot;"><segments><segment bytes="{bytes}" number="1">{n}a@x</segment><segment bytes="{bytes}" number="2">{n}b@x</segment></segments></file>"#)
        };
        let n = parse(format!("<nzb>{}</nzb>", file(u64::MAX, 1)).as_bytes()).unwrap();
        assert_eq!(n.files[0].bytes, 2 * MAX_SEGMENT);
        let many: String = (0..20_000).map(|i| file(1, i)).collect();
        let start = std::time::Instant::now();
        let n = parse(format!("<nzb>{many}</nzb>").as_bytes()).unwrap();
        assert!(start.elapsed().as_secs() < 30, "{:?}", start.elapsed());
        let names: HashSet<&str> = n.files.iter().map(|f| f.filename.as_str()).collect();
        assert!(names.len() == 20_000 && names.contains("a.rar") && names.contains("a.rar (2)") && names.contains("a.rar (20000)"));
    }

    /// Miles de etiquetas una dentro de otra agotaban la pila y cerraban el proceso.
    #[test]
    fn a_deeply_nested_nzb_is_an_error() {
        for tag in ["segments", "head"] {
            let xml = format!("<nzb>{}{}</nzb>", format!("<{}>", tag).repeat(200_000), format!("</{}>", tag).repeat(200_000));
            assert!(parse(xml.as_bytes()).is_err());
        }
    }
}
