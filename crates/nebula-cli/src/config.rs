// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! A qué Nebula se conecta la CLI y con qué clave.
//!
//! Por orden: `--url`/`--api-key` (o NEBULA_URL/NEBULA_API_KEY), `cli.toml` en la carpeta de
//! configuración (`~/.config/nebula/cli.toml`, `%APPDATA%\nebula\cli.toml` en Windows) y, si
//! falta la clave, la de administración del nebula-server de esta misma máquina (o de este
//! contenedor), que está en su `auth.json`.
use crate::client::Client;
use crate::{Cli, Fail, Res};
use nebula_core::config::{AppPaths, Settings};
use serde::Deserialize;
use std::path::PathBuf;

pub const DEFAULT_PORT: u16 = 5080;

#[derive(Deserialize, Default, Debug)]
#[serde(default, rename_all = "snake_case")]
pub struct FileConfig {
    pub url: Option<String>,
    pub api_key: Option<String>,
}

pub fn file_path() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("nebula").join("cli.toml")
}

fn read_file() -> Res<FileConfig> {
    let path = file_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).map_err(|e| Fail::new(t!("cli.badConfig", path = path.display(), error = e))),
        Err(_) => Ok(FileConfig::default()),
    }
}

/// Carpetas de datos donde puede estar un nebula-server local (como las elige el propio servidor).
fn server_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(d) = std::env::var_os("NEBULA_DATA_DIR") {
        v.push(PathBuf::from(d));
    }
    v.push(PathBuf::from("/config"));
    if let Some(c) = dirs::config_dir() {
        v.push(c.join(if cfg!(windows) { "Nebula Server" } else { "nebula" }));
    }
    v
}

/// La clave de administración de un nebula-server local, si hay uno y su `auth.json` se puede leer
/// (es solo del usuario que corre el servidor).
fn local_key(dirs: &[PathBuf]) -> Option<String> {
    #[derive(Deserialize, Default)]
    #[serde(default, rename_all = "camelCase")]
    struct Auth {
        admin_key: String,
    }
    let key = |d: &PathBuf| nebula_core::store::peek::<Auth>(&d.join("auth.json")).map(|a| a.admin_key).filter(|k| !k.is_empty());
    dirs.iter().find_map(key)
}

/// Para leer las contraseñas de la app de escritorio sin cambiar nada suyo. La clave con la que las cifra está en el
/// llavero del sistema (keychain.rs): se pide a las herramientas de cada sistema, para no llevar sus bibliotecas en un
/// binario estático.
pub fn borrow_passwords() {
    nebula_core::secrets::read_only();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    system_keychain();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn system_keychain() {
    use base64::Engine as _;
    struct SystemKeychain;
    impl nebula_core::secrets::KeyStore for SystemKeychain {
        fn get(&self) -> Result<Option<Vec<u8>>, String> {
            #[cfg(target_os = "macos")]
            let (cmd, args) = ("security", ["find-generic-password", "-s", "Nebula", "-a", "secret-key", "-w"]);
            #[cfg(target_os = "linux")]
            let (cmd, args) = ("secret-tool", ["lookup", "service", "Nebula", "username", "secret-key"]);
            let out = std::process::Command::new(cmd).args(args).output().map_err(|e| format!("{cmd}: {e}"))?;
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if text.is_empty() {
                // No está (o no se deja leer: entonces lo dirá la falta de contraseñas).
                return Ok(None);
            }
            base64::engine::general_purpose::STANDARD.decode(text).map(Some).map_err(|e| e.to_string())
        }
        fn set(&self, _key: &[u8]) -> bool {
            false
        }
    }
    if std::env::var_os("NEBULA_DATA_DIR").is_none() {
        nebula_core::secrets::set_key_store(Box::new(SystemKeychain));
    }
}

/// Ajustes de un Nebula local, si hay uno y se pueden leer (la clave de cifrado es del usuario
/// que corre el servidor).
pub fn local_settings(dirs: &[PathBuf]) -> Option<Settings> {
    let dir = dirs.iter().find(|d| d.join("config.json").is_file())?;
    // Sin crear nada: AppPaths::with crea subcarpetas, así que solo se usa si ya es una carpeta de Nebula.
    let paths = AppPaths::with(dir.clone(), dir.join("tools"));
    Settings::peek(&paths)
}

fn normalize(url: &str) -> String {
    let u = url.trim().trim_end_matches('/');
    if u.starts_with("http://") || u.starts_with("https://") {
        u.to_string()
    } else {
        format!("http://{}", u)
    }
}

/// El cliente para los comandos que hablan con el servidor.
pub fn connect(cli: &Cli) -> Res<Client> {
    let file = read_file()?;
    let port = std::env::var("NEBULA_PORT").ok().and_then(|p| p.parse::<u16>().ok()).unwrap_or(DEFAULT_PORT);
    let url = cli.url.clone().or(file.url).map(|u| normalize(&u)).unwrap_or_else(|| format!("http://localhost:{}", port));
    let key = match cli.api_key.clone().or(file.api_key).filter(|k| !k.trim().is_empty()) {
        Some(k) => k,
        None => local_key(&server_dirs()).ok_or_else(|| Fail::new(t!("cli.noKey", path = file_path().display())))?,
    };
    Ok(Client::new(&url, key.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_file() {
        assert_eq!(normalize("nas:5080/"), "http://nas:5080");
        assert_eq!(normalize("https://nebula.example.com/"), "https://nebula.example.com");
        let f: FileConfig = toml::from_str("url = \"http://nas:5080\"\napi_key = \"abc\"\n").unwrap();
        assert_eq!(f.url.as_deref(), Some("http://nas:5080"));
        assert_eq!(f.api_key.as_deref(), Some("abc"));
    }

    #[test]
    fn the_local_key_is_the_admin_one() {
        let dir = std::env::temp_dir().join(format!("nebula-cli-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), r#"{"apiKey":"la-de-sonarr"}"#).unwrap();
        let dirs = [dir.join("no-existe"), dir.clone()];
        assert_eq!(local_key(&dirs), None);
        std::fs::write(dir.join("auth.json"), r#"{"username":"admin","adminKey":"la-buena"}"#).unwrap();
        assert_eq!(local_key(&dirs).as_deref(), Some("la-buena"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
