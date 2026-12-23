// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! La clave que cifra las contraseñas, en el llavero del sistema: el Llavero en macOS y el
//! Secret Service (GNOME Keyring, KWallet) en Linux. Si no hay llavero o falla, el motor sigue
//! usando el archivo `secret.key` de la carpeta de datos.
use base64::Engine as _;
use nebula_core::secrets::KeyStore;

const SERVICE: &str = "Nebula";
const ACCOUNT: &str = "secret-key";

struct Keychain;

impl Keychain {
    fn entry() -> Result<keyring::Entry, String> {
        keyring::Entry::new(SERVICE, ACCOUNT).map_err(|e| e.to_string())
    }
}

impl KeyStore for Keychain {
    fn get(&self) -> Result<Option<Vec<u8>>, String> {
        match Self::entry()?.get_password() {
            Ok(s) => base64::engine::general_purpose::STANDARD.decode(s).map(Some).map_err(|e| e.to_string()),
            Err(keyring::Error::NoEntry) => Ok(None),
            // Bloqueado, sin permiso, sin servicio…: puede que la clave esté y no se vea ahora.
            Err(e) => {
                crate::lwarn!("{}", t!("log.keychainFailed", error = e));
                Err(e.to_string())
            }
        }
    }

    fn set(&self, key: &[u8]) -> bool {
        let Ok(e) = Self::entry() else { return false };
        e.set_password(&base64::engine::general_purpose::STANDARD.encode(key)).is_ok()
    }
}

/// Usar el llavero del sistema, salvo con una carpeta de datos propia (NEBULA_DATA_DIR): esas
/// instancias de prueba no deben compartir ni pisar la clave de la instalación normal.
pub fn install() {
    if std::env::var_os("NEBULA_DATA_DIR").is_none() {
        nebula_core::secrets::set_key_store(Box::new(Keychain));
    }
}
