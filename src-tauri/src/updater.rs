// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Actualizaciones desde las Releases de GitHub: comprueba si hay una versión más nueva, descarga
//! el archivo que corresponde a esta instalación (instalador, ejecutable portable o APK), lo
//! verifica con SHA256SUMS.txt y lo instala. Sin esa suma no se instala nada.
//!
//! SHA256SUMS.txt tiene que venir además firmado con la clave privada de la que hay en
//! src-tauri/update-key.pub (docs/RELEASING.md). La privada no está en GitHub Releases: cambiar los
//! archivos de una release no basta para colar otro programa.
//!
//! - Windows instalado: se ejecuta el instalador nuevo en modo silencioso, que cierra Nebula,
//!   la actualiza y la vuelve a abrir.
//! - Windows portable: el ejecutable en uso se renombra a `.old`, el nuevo ocupa su lugar y se
//!   reinicia. El `.old` se borra en el siguiente arranque.
//! - Android: el APK se abre con el instalador del sistema (pide permiso la primera vez).
//! - Linux con AppImage: la AppImage nueva sustituye a la actual y se reinicia.
//! - Linux con el .deb y macOS: solo se avisa con el enlace a la release (el .deb lo actualiza el
//!   gestor de paquetes y la app de macOS se sustituye arrastrándola desde el .dmg).
//!
//! La interfaz no elige qué se descarga: solo puede pedir el archivo de la última comprobación.
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::io::AsyncWriteExt;

const REPO: &str = "Comasss/nebula-usenet";
const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// Clave pública Ed25519 (32 bytes en base64) con la que se comprueban las actualizaciones. Vacía = sin firma.
const UPDATE_KEY: &str = include_str!("../update-key.pub");

static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .user_agent(concat!("Nebula/", env!("CARGO_PKG_VERSION"), " (updater)"))
        .connect_timeout(Duration::from_secs(15))
        .build()
        .expect("cliente HTTP")
});

/// Lo que la interfaz necesita para enseñar la actualización.
#[derive(Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub available: bool,
    pub current: String,
    pub version: String,
    pub notes: String,
    /// Página de la release en GitHub.
    pub url: String,
    pub published_at: String,
    /// "installer", "portable", "apk", "appimage" o "" (no hay archivo para esta instalación: solo
    /// se puede abrir la página).
    pub kind: String,
    pub asset_name: String,
    pub asset_size: u64,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize, Clone)]
struct Asset {
    name: String,
    size: u64,
    browser_download_url: String,
}

/// Archivo elegido en la última comprobación y, una vez descargado, dónde está.
#[derive(Clone)]
struct Pending {
    version: String,
    #[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
    kind: String,
    asset: Asset,
    sums_url: Option<String>,
    /// Firma de SHA256SUMS.txt.
    sig_url: Option<String>,
    file: Option<PathBuf>,
}

static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
static BUSY: AtomicBool = AtomicBool::new(false);
static CANCEL: AtomicBool = AtomicBool::new(false);

/// "v1.5.2" → [1, 5, 2]. Lo que va tras un guion (1.6.0-beta) se ignora.
fn parse_version(v: &str) -> Option<[u64; 3]> {
    let v = v.trim().trim_start_matches(['v', 'V']);
    let core = v.split(['-', '+']).next()?;
    let mut out = [0u64; 3];
    let mut parts = core.split('.');
    for slot in out.iter_mut() {
        match parts.next() {
            Some(p) => *slot = p.parse().ok()?,
            None => break,
        }
    }
    Some(out)
}

fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// Qué tipo de archivo necesita esta instalación.
fn install_kind() -> &'static str {
    if cfg!(target_os = "android") {
        "apk"
    } else if cfg!(windows) {
        if is_installed() {
            "installer"
        } else {
            "portable"
        }
    } else if cfg!(target_os = "linux") && std::env::var_os("APPIMAGE").is_some() {
        "appimage"
    } else {
        ""
    }
}

/// El instalador NSIS deja `uninstall.exe` junto al ejecutable; el portable va suelto.
fn is_installed() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("uninstall.exe").exists()))
        .unwrap_or(false)
}

