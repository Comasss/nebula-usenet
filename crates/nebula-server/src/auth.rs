// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Acceso a la interfaz web: un usuario con contraseña, creado en el primer arranque.
//!
//! `auth.json` (en la carpeta de datos, 600) guarda el usuario, el hash argon2 de la contraseña, la
//! clave con la que se firman las cookies de sesión y la clave de administración. La cookie lleva el
//! usuario y su caducidad firmados con HMAC-SHA256, así que sobrevive a los reinicios sin guardar
//! sesiones; cambiar la contraseña cambia la clave y cierra todas las sesiones.
//!
//! La clave de administración es la de la CLI y los scripts: con ella se puede todo, como desde la
//! interfaz. La API key de los ajustes, la que se copia en Sonarr y Radarr, solo sirve para las APIs
//! Newznab y SABnzbd.
//!
//! Si `auth.json` no se puede leer, el servidor no arranca: tratarlo como un primer arranque dejaría
//! crear el usuario a cualquiera de la red.
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use nebula_core::store;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::path::{Path, PathBuf};

pub const COOKIE: &str = "nebula_session";
/// Duración de una sesión: 30 días.
pub const SESSION_SECS: u64 = 30 * 24 * 3600;
pub const MIN_PASSWORD: usize = 8;

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default, rename_all = "camelCase")]
struct Stored {
    username: String,
    password_hash: String,
    cookie_secret: String,
    admin_key: String,
}

pub struct Auth {
    path: PathBuf,
    stored: RwLock<Stored>,
}

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
}

fn now() -> u64 {
    nebula_core::util::now_secs()
}

fn random_secret() -> String {
    let mut v = uuid::Uuid::new_v4().as_bytes().to_vec();
    v.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    b64().encode(v)
}

fn salt() -> SaltString {
    SaltString::encode_b64(uuid::Uuid::new_v4().as_bytes()).expect("salt")
}

/// Dónde se guarda.
pub fn file(data_dir: &Path) -> PathBuf {
    data_dir.join("auth.json")
}

fn new_key() -> String {
    format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}

/// Compara sin que el tiempo diga cuánto se ha acertado.
pub fn same_key(given: &str, key: &str) -> bool {
    !key.is_empty() && given.len() == key.len() && given.bytes().zip(key.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0
}

impl Auth {
    pub fn load(data_dir: &Path) -> Result<Self, String> {
        let path = file(data_dir);
        let stored = match store::read_backed::<Stored>(&path) {
            store::Stored::Ok(s) => s,
            store::Stored::Missing => Stored::default(),
            store::Stored::Restored(s, d) => {
                store::notice(store::restored_message(&d));
                s
            }
            store::Stored::Unreadable(d) => return Err(t!("server.authDamaged", path = path.display(), error = d.error)),
        };
        let auth = Auth { path, stored: RwLock::new(stored) };
        // Desde el primer arranque hay clave de administración, para la CLI (`nebula status` dentro
        // del contenedor), aunque todavía no haya usuario.
        if auth.admin_key().is_empty() {
            auth.renew_admin_key()?;
        }
        Ok(auth)
    }

    pub fn admin_key(&self) -> String {
        self.stored.read().admin_key.clone()
    }

    /// Cambia la clave de administración: la anterior deja de valer.
    pub fn renew_admin_key(&self) -> Result<String, String> {
        let mut next = self.stored.read().clone();
        next.admin_key = new_key();
        self.save(&next)?;
        let key = next.admin_key.clone();
        *self.stored.write() = next;
        Ok(key)
    }

    /// Falta crear el usuario (primer arranque).
    pub fn needs_setup(&self) -> bool {
        let s = self.stored.read();
        s.username.is_empty() || s.password_hash.is_empty()
    }

    pub fn username(&self) -> String {
        self.stored.read().username.clone()
    }

    fn save(&self, s: &Stored) -> Result<(), String> {
        let data = serde_json::to_vec_pretty(s).map_err(|e| e.to_string())?;
        store::write_backed(&self.path, &data, true)
    }

    /// Crea (o cambia) el usuario y la contraseña. Cierra las sesiones que hubiera.
    pub fn set(&self, username: &str, password: &str) -> Result<(), String> {
        let username = username.trim();
        if username.is_empty() {
            return Err(t!("server.auth.noUser"));
        }
        if password.chars().count() < MIN_PASSWORD {
            return Err(t!("server.auth.short", n = MIN_PASSWORD));
        }
        let hash = Argon2::default().hash_password(password.as_bytes(), &salt()).map_err(|e| e.to_string())?.to_string();
        let next = Stored { username: username.to_string(), password_hash: hash, cookie_secret: random_secret(), admin_key: self.admin_key() };
        self.save(&next)?;
        *self.stored.write() = next;
        Ok(())
    }

    /// Comprueba usuario y contraseña (el usuario sin distinguir mayúsculas).
    pub fn check(&self, username: &str, password: &str) -> bool {
        let s = self.stored.read().clone();
        if s.password_hash.is_empty() || !s.username.eq_ignore_ascii_case(username.trim()) {
            return false;
        }
        let Ok(hash) = PasswordHash::new(&s.password_hash) else { return false };
        Argon2::default().verify_password(password.as_bytes(), &hash).is_ok()
    }

    fn mac(&self, msg: &[u8]) -> Option<Vec<u8>> {
        let secret = self.stored.read().cookie_secret.clone();
        if secret.is_empty() {
            return None;
        }
        let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).ok()?;
        m.update(msg);
        Some(m.finalize().into_bytes().to_vec())
    }

    /// Valor de la cookie de una sesión nueva.
    pub fn issue(&self) -> Option<String> {
        let msg = format!("{}|{}", self.username(), now() + SESSION_SECS);
        let sig = self.mac(msg.as_bytes())?;
        Some(format!("{}.{}", b64().encode(msg), b64().encode(sig)))
    }

    /// Si la cookie es de una sesión válida (firmada con la clave actual y sin caducar).
    pub fn verify(&self, cookie: &str) -> bool {
        let Some((msg, sig)) = cookie.split_once('.') else { return false };
        let (Ok(msg), Ok(sig)) = (b64().decode(msg), b64().decode(sig)) else { return false };
        let secret = self.stored.read().cookie_secret.clone();
        if secret.is_empty() {
            return false;
        }
        let Ok(mut m) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else { return false };
        m.update(&msg);
        if m.verify_slice(&sig).is_err() {
            return false;
        }
        let text = String::from_utf8_lossy(&msg);
        let Some((user, exp)) = text.rsplit_once('|') else { return false };
        user.eq_ignore_ascii_case(&self.username()) && exp.parse::<u64>().is_ok_and(|e| e > now())
    }
}

