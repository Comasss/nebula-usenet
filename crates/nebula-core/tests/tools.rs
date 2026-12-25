// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! par2 y 7-Zip se compilan con las versiones de `dev/tools.sh`, pero en Windows van los ejecutables de sus
//! autores y las versiones se nombran también en NOTICE: que no se cambie una cosa y se olvide la otra.
use sha2::{Digest, Sha256};
use std::path::Path;

fn read(file: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(file);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {}", path.display(), e))
}

fn text(file: &str) -> String {
    String::from_utf8(read(file)).unwrap()
}

#[test]
fn the_same_versions_everywhere() {
    let sh = text("dev/tools.sh");
    let var = |name: &str| sh.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix('=')).unwrap_or_else(|| panic!("falta {name}")).trim().to_string();
    let (par2, zip) = (var("PAR2_VERSION"), var("SEVENZIP_VERSION"));

    // Lo que dicen los propios ejecutables.
    let has = |file: &str, what: &[u8]| read(&format!("src-tauri/bin/{file}")).windows(what.len()).any(|w| w == what);
    assert!(has("par2.exe", format!("par2cmdline-turbo version {par2}").as_bytes()), "par2.exe no es {par2}");
    let wide: Vec<u8> = zip.encode_utf16().flat_map(u16::to_le_bytes).collect();
    assert!(has("7z.exe", &wide) && has("7z.dll", &wide), "7z.exe o 7z.dll no son {zip}");

    // De dónde sale cada uno y su suma.
    let readme = text("src-tauri/bin/README.md");
    for file in ["par2.exe", "7z.exe", "7z.dll"] {
        let sum: String = Sha256::digest(read(&format!("src-tauri/bin/{file}"))).iter().map(|b| format!("{b:02x}")).collect();
        assert!(readme.contains(&sum), "falta la suma de {file} en src-tauri/bin/README.md: {sum}");
    }

    // La licencia pide decir dónde está el código de la versión que se reparte.
    let notice = text("NOTICE");
    for what in [format!("7-Zip {zip},"), format!("7zip/tree/{zip}"), format!("par2cmdline-turbo {par2}:"), format!("par2cmdline-turbo/tree/v{par2}")] {
        assert!(notice.contains(&what), "falta en NOTICE: {what}");
    }
    let gradle = text("src-tauri/gen/android/app/build.gradle.kts");
    let zxing = gradle.lines().find_map(|l| l.split_once("io.github.zxing-cpp:android:")?.1.split_once('"')).unwrap().0;
    assert!(notice.contains(&format!("zxing-cpp/tree/v{zxing}")), "falta en NOTICE: zxing-cpp {zxing}");
}