fn pick_asset<'a>(assets: &'a [Asset], kind: &str) -> Option<&'a Asset> {
    let lower = |a: &&Asset| a.name.to_ascii_lowercase();
    match kind {
        "apk" => assets.iter().find(|a| lower(a).ends_with(".apk")),
        "installer" => assets.iter().find(|a| lower(a).ends_with("-setup.exe")),
        "portable" => assets.iter().find(|a| lower(a).ends_with("_portable.exe")),
        "appimage" => {
            let arch = if cfg!(target_arch = "aarch64") { "aarch64" } else { "x86_64" };
            assets.iter().find(|a| {
                let n = lower(a);
                n.ends_with(".appimage") && n.contains(arch)
            })
        }
        _ => None,
    }
}

fn net_error(e: reqwest::Error) -> String {
    if e.is_timeout() {
        t!("update.timeout")
    } else if e.is_connect() {
        t!("update.connect")
    } else {
        t!("update.netError", error = e.without_url())
    }
}

/// Consulta la última release publicada (sin borradores ni versiones de prueba).
pub async fn check() -> Result<UpdateInfo, String> {
    let url = format!("https://api.github.com/repos/{}/releases/latest", REPO);
    let resp = CLIENT
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(net_error)?;
    let status = resp.status();
    if status.as_u16() == 404 {
        // Aún no hay ninguna release publicada.
        return Ok(UpdateInfo { current: CURRENT.into(), ..Default::default() });
    }
    if status.as_u16() == 403 || status.as_u16() == 429 {
        return Err(t!("update.rateLimited"));
    }
    if !status.is_success() {
        return Err(t!("update.httpError", status = status.as_u16()));
    }
    let body = resp.bytes().await.map_err(net_error)?;
    let rel: Release = serde_json::from_slice(&body).map_err(|_| t!("update.badResponse"))?;
    let version = rel.tag_name.trim().trim_start_matches(['v', 'V']).to_string();
    let available = !rel.draft && !rel.prerelease && is_newer(&version, CURRENT);
    let kind = install_kind();
    let asset = if available { pick_asset(&rel.assets, kind).cloned() } else { None };
    let url_of = |name: &str| rel.assets.iter().find(|a| a.name.eq_ignore_ascii_case(name)).map(|a| a.browser_download_url.clone());
    let sums_url = url_of("SHA256SUMS.txt");
    let sig_url = url_of("SHA256SUMS.txt.sig");

    let info = UpdateInfo {
        available,
        current: CURRENT.into(),
        version: version.clone(),
        notes: rel.body.unwrap_or_default(),
        url: rel.html_url,
        published_at: rel.published_at.unwrap_or_default(),
        kind: if asset.is_some() { kind.into() } else { String::new() },
        asset_name: asset.as_ref().map(|a| a.name.clone()).unwrap_or_default(),
        asset_size: asset.as_ref().map(|a| a.size).unwrap_or(0),
    };
    let mut pending = PENDING.lock();
    match asset {
        // Si ya se había descargado esta misma versión, se conserva el archivo.
        Some(asset) => {
            let keep = pending.as_ref().filter(|p| p.version == version && p.asset.name == asset.name).and_then(|p| p.file.clone());
            *pending = Some(Pending { version, kind: kind.into(), asset, sums_url, sig_url, file: keep });
        }
        None => *pending = None,
    }
    Ok(info)
}

fn updates_dir(data: &Path) -> PathBuf {
    data.join("updates")
}

/// Borra lo que quede de actualizaciones anteriores (al arrancar y antes de cada descarga).
pub fn cleanup(data: &Path) {
    let dir = updates_dir(data);
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for entry in rd.flatten() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(beside(&exe, ".old"));
        let _ = std::fs::remove_file(beside(&exe, ".new"));
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Progress {
    downloaded: u64,
    total: u64,
}

struct BusyGuard;
impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::SeqCst);
    }
}

/// Un archivo pequeño de la release (las sumas o su firma).
async fn fetch_small(url: &str) -> Result<Vec<u8>, String> {
    let resp = CLIENT.get(url).timeout(Duration::from_secs(30)).send().await.and_then(|r| r.error_for_status()).map_err(net_error)?;
    Ok(resp.bytes().await.map_err(net_error)?.to_vec())
}

/// `N` bytes escritos en base64.
fn from_base64<const N: usize>(text: &str) -> Option<[u8; N]> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(text.trim()).ok()?.try_into().ok()
}

fn public_key(text: &str) -> Option<ed25519_dalek::VerifyingKey> {
    ed25519_dalek::VerifyingKey::from_bytes(&from_base64(text)?).ok()
}