/// Valor de la cookie `name` en la cabecera Cookie.
pub fn cookie_value<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    header.split(';').map(str::trim).find_map(|p| p.strip_prefix(name)?.strip_prefix('='))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("nebula-auth-{}-{}", std::process::id(), uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn setup_login_and_sessions() {
        let dir = temp();
        let a = Auth::load(&dir).unwrap();
        assert!(a.needs_setup());
        // Ya hay clave de administración, que no cambia ni al crear el usuario ni al reiniciar.
        let key = a.admin_key();
        assert_eq!(key.len(), 64);
        assert!(a.set("admin", "corta").is_err());
        a.set("admin", "una contraseña larga").unwrap();
        assert!(!a.needs_setup());
        assert!(a.check("Admin", "una contraseña larga"));
        assert!(!a.check("admin", "otra"));
        let c = a.issue().unwrap();
        assert!(a.verify(&c));
        assert!(!a.verify(&c.replace('.', ".x")));
        // Se conserva al reiniciar…
        let b = Auth::load(&dir).unwrap();
        assert!(b.verify(&c) && b.check("admin", "una contraseña larga"));
        assert_eq!(b.admin_key(), key);
        // …y cambiar la contraseña cierra las sesiones.
        b.set("admin", "la nueva contraseña").unwrap();
        assert!(!b.verify(&c));
        assert_eq!(b.admin_key(), key);
        assert_ne!(b.renew_admin_key().unwrap(), key);
        assert!(b.check("admin", "la nueva contraseña"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(dir.join("auth.json")).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_file_does_not_reopen_the_setup() {
        let dir = temp();
        std::fs::write(file(&dir), b"{\"username\":\"adm").unwrap();
        assert!(Auth::load(&dir).is_err());
        // Sigue ahí, por si se puede arreglar a mano.
        assert_eq!(std::fs::read(file(&dir)).unwrap(), b"{\"username\":\"adm");
        // Con copia de la versión anterior, se recupera sola.
        std::fs::remove_file(file(&dir)).unwrap();
        let a = Auth::load(&dir).unwrap();
        a.set("admin", "una contraseña larga").unwrap();
        let key = a.renew_admin_key().unwrap();
        std::fs::write(file(&dir), b"").unwrap();
        let b = Auth::load(&dir).unwrap();
        assert!(!b.needs_setup() && b.check("admin", "una contraseña larga"));
        assert_ne!(b.admin_key(), key);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cookies() {
        assert_eq!(cookie_value("a=1; nebula_session=xyz; b=2", COOKIE), Some("xyz"));
        assert_eq!(cookie_value("nebula_sessionx=1", COOKIE), None);
    }
}
