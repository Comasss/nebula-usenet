// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Acceso a la interfaz web: un usuario con contraseña, creado en el primer arranque con un código que
//! solo sale en el registro del servidor. Así no se lo queda el primero de la red que abra la página.
//!
//! `auth.json` (en la carpeta de datos, 600) guarda el usuario, el hash argon2 de la contraseña, la
//! clave con la que se firman las cookies de sesión y la clave de administración. La cookie lleva el
//! usuario y su caducidad firmados con HMAC-SHA256, así que sobrevive a los reinicios sin guardar
//! sesiones; cambiar la contraseña cambia la clave y cierra todas. De las que se cierran con «Salir» se
//! apunta su id hasta que caduquen.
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
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;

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
    /// Código para crear el usuario. Vacío cuando ya existe.
    setup_code: String,
    /// Sesiones cerradas antes de caducar: id y caducidad.
    closed: HashMap<String, u64>,
}

pub struct Auth {
    path: PathBuf,
    stored: RwLock<Stored>,
    /// Cambia al cerrar una sesión o cambiar una clave: los eventos abiertos vuelven a comprobar la suya.
    changes: watch::Sender<u64>,
}

/// Lo que dice una cookie firmada.
struct Session {
    id: String,
    user: String,
    expires: u64,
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

/// Un código corto para escribir a mano: 10 caracteres sin los que se confunden (50 bits).
fn new_code() -> String {
    const LETTERS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let five = || -> String { uuid::Uuid::new_v4().as_bytes()[..5].iter().map(|b| LETTERS[*b as usize % 32] as char).collect() };
    format!("{}-{}", five(), five())
}

/// El código tal como se compara: sin guiones ni espacios y en mayúsculas.
fn plain_code(code: &str) -> String {
    code.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_uppercase()
}

/// Compara sin que el tiempo diga cuánto se ha acertado.
pub fn same_key(given: &str, key: &str) -> bool {
    !key.is_empty() && given.len() == key.len() && given.bytes().zip(key.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0
}

/// El código para crear el usuario, sin tocar nada (lo pregunta `nebula-server setup-code`).
pub fn peek_setup_code(data_dir: &Path) -> Option<String> {
    let s: Stored = store::peek(&file(data_dir))?;
    (s.password_hash.is_empty() && !s.setup_code.is_empty()).then_some(s.setup_code)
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
        let auth = Auth { path, stored: RwLock::new(stored), changes: watch::Sender::new(0) };
        // Desde el primer arranque hay clave de administración, para la CLI (`nebula status` dentro
        // del contenedor), aunque todavía no haya usuario.
        if auth.admin_key().is_empty() {
            auth.renew_admin_key()?;
        }
        if auth.needs_setup() && auth.setup_code().is_empty() {
            auth.update(|s| s.setup_code = new_code())?;
        }
        Ok(auth)
    }

    /// Cambia lo guardado, en el disco y aquí, y avisa a quien tenga una sesión abierta.
    fn update(&self, change: impl FnOnce(&mut Stored)) -> Result<(), String> {
        let mut stored = self.stored.write();
        let mut next = stored.clone();
        change(&mut next);
        self.save(&next)?;
        *stored = next;
        drop(stored);
        self.changes.send_modify(|n| *n += 1);
        Ok(())
    }

    /// Para enterarse de que alguna sesión puede haber dejado de valer.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// El código que hay que dar para crear el usuario, mientras no exista.
    pub fn setup_code(&self) -> String {
        self.stored.read().setup_code.clone()
    }

    pub fn is_setup_code(&self, given: &str) -> bool {
        same_key(&plain_code(given), &plain_code(&self.setup_code()))
    }

    pub fn admin_key(&self) -> String {
        self.stored.read().admin_key.clone()
    }

    /// Cambia la clave de administración: la anterior deja de valer.
    pub fn renew_admin_key(&self) -> Result<String, String> {
        let key = new_key();
        self.update(|s| s.admin_key = key.clone())?;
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
        store::write_backed(&self.path, &data)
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
        self.update(|s| {
            s.username = username.to_string();
            s.password_hash = hash;
            s.cookie_secret = random_secret();
            s.setup_code.clear();
            s.closed.clear();
        })
    }

    /// Comprueba usuario y contraseña (el usuario sin distinguir mayúsculas). Tarda lo mismo si el que
    /// falla es el usuario. Es lento a propósito: no hay que llamarlo desde los hilos del motor.
    pub fn check(&self, username: &str, password: &str) -> bool {
        let s = self.stored.read().clone();
        let Ok(hash) = PasswordHash::new(&s.password_hash) else { return false };
        let good = Argon2::default().verify_password(password.as_bytes(), &hash).is_ok();
        good && s.username.eq_ignore_ascii_case(username.trim())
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
        let msg = format!("{}|{}|{}", self.username(), uuid::Uuid::new_v4().simple(), now() + SESSION_SECS);
        let sig = self.mac(msg.as_bytes())?;
        Some(format!("{}.{}", b64().encode(msg), b64().encode(sig)))
    }

    /// Lo que dice una cookie, si está firmada con la clave actual.
    fn read(&self, cookie: &str) -> Option<Session> {
        let (msg, sig) = cookie.split_once('.')?;
        let (msg, sig) = (b64().decode(msg).ok()?, b64().decode(sig).ok()?);
        let secret = self.stored.read().cookie_secret.clone();
        if secret.is_empty() {
            return None;
        }
        let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).ok()?;
        m.update(&msg);
        m.verify_slice(&sig).ok()?;
        let text = String::from_utf8(msg).ok()?;
        let (rest, exp) = text.rsplit_once('|')?;
        // Las de antes de la 1.13.3 no llevan id: vale la propia cookie.
        let (user, id) = match rest.rsplit_once('|') {
            Some((user, id)) if id.len() == 32 => (user, id.to_string()),
            _ => (rest, text.clone()),
        };
        Some(Session { id, user: user.to_string(), expires: exp.parse().ok()? })
    }

