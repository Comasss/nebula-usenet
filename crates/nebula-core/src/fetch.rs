// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

use std::time::Duration;

pub struct Fetched {
    pub data: Vec<u8>,
    pub filename: Option<String>,
    /// true si el nombre viene de Content-Disposition (fiable)
    pub strong: bool,
}

fn describe(e: reqwest::Error) -> String {
    if e.is_timeout() {
        t!("fetch.timeout")
    } else if e.is_connect() {
        t!("fetch.connect")
    } else if e.is_redirect() {
        t!("fetch.redirects")
    } else if e.is_builder() {
        t!("fetch.badUrl")
    } else {
        // Sin la URL: puede contener la API key del indexador.
        t!("fetch.error", error = e.without_url())
    }
}

fn content_disposition_name(v: &str) -> Option<String> {
    // filename*=UTF-8''nombre.nzb tiene preferencia
    for part in v.split(';') {
        let p = part.trim();
        if let Some(rest) = p.strip_prefix("filename*=") {
            let rest = rest.trim_matches('"');
            let enc = rest.splitn(3, '\'').nth(2).unwrap_or(rest);
            return Some(percent_decode(enc));
        }
    }
    for part in v.split(';') {
        let p = part.trim();
        if let Some(rest) = p.strip_prefix("filename=") {
            return Some(rest.trim_matches('"').to_string());
        }
    }
    None
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Lo que puede ocupar un NZB que se baja.
const MAX_NZB: usize = 200 * 1024 * 1024;

/// Lee el cuerpo de una respuesta, o nada si pasa de `max` bytes ya descomprimidos: unos pocos KB comprimidos pueden
/// ser gigas.
pub async fn body(mut resp: reqwest::Response, max: usize) -> Result<Option<Vec<u8>>, reqwest::Error> {
    let mut out = Vec::new();
    while let Some(part) = resp.chunk().await? {
        if out.len() + part.len() > max {
            return Ok(None);
        }
        out.extend_from_slice(&part);
    }
    Ok(Some(out))
}

pub async fn fetch(url: &str) -> Result<Fetched, String> {
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(t!("fetch.scheme"));
    }
    let client = reqwest::Client::builder()
        .user_agent(concat!("Nebula/", env!("CARGO_PKG_VERSION"), " (Usenet downloader)"))
        .redirect(reqwest::redirect::Policy::limited(10))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(90))
        .build()
        .map_err(describe)?;
    let resp = client.get(url).send().await.map_err(describe)?;
    let status = resp.status();
    if !status.is_success() {
        return Err(match status.as_u16() {
            401 | 403 => t!("fetch.denied", status = status.as_u16()),
            404 | 410 => t!("fetch.notFound"),
            429 => t!("fetch.rateLimited"),
            500..=599 => t!("fetch.serverError", status = status.as_u16()),
            c => t!("fetch.httpError", status = c),
        });
    }
    if let Some(len) = resp.content_length() {
        if len > MAX_NZB as u64 {
            return Err(t!("fetch.tooLarge"));
        }
    }
    let cd = resp
        .headers()
        .get(reqwest::header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .and_then(content_disposition_name);
    let final_url = resp.url().clone();
    let data = body(resp, MAX_NZB).await.map_err(describe)?.ok_or_else(|| t!("fetch.tooLarge"))?;
    let (filename, strong) = match cd {
        Some(n) => (Some(n), true),
        None => (
            final_url
                .path_segments()
                .and_then(|mut s| s.next_back())
                .filter(|s| !s.is_empty())
                .map(percent_decode),
            false,
        ),
    };
    Ok(Fetched { data, filename, strong })
}

/// Explica por qué un contenido descargado no es un NZB.
pub fn explain_not_nzb(data: &[u8]) -> String {
    let head = String::from_utf8_lossy(&data[..data.len().min(8192)]).to_string();
    let lower = head.to_ascii_lowercase();
    if let Some(pos) = lower.find("<error") {
        let frag = &head[pos..];
        let attr = |name: &str| {
            let key = format!("{}=\"", name);
            frag.find(&key).and_then(|d| {
                let rest = &frag[d + key.len()..];
                rest.find('"').map(|end| rest[..end].to_string())
            })
        };
        let code = attr("code").unwrap_or_default();
        let desc = attr("description").unwrap_or_default();
        if code.is_empty() && desc.is_empty() {
            return t!("fetch.indexerError");
        }
        return crate::indexer::newznab_error(&code, &desc);
    }
    if lower.contains("<html") || lower.contains("<!doctype html") {
        return t!("fetch.html");
    }
    if lower.trim_start().starts_with('{') {
        return t!("fetch.json");
    }
    t!("fetch.invalid")
}

/// Guarda un NZB en `dir` con un nombre único a partir de `name`. Devuelve la ruta final.
pub fn save_nzb_file(data: &[u8], dir: &str, name: &str) -> Result<String, String> {
    let dir = std::path::PathBuf::from(dir.trim());
    if dir.as_os_str().is_empty() {
        return Err(t!("fetch.noSaveDir"));
    }
    std::fs::create_dir_all(&dir).map_err(|e| t!("err.createDir", path = dir.display(), error = e))?;
    let base = name.trim().trim_end_matches(".gz").trim_end_matches(".nzb").trim_end_matches(".NZB");
    let base = crate::util::sanitize_filename(if base.is_empty() { "descarga" } else { base });
    let mut path = dir.join(format!("{}.nzb", base));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{} ({}).nzb", base, n));
        n += 1;
    }
    std::fs::write(&path, data).map_err(|e| t!("err.saveNzb", error = e))?;
    crate::linfo!("{}", t!("log.nzbSaved", path = path.display()));
    Ok(path.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Una respuesta comprimida se mide por lo que ocupa al abrirla.
    #[tokio::test]
    async fn a_body_has_a_limit() {
        use std::io::Write;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&vec![0u8; 5_000_000]).unwrap();
        let gz = gz.finish().unwrap();
        assert!(gz.len() < 10_000);
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let _ = s.read(&mut [0u8; 4096]).await;
                let head = format!("HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", gz.len());
                s.write_all(head.as_bytes()).await.unwrap();
                s.write_all(&gz).await.unwrap();
            }
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for (max, fits) in [(4_999_999, false), (5_000_000, true)] {
            let resp = client.get(&url).send().await.unwrap();
            assert_eq!(body(resp, max).await.unwrap().map(|b| b.len()), fits.then_some(5_000_000));
        }
    }
    #[test]
    fn cd() {
        assert_eq!(content_disposition_name("attachment; filename=\"My.Release.nzb\"").as_deref(), Some("My.Release.nzb"));
        assert_eq!(content_disposition_name("attachment; filename*=UTF-8''Caf%C3%A9.nzb").as_deref(), Some("Café.nzb"));
    }
}
