// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Utilidades del sistema que no necesitan interfaz.
use std::ffi::OsString;
use std::path::Path;

/// Espacio libre para el usuario en el disco de `path` (o de su primera carpeta que exista).
#[cfg(windows)]
pub fn disk_free(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut p = path.to_path_buf();
    while !p.exists() {
        p = p.parent()?.to_path_buf();
    }
    let wide: Vec<u16> = p.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut avail: u64 = 0;
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, std::ptr::null_mut(), std::ptr::null_mut()) };
    if ok == 0 {
        None
    } else {
        Some(avail)
    }
}

#[cfg(unix)]
pub fn disk_free(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let mut p = path.to_path_buf();
    while !p.exists() {
        p = p.parent()?.to_path_buf();
    }
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some(st.f_bavail as u64 * st.f_frsize as u64)
}

#[cfg(not(any(windows, unix)))]
pub fn disk_free(_path: &Path) -> Option<u64> {
    None
}

/// Lo que hay que cambiar en el entorno para lanzar un programa que no es de Nebula. Dentro de una AppImage,
/// LD_LIBRARY_PATH y otras variables apuntan a las bibliotecas que lleva dentro, y con ellas muchos programas del
/// sistema (el gestor de archivos, un script…) no arrancan. Devuelve cada variable con su valor bueno, o `None`
/// si hay que quitarla.
pub fn outside_env() -> Vec<(OsString, Option<OsString>)> {
    match std::env::var("APPDIR") {
        Ok(dir) if dir.len() > 1 => without_paths_in(&dir, std::env::vars_os()),
        _ => Vec::new(),
    }
}

fn without_paths_in(dir: &str, vars: impl Iterator<Item = (OsString, OsString)>) -> Vec<(OsString, Option<OsString>)> {
    let own = |p: &str| p == dir || p.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/'));
    vars.filter(|(k, _)| k != "APPDIR")
        .filter_map(|(k, v)| {
            let text = v.to_str()?;
            if !text.split(':').any(own) {
                return None;
            }
            let rest: Vec<&str> = text.split(':').filter(|p| !p.is_empty() && !own(p)).collect();
            Some((k, (!rest.is_empty()).then(|| rest.join(":").into())))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appimage_env() {
        let vars = [
            ("LD_LIBRARY_PATH", "/tmp/.mount_Neb/usr/lib:/tmp/.mount_Neb/usr/lib/x86_64-linux-gnu"),
            ("PATH", "/tmp/.mount_Neb/usr/bin:/usr/local/bin:/usr/bin"),
            ("XDG_DATA_DIRS", "/tmp/.mount_Neb/usr/share::/usr/share"),
            ("APPDIR", "/tmp/.mount_Neb"),
            ("OTRA", "/tmp/.mount_Nebula2/x"),
            ("HOME", "/home/u"),
        ];
        let out = without_paths_in("/tmp/.mount_Neb", vars.into_iter().map(|(k, v)| (k.into(), v.into())));
        assert_eq!(
            out,
            vec![
                ("LD_LIBRARY_PATH".into(), None),
                ("PATH".into(), Some("/usr/local/bin:/usr/bin".into())),
                ("XDG_DATA_DIRS".into(), Some("/usr/share".into())),
            ]
        );
    }
}