    /// Si la cookie es de una sesión válida: firmada con la clave actual, sin caducar y sin cerrar.
    pub fn verify(&self, cookie: &str) -> bool {
        self.read(cookie).is_some_and(|c| c.user.eq_ignore_ascii_case(&self.username()) && c.expires > now() && !self.stored.read().closed.contains_key(&c.id))
    }

    /// Cierra una sesión: la cookie deja de valer aunque alguien la haya copiado.
    pub fn close(&self, cookie: &str) -> Result<(), String> {
        let Some(c) = self.read(cookie) else { return Ok(()) };
        self.update(|s| {
            s.closed.retain(|_, exp| *exp > now());
            s.closed.insert(c.id, c.expires);
        })
    }

    /// Lo que solo puede saber una página de Nebula con la sesión abierta: con ello abre los eventos. Una
    /// web de otro puerto del mismo equipo lleva la misma cookie, pero no puede leer la respuesta.
    pub fn page_token(&self, cookie: &str) -> Option<String> {
        self.verify(cookie).then(|| self.mac(format!("eventos {}", cookie).as_bytes()).map(|m| b64().encode(m)))?
    }
}

/// Intentos de entrar por dirección: se atiende uno cada vez, y cada fallo seguido hace esperar más. Es por
/// dirección para que quien prueba contraseñas no deje fuera a los demás.
#[derive(Default)]
pub struct Throttle(Mutex<HashMap<IpAddr, Arc<Attempts>>>);

#[derive(Default)]
struct Attempts {
    turn: Arc<tokio::sync::Mutex<Fails>>,
    waiting: AtomicU32,
}

#[derive(Default)]
struct Fails {
    n: u32,
    last: Option<Instant>,
}

/// El turno de una dirección para probar una contraseña.
pub struct Attempt {
    fails: tokio::sync::OwnedMutexGuard<Fails>,
}

/// Los fallos se olvidan pasado este tiempo.
const FORGET: Duration = Duration::from_secs(15 * 60);
/// Intentos de una misma dirección que pueden esperar su turno.
const MAX_WAITING: u32 = 8;

