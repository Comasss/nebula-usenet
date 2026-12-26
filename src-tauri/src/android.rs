// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Integración con Android. La parte nativa está en
//! gen/android/app/src/main/java/com/nebula/downloader/NebulaPlugin.kt: notificaciones, el
//! servicio que mantiene las descargas con la pantalla apagada, abrir carpetas y enlaces,
//! archivos .nzb abiertos desde otras apps, los permisos (archivos, red local y cámara) y el lector de
//! QR (QrScanner.kt).
use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::OnceLock;
use std::time::Duration;
use tauri::plugin::{Builder, PluginHandle, TauriPlugin};
use tauri::Wry;

static BRIDGE: OnceLock<PluginHandle<Wry>> = OnceLock::new();

pub fn plugin() -> TauriPlugin<Wry> {
    Builder::new("nebula")
        .setup(|_app, api| {
            let handle = api.register_android_plugin("com.nebula.downloader", "NebulaPlugin")?;
            let _ = BRIDGE.set(handle);
            Ok(())
        })
        .build()
}

/// Cómo está la ventana, que puede cerrarse y volver a abrirse con Nebula en marcha. Lo dice MainActivity.kt.
static WINDOW: AtomicI32 = AtomicI32::new(OPEN);
const OPEN: i32 = 0;
/// Se está abriendo o cerrando. Todo lo que se le pide a Android pasa por un buzón de ocho huecos (el de wry) que
/// vacía el hilo principal. Si está lleno justo cuando es ese hilo el que tiene que dejar algo en él, la app se
/// queda parada para siempre: mientras tanto no se le manda nada.
const BUSY: i32 = 2;

#[no_mangle]
pub extern "system" fn Java_com_nebula_downloader_WindowState_set(_env: *mut libc::c_void, _class: *mut libc::c_void, state: i32) {
    WINDOW.store(state, Ordering::SeqCst);
}

/// Si hay una interfaz a la que mandarle los eventos. Al abrirse otra vez, lo vuelve a pedir todo.
pub fn window_open() -> bool {
    WINDOW.load(Ordering::SeqCst) == OPEN
}