/// ¿Está `data` firmado por la clave pública `key`? Las dos, clave y firma, en base64.
fn signed_by(key: &str, data: &[u8], sig: &str) -> bool {
    let sig = from_base64(sig).map(|s| ed25519_dalek::Signature::from_bytes(&s));
    matches!((public_key(key), sig), (Some(k), Some(s)) if k.verify_strict(data, &s).is_ok())
}

/// La suma que tiene que dar el archivo, sacada de SHA256SUMS.txt. Sin ella (o sin su firma, si se
/// comprueba) no se instala.
fn expected_sum(p: &Pending, sums: Option<&[u8]>, key: &str, sig: Option<&[u8]>) -> Result<String, String> {
    if !key.trim().is_empty() {
        let ok = sums.zip(sig).is_some_and(|(sums, sig)| signed_by(key, sums, &String::from_utf8_lossy(sig)));
        if !ok {
            return Err(t!("update.badSignature", version = p.version));
        }
    }
    // El nombre lleva la versión: así una release antigua, con su firma buena, no pasa por nueva.
    let named = p.asset.name.split('_').any(|part| part == p.version);
    let sum = sums.and_then(|s| sum_for(&String::from_utf8_lossy(s), &p.asset.name)).filter(|_| named);
    sum.ok_or_else(|| t!("update.noChecksum", version = p.version))
}

/// Descarga el archivo de la última comprobación. Avisa del avance con el evento `update-progress`.
pub async fn download(app: &AppHandle, data: &Path) -> Result<(), String> {
    let pending = PENDING.lock().clone().ok_or_else(|| t!("update.nothing"))?;
    if pending.file.as_ref().is_some_and(|f| f.exists()) {
        return Ok(());
    }
    if BUSY.swap(true, Ordering::SeqCst) {
        return Err(t!("update.busy"));
    }
    let _guard = BusyGuard;
    CANCEL.store(false, Ordering::SeqCst);
    cleanup(data);
    let dir = updates_dir(data);
    tokio::fs::create_dir_all(&dir).await.map_err(|e| t!("err.createDir", path = dir.display(), error = e))?;

    let sums = match &pending.sums_url {
        Some(url) => Some(fetch_small(url).await?),
        None => None,
    };
    let sig = match &pending.sig_url {
        Some(url) if !UPDATE_KEY.trim().is_empty() => Some(fetch_small(url).await?),
        _ => None,
    };
    let expected = expected_sum(&pending, sums.as_deref(), UPDATE_KEY, sig.as_deref()).inspect_err(|e| crate::lerror!("{}", e))?;

    let name = crate::util::sanitize_filename(&pending.asset.name);
    let part = dir.join(format!("{}.part", name));
    let target = dir.join(&name);
    let mut resp = CLIENT
        .get(&pending.asset.browser_download_url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(net_error)?;
    let total = resp.content_length().unwrap_or(pending.asset.size);
    let mut file = tokio::fs::File::create(&part).await.map_err(|e| t!("err.writeFile", path = part.display(), error = e))?;
    let mut hasher = Sha256::new();
    let mut downloaded = 0u64;
    let mut last = Instant::now();
    let _ = app.emit("update-progress", Progress { downloaded, total });
    loop {
        if CANCEL.load(Ordering::SeqCst) {
            drop(file);
            let _ = tokio::fs::remove_file(&part).await;
            return Err(t!("update.cancelled"));
        }
        let chunk = match tokio::time::timeout(Duration::from_secs(60), resp.chunk()).await {
            Ok(Ok(Some(c))) => c,
            Ok(Ok(None)) => break,
            Ok(Err(e)) => {
                drop(file);
                let _ = tokio::fs::remove_file(&part).await;
                return Err(net_error(e));
            }
            Err(_) => {
                drop(file);
                let _ = tokio::fs::remove_file(&part).await;
                return Err(t!("update.timeout"));
            }
        };
        hasher.update(&chunk);
        file.write_all(&chunk).await.map_err(|e| t!("err.writeFile", path = part.display(), error = e))?;
        downloaded += chunk.len() as u64;
        if last.elapsed() >= Duration::from_millis(120) {
            last = Instant::now();
            let _ = app.emit("update-progress", Progress { downloaded, total });
        }
    }
    file.flush().await.map_err(|e| t!("err.writeFile", path = part.display(), error = e))?;
    drop(file);
    let _ = app.emit("update-progress", Progress { downloaded, total: total.max(downloaded) });

    if total > 0 && downloaded != total {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(t!("update.incomplete"));
    }
    if !expected.eq_ignore_ascii_case(&to_hex(&hasher.finalize())) {
        let _ = tokio::fs::remove_file(&part).await;
        crate::lerror!("{}", t!("update.badChecksum"));
        return Err(t!("update.badChecksum"));
    }
    tokio::fs::rename(&part, &target).await.map_err(|e| t!("err.writeFile", path = target.display(), error = e))?;
    crate::linfo!("{}", t!("update.downloaded", version = pending.version));
    if let Some(p) = PENDING.lock().as_mut().filter(|p| p.version == pending.version) {
        p.file = Some(target);
    }
    Ok(())
}

pub fn cancel() {
    CANCEL.store(true, Ordering::SeqCst);
}

/// Línea de SHA256SUMS.txt ("<hash>  <archivo>" o "<hash> *<archivo>") que corresponde a `name`.
fn sum_for(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let mut it = line.split_whitespace();
        let hash = it.next()?;
        let file = it.next()?.trim_start_matches('*');
        (file == name && hash.len() == 64).then(|| hash.to_ascii_lowercase())
    })
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Resultado de `install`: en Android puede faltar el permiso para instalar apps.
#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct InstallResult {
    pub started: bool,
    pub needs_permission: bool,
}