impl Throttle {
    /// Espera el turno. None si esa dirección ya tiene demasiados intentos esperando.
    pub async fn enter(&self, ip: IpAddr) -> Option<Attempt> {
        // En IPv6 cada equipo tiene una red entera para él.
        let ip = match ip.to_canonical() {
            IpAddr::V6(v6) => {
                let s = v6.segments();
                IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
            }
            v4 => v4,
        };
        let a = {
            let mut all = self.0.lock();
            if all.len() > 1000 {
                all.retain(|_, a| a.turn.try_lock().map_or(true, |f| f.last.is_some_and(|t| t.elapsed() < FORGET)));
            }
            all.entry(ip).or_default().clone()
        };
        if a.waiting.fetch_add(1, Ordering::SeqCst) >= MAX_WAITING {
            a.waiting.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        // Aunque quien pregunta se vaya a mitad, deja de contar.
        struct Leave(Arc<Attempts>);
        impl Drop for Leave {
            fn drop(&mut self) {
                self.0.waiting.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let leave = Leave(a.clone());
        let mut fails = a.turn.clone().lock_owned().await;
        drop(leave);
        if fails.last.is_some_and(|t| t.elapsed() >= FORGET) {
            *fails = Fails::default();
        }
        Some(Attempt { fails })
    }
}

impl Attempt {
    pub fn good(mut self) {
        *self.fails = Fails::default();
    }

    /// Un fallo: cuánto hay que esperar antes de contestar (0,8 s, 1,6 s… hasta 10 s).
    pub fn bad(&mut self) -> Duration {
        let wait = Duration::from_millis((800u64 << self.fails.n.min(4)).min(10_000));
        self.fails.n += 1;
        self.fails.last = Some(Instant::now());
        wait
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
    fn setup_code_and_old_cookies() {
        let dir = temp();
        assert_eq!(peek_setup_code(&dir), None);
        let a = Auth::load(&dir).unwrap();
        let code = a.setup_code();
        assert_eq!(code.len(), 11);
        // Se escribe como sea, y es el mismo tras reiniciar.
        assert!(a.is_setup_code(&code.to_lowercase().replace('-', " ")));
        assert!(!a.is_setup_code("") && !a.is_setup_code(&code[1..]));
        assert_eq!(Auth::load(&dir).unwrap().setup_code(), code);
        assert_eq!(peek_setup_code(&dir), Some(code));
        a.set("admin", "una contraseña larga").unwrap();
        assert!(!a.is_setup_code("") && peek_setup_code(&dir).is_none());
        // Las cookies de la 1.13.2 siguen valiendo, y también se pueden cerrar.
        let msg = format!("admin|{}", now() + 1000);
        let old = format!("{}.{}", b64().encode(&msg), b64().encode(a.mac(msg.as_bytes()).unwrap()));
        assert!(a.verify(&old) && a.page_token(&old).is_some());
        a.close(&old).unwrap();
        assert!(!a.verify(&old) && a.page_token(&old).is_none());
        let expired = format!("admin|{}|{}", "a".repeat(32), now() - 1);
        assert!(!a.verify(&format!("{}.{}", b64().encode(&expired), b64().encode(a.mac(expired.as_bytes()).unwrap()))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn guessing_is_slow_and_only_for_whoever_guesses() {
        let t = Arc::new(Throttle::default());
        let bad: IpAddr = "192.168.1.66".parse().unwrap();
        let mut a = t.enter(bad).await.unwrap();
        let waits: Vec<u128> = (0..7).map(|_| a.bad().as_millis()).collect();
        assert_eq!(waits, [800, 1600, 3200, 6400, 10_000, 10_000, 10_000]);
        // Mientras ese espera, los demás suyos hacen cola (hasta un límite) y los de otra dirección pasan.
        let queue: Vec<_> = (0..MAX_WAITING).map(|_| tokio::spawn({ let t = t.clone(); async move { t.enter(bad).await.is_some() } })).collect();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(t.enter(bad).await.is_none());
        assert!(t.enter("192.168.1.7".parse().unwrap()).await.is_some());
        a.good();
        for q in queue {
            assert!(q.await.unwrap());
        }
        // Acertar lo pone a cero. En IPv6, la red entera de un equipo cuenta como uno.
        assert_eq!(t.enter(bad).await.unwrap().bad().as_millis(), 800);
        t.enter("2001:db8:1:2::1".parse().unwrap()).await.unwrap().bad();
        assert_eq!(t.enter("2001:db8:1:2:ffff::9".parse().unwrap()).await.unwrap().bad().as_millis(), 1600);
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