/// Espera a que la ventana acabe de abrirse o cerrarse.
async fn settled() {
    for _ in 0..600 {
        if WINDOW.load(Ordering::SeqCst) != BUSY {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Llama a un comando del plugin de Kotlin. Nunca desde el hilo principal de Android.
async fn call<T: DeserializeOwned>(cmd: &str, payload: serde_json::Value) -> Result<T, String> {
    let bridge = BRIDGE.get().ok_or_else(|| "Android bridge not ready".to_string())?;
    settled().await;
    bridge.run_mobile_plugin_async(cmd, payload).await.map_err(|e| e.to_string())
}

/// Para lo que no necesita respuesta: se lanza en segundo plano.
fn fire(cmd: &'static str, payload: serde_json::Value) {
    tauri::async_runtime::spawn(async move {
        if let Err(e) = call::<serde_json::Value>(cmd, payload).await {
            crate::lwarn!("Android {}: {}", cmd, e);
        }
    });
}

pub fn notify(title: &str, body: &str) {
    fire("showNotification", json!({ "title": title, "body": body }));
}

/// Mantiene (o retira) el servicio en primer plano mientras haya descargas activas. Se le dice a Android de una en
/// una y siempre lo último: varias a la vez, esperando a que se abra la ventana, llegarían en cualquier orden y el
/// servicio podría quedarse encendido sin descargas, o al revés.
pub fn keep_alive(active: bool, text: &str) {
    /// Lo que tiene que haber, y si alguien se lo está diciendo ya a Android.
    static STATE: Mutex<((bool, String), bool)> = Mutex::new(((false, String::new()), false));
    let next = (active, if active { text.to_string() } else { String::new() });
    {
        let mut st = STATE.lock();
        if st.0 == next {
            return;
        }
        st.0 = next;
        if std::mem::replace(&mut st.1, true) {
            return;
        }
    }
    tauri::async_runtime::spawn(async move {
        loop {
            settled().await;
            let now = STATE.lock().0.clone();
            if let Err(e) = call::<serde_json::Value>("keepAlive", json!({ "active": now.0, "text": now.1 })).await {
                crate::lwarn!("Android keepAlive: {}", e);
            }
            let mut st = STATE.lock();
            if st.0 == now {
                st.1 = false;
                return;
            }
        }
    });
}

pub fn open_path(path: &str) -> Result<(), String> {
    fire("openPath", json!({ "path": path }));
    Ok(())
}

pub fn move_to_back() {
    fire("moveToBack", json!({}));
}

pub fn haptic(kind: &str) {
    fire("haptic", json!({ "kind": kind }));
}

pub fn open_url(url: &str) -> Result<(), String> {
    fire("openUrl", json!({ "url": url }));
    Ok(())
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ApkInstall {
    started: bool,
    needs_permission: bool,
}

/// Abre el APK de una actualización con el instalador del sistema. Si Nebula aún no tiene permiso
/// para instalar apps, abre la pantalla de Ajustes donde se concede y lo indica.
pub async fn install_apk(path: &str) -> Result<crate::updater::InstallResult, String> {
    let r: ApkInstall = call("installApk", json!({ "path": path })).await?;
    Ok(crate::updater::InstallResult { started: r.started, needs_permission: r.needs_permission })
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Resume {
    files: Vec<String>,
    urls: Vec<String>,
    clipboard: String,
    errors: Vec<String>,
    more: bool,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ResumeInfo {
    /// .nzb abiertos o compartidos desde otra app (copiados a la carpeta de la app).
    pub files: Vec<String>,
    /// Enlaces compartidos con Nebula desde otra app.
    pub urls: Vec<String>,
    /// Texto del portapapeles, para buscar enlaces a NZB (solo si está activado).
    pub clipboard: String,
    /// Por qué no se ha podido leer algún archivo que se ha abierto con Nebula.
    pub errors: Vec<String>,
    /// Si Nebula puede escribir en el almacenamiento compartido (Descargas…).
    pub storage: bool,
    /// Aún se está copiando algún archivo: hay que volver a preguntar.
    pub more: bool,
}

/// La app vuelve a primer plano: archivos pendientes, portapapeles y permiso de almacenamiento.
pub async fn resume(read_clipboard: bool) -> ResumeInfo {
    let r: Resume = call("resume", json!({ "clipboard": read_clipboard })).await.unwrap_or_default();
    ResumeInfo { files: r.files, urls: r.urls, clipboard: r.clipboard, errors: r.errors, storage: storage_access().await, more: r.more }
}

#[derive(Default, Deserialize)]
struct Granted {
    granted: bool,
}

pub async fn storage_access() -> bool {
    call::<Granted>("storageAccess", json!({})).await.map(|g| g.granted).unwrap_or(false)
}

/// Abre la pantalla del sistema para dar acceso a los archivos (o pide el permiso clásico).
pub async fn request_storage_access() -> bool {
    call::<Granted>("requestStorageAccess", json!({})).await.map(|g| g.granted).unwrap_or(false)
}

/// Si Nebula puede hablar con otros equipos de la red local (Android 17 y posteriores piden permiso
/// para ello). Con `ask`, lo pide si falta y espera a que se conteste.
pub async fn local_network(ask: bool) -> Result<bool, String> {
    call::<Granted>("localNetwork", json!({ "ask": ask })).await.map(|g| g.granted)
}

/// Si se puede usar la cámara. Si falta el permiso, lo pide y espera a que se conteste.
pub async fn camera_access() -> Result<bool, String> {
    call::<Granted>("cameraAccess", json!({})).await.map(|g| g.granted)
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Scanned {
    content: Option<String>,
}

/// Lee un QR con la cámara. Devuelve su texto, o nada si se cancela con [`cancel_scan`].
pub async fn scan_qr() -> Result<Option<String>, String> {
    call::<Scanned>("scanQr", json!({})).await.map(|s| s.content)
}

pub fn cancel_scan() {
    fire("cancelScan", json!({}));
}

/// Abre la ficha de Nebula en los ajustes de Android, donde se cambian sus permisos.
pub fn open_app_settings() {
    fire("openAppSettings", json!({}));
}

/// El modelo del móvil («Pixel 9», «SM-S931B»…).
pub fn model() -> Option<String> {
    let mut buf = [0u8; libc::PROP_VALUE_MAX as usize];
    let len = unsafe { libc::__system_property_get(c"ro.product.model".as_ptr(), buf.as_mut_ptr().cast()) };
    let name = String::from_utf8_lossy(buf.get(..usize::try_from(len).ok()?)?).trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// Carpeta de las bibliotecas nativas del APK, donde también van 7-Zip y par2 (lib7zz.so y
/// libpar2.so). Es la carpeta de este mismo .so, que Android extrae al instalar la app.
pub fn native_lib_dir() -> PathBuf {
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    let addr = native_lib_dir as *const libc::c_void;
    if unsafe { libc::dladdr(addr, &mut info) } != 0 && !info.dli_fname.is_null() {
        let file = unsafe { std::ffi::CStr::from_ptr(info.dli_fname) }.to_string_lossy().to_string();
        if let Some(dir) = Path::new(&file).parent() {
            return dir.to_path_buf();
        }
    }
    PathBuf::from(".")
}

/// Antes de arrancar: certificados para TLS y carpeta temporal para los procesos hijos.
pub fn prepare(data: &Path) {
    let _ = std::fs::create_dir_all(data);
    // OpenSSL (incluido en la app) no conoce el almacén de certificados de Android: se juntan
    // los del sistema en un archivo PEM y se le indica con SSL_CERT_FILE.
    let bundle = data.join("cacerts.pem");
    let mut pem = Vec::new();
    for dir in ["/apex/com.android.conscrypt/cacerts", "/system/etc/security/cacerts"] {
        let Ok(rd) = std::fs::read_dir(dir) else { continue };
        for entry in rd.flatten() {
            if let Ok(data) = std::fs::read(entry.path()) {
                pem.extend_from_slice(&data);
                pem.push(b'\n');
            }
        }
        if !pem.is_empty() {
            break;
        }
    }
    if !pem.is_empty() && std::fs::write(&bundle, &pem).is_ok() {
        std::env::set_var("SSL_CERT_FILE", &bundle);
    }
    let tmp = data.join("tmp");
    let _ = std::fs::create_dir_all(&tmp);
    std::env::set_var("TMPDIR", &tmp);
}