/// Instala lo descargado. En Windows cierra Nebula, que se vuelve a abrir ya actualizada.
pub async fn install(app: &AppHandle) -> Result<InstallResult, String> {
    let pending = PENDING.lock().clone().ok_or_else(|| t!("update.nothing"))?;
    let file = pending.file.clone().filter(|f| f.exists()).ok_or_else(|| t!("update.nothing"))?;
    crate::linfo!("{}", t!("update.installing", version = pending.version));
    #[cfg(target_os = "android")]
    {
        let _ = app;
        return crate::android::install_apk(&file.to_string_lossy()).await;
    }
    #[cfg(windows)]
    {
        match pending.kind.as_str() {
            "installer" => run_installer(&file)?,
            "portable" => swap_portable(&file)?,
            _ => return Err(t!("update.unsupported")),
        }
        // Un momento para que la interfaz muestre que se reinicia; al salir se guarda la cola.
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(400)).await;
            app.exit(0);
        });
        return Ok(InstallResult { started: true, needs_permission: false });
    }
    #[cfg(target_os = "linux")]
    if pending.kind == "appimage" {
        swap_appimage(&file)?;
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(400)).await;
            app.exit(0);
        });
        return Ok(InstallResult { started: true, needs_permission: false });
    }
    #[allow(unreachable_code)]
    {
        let _ = (app, file);
        Err(t!("update.unsupported"))
    }
}

/// `<ejecutable>.old` o `.new`.
#[cfg(any(windows, test))]
fn beside(exe: &Path, suffix: &str) -> PathBuf {
    let mut s = exe.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Pone `file` en el sitio de `exe`, y este en `.old`. La copia, que es lo que tarda y puede quedarse a medias
/// (sin espacio, un corte de luz), se hace al lado y antes de tocar el que hay.
#[cfg(any(windows, test))]
fn replace_exe(file: &Path, exe: &Path) -> std::io::Result<()> {
    let (old, new) = (beside(exe, ".old"), beside(exe, ".new"));
    let _ = std::fs::remove_file(&old);
    let copied = std::fs::copy(file, &new).and_then(|n| {
        std::fs::File::options().write(true).open(&new)?.sync_all()?;
        match n == file.metadata()?.len() {
            true => Ok(()),
            false => Err(std::io::ErrorKind::UnexpectedEof.into()),
        }
    });
    let swapped = copied.and_then(|_| std::fs::rename(exe, &old)).and_then(|_| {
        std::fs::rename(&new, exe).inspect_err(|_| {
            let _ = std::fs::rename(&old, exe);
        })
    });
    if swapped.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    swapped
}

/// Instalador NSIS de Tauri: /S sin ventanas, /R vuelve a abrir Nebula al terminar y /UPDATE
/// respeta los accesos directos que el usuario haya quitado.
#[cfg(windows)]
fn run_installer(file: &Path) -> Result<(), String> {
    std::process::Command::new(file)
        .args(["/S", "/R", "/UPDATE"])
        .spawn()
        .map(|_| ())
        .map_err(|e| t!("update.launchFailed", error = e))
}

/// Windows deja renombrar un ejecutable en uso: el actual pasa a `.old` y el nuevo ocupa su sitio.
/// El nuevo proceso espera a que este termine antes de arrancar (`--after-update=<pid>`), porque
/// si no la instancia única le pasaría el control a este.
#[cfg(windows)]
fn swap_portable(file: &Path) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| t!("update.launchFailed", error = e))?;
    replace_exe(file, &exe).map_err(|e| t!("update.replaceFailed", error = e))?;
    let _ = std::fs::remove_file(file);
    std::process::Command::new(&exe)
        .arg(format!("--after-update={}", std::process::id()))
        .spawn()
        .map(|_| ())
        .map_err(|e| t!("update.launchFailed", error = e))
}

/// La AppImage nueva se copia junto a la actual (puede estar en otro disco que la descarga) y la
/// sustituye con un renombrado, que Linux permite aunque la actual esté en marcha. Luego se lanza
/// la nueva, que espera a que esta se cierre.
#[cfg(target_os = "linux")]
fn swap_appimage(file: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let current = PathBuf::from(std::env::var_os("APPIMAGE").ok_or_else(|| t!("update.unsupported"))?);
    let mut tmp = current.as_os_str().to_owned();
    tmp.push(".new");
    let tmp = PathBuf::from(tmp);
    let copy = || -> std::io::Result<()> {
        std::fs::copy(file, &tmp)?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
        std::fs::rename(&tmp, &current)
    };
    if let Err(e) = copy() {
        let _ = std::fs::remove_file(&tmp);
        return Err(t!("update.replaceFailed", error = e));
    }
    let _ = std::fs::remove_file(file);
    std::process::Command::new(&current)
        .arg(format!("--after-update={}", std::process::id()))
        .spawn()
        .map(|_| ())
        .map_err(|e| t!("update.launchFailed", error = e))
}

/// Al arrancar tras una actualización portable o de la AppImage: espera a que se cierre la
/// versión anterior (si no, la instancia única le pasaría el control a ella).
pub fn wait_previous() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};
        const SYNCHRONIZE: u32 = 0x0010_0000;
        let pid = std::env::args().find_map(|a| a.strip_prefix("--after-update=").and_then(|p| p.parse::<u32>().ok()));
        if let Some(pid) = pid {
            unsafe {
                let h = OpenProcess(SYNCHRONIZE, 0, pid);
                if !h.is_null() {
                    WaitForSingleObject(h, 15_000);
                    CloseHandle(h);
                }
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        let pid = std::env::args().find_map(|a| a.strip_prefix("--after-update=").and_then(|p| p.parse::<i32>().ok()));
        if let Some(pid) = pid.filter(|p| *p > 0) {
            let start = Instant::now();
            // kill(pid, 0) solo comprueba si el proceso sigue vivo.
            while unsafe { libc::kill(pid, 0) } == 0 && start.elapsed() < Duration::from_secs(15) {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(parse_version("v1.5.2"), Some([1, 5, 2]));
        assert_eq!(parse_version("1.6"), Some([1, 6, 0]));
        assert_eq!(parse_version("2.0.0-beta.1"), Some([2, 0, 0]));
        assert_eq!(parse_version("nightly"), None);
        assert!(is_newer("1.5.10", "1.5.9"));
        assert!(is_newer("v2.0.0", "1.99.99"));
        assert!(!is_newer("1.5.2", "1.5.2"));
        assert!(!is_newer("1.4.9", "1.5.0"));
        assert!(!is_newer("latest", "1.5.0"));
    }

    #[test]
    fn assets() {
        let mk = |n: &str| Asset { name: n.into(), size: 1, browser_download_url: format!("https://x/{}", n) };
        let list = vec![
            mk("Nebula_1.6.0_x64-setup.exe"),
            mk("Nebula_1.6.0_x64_portable.exe"),
            mk("Nebula_1.6.0_android_arm64.apk"),
            mk("Nebula_1.6.0_linux_amd64.deb"),
            mk("Nebula_1.6.0_linux_x86_64.AppImage"),
            mk("Nebula_1.6.0_macos_universal.dmg"),
            mk("SHA256SUMS.txt"),
        ];
        assert_eq!(pick_asset(&list, "installer").unwrap().name, "Nebula_1.6.0_x64-setup.exe");
        assert_eq!(pick_asset(&list, "portable").unwrap().name, "Nebula_1.6.0_x64_portable.exe");
        assert_eq!(pick_asset(&list, "apk").unwrap().name, "Nebula_1.6.0_android_arm64.apk");
        if cfg!(target_arch = "x86_64") {
            assert_eq!(pick_asset(&list, "appimage").unwrap().name, "Nebula_1.6.0_linux_x86_64.AppImage");
        }
        assert!(pick_asset(&list, "").is_none());
    }

    #[test]
    fn checksums() {
        let h = "a".repeat(64);
        let text = format!("{h}  Nebula_1.6.0_x64-setup.exe\n{}  *Nebula_1.6.0_android_arm64.apk\n", "B".repeat(64));
        assert_eq!(sum_for(&text, "Nebula_1.6.0_x64-setup.exe"), Some(h));
        assert_eq!(sum_for(&text, "Nebula_1.6.0_android_arm64.apk"), Some("b".repeat(64)));
        assert_eq!(sum_for(&text, "otro.exe"), None);
        assert_eq!(to_hex(&[0, 15, 255]), "000fff");
    }

    #[test]
    fn portable_exe_is_replaced_whole_or_not_at_all() {
        let dir = std::env::temp_dir().join(format!("nebula-portable-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (exe, new) = (dir.join("Nebula.exe"), dir.join("bajado.exe"));
        std::fs::write(&exe, "vieja").unwrap();
        // Sin lo descargado, la de siempre sigue en su sitio.
        assert!(replace_exe(&new, &exe).is_err());
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "vieja");
        std::fs::write(&new, "nueva").unwrap();
        replace_exe(&new, &exe).unwrap();
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "nueva");
        assert_eq!(std::fs::read_to_string(beside(&exe, ".old")).unwrap(), "vieja");
        assert!(!beside(&exe, ".new").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn pending(version: &str, asset: &str) -> Pending {
        let asset = Asset { name: asset.into(), size: 1, browser_download_url: String::new() };
        Pending { version: version.into(), kind: "installer".into(), asset, sums_url: None, sig_url: None, file: None }
    }

    #[test]
    fn nothing_is_installed_without_its_checksum() {
        let sums = format!("{}  Nebula_1.6.0_x64-setup.exe\n", "a".repeat(64));
        let p = pending("1.6.0", "Nebula_1.6.0_x64-setup.exe");
        assert_eq!(expected_sum(&p, Some(sums.as_bytes()), "", None), Ok("a".repeat(64)));
        assert!(expected_sum(&p, None, "", None).is_err());
        assert!(expected_sum(&p, Some(b""), "", None).is_err());
        assert!(expected_sum(&pending("1.6.0", "Nebula_1.6.0_android_arm64.apk"), Some(sums.as_bytes()), "", None).is_err());
        // Una release 9.9.9 con los archivos de la 1.6.0.
        assert!(expected_sum(&pending("9.9.9", "Nebula_1.6.0_x64-setup.exe"), Some(sums.as_bytes()), "", None).is_err());
    }

    /// Una firma hecha con las órdenes de docs/RELEASING.md (OpenSSL), como en la compilación.
    #[test]
    fn signatures() {
        let key = "2zo8eq+u2Y8RKMMpAqKuAClV3CktNsrS6h3VVFBPryI=";
        let sig = "caPDetcHjD37dB7tlFKCZ4XMfjdm2D49HqAAxNaJ3Bvj+5qdrQIfSCKEFBSZ1svR1rZY/erDPh83dOC+/AgbAQ==";
        let sums = format!("{}  Nebula_1.6.0_x64-setup.exe\n", "0".repeat(64));
        assert!(signed_by(key, sums.as_bytes(), sig));
        assert!(!signed_by(key, sums.replace('0', "1").as_bytes(), sig));
        assert!(!signed_by(key, sums.as_bytes(), "AAAA"));
        assert!(!signed_by("AAAA", sums.as_bytes(), sig));
        let p = pending("1.6.0", "Nebula_1.6.0_x64-setup.exe");
        assert!(expected_sum(&p, Some(sums.as_bytes()), key, Some(sig.as_bytes())).is_ok());
        // Con clave, sin firma no hay actualización.
        assert!(expected_sum(&p, Some(sums.as_bytes()), key, None).is_err());
    }

    /// Con una clave mal copiada, las apps no volverían a aceptar una actualización.
    #[test]
    fn the_key_that_goes_in_the_app_is_a_key() {
        assert!(UPDATE_KEY.trim().is_empty() || public_key(UPDATE_KEY).is_some());
    }
}
