# par2 y 7-Zip para Windows

Son los ejecutables que publican sus autores, sin tocar. Nebula los lleva dentro de su `.exe`, los deja en la carpeta de datos (`src-tauri/src/tools.rs`) y los usa como programas aparte.

| Archivo | De dónde sale | SHA-256 |
| --- | --- | --- |
| `par2.exe` | [par2cmdline-turbo-1.5.0-win-x64.zip](https://github.com/animetosho/par2cmdline-turbo/releases/tag/v1.5.0) | `36ce11d92c895a552485ba8cb1ad4b92ca62a00333f1aa6308daafbc371e69e9` |
| `7z.exe` | [7z2606-x64.exe](https://github.com/ip7z/7zip/releases/tag/26.06) | `dc0493429fe28136fcb177a0e77c9875cbb3b0bff5f2f8eeba4df302e98cef76` |
| `7z.dll` | [7z2606-x64.exe](https://github.com/ip7z/7zip/releases/tag/26.06) | `500db9eb17f3c21b729ba41dd02ecfe1823da05028c7e4ba129084cc74cc364e` |

Sus licencias están en [`licenses/`](../../licenses) y su código fuente exacto, en [`NOTICE`](../../NOTICE). La versión tiene que ser la de [`dev/tools.sh`](../../dev/tools.sh), que es la que se compila para los demás sistemas: `cargo test -p nebula-core --test tools` mira que coincidan, también con esta tabla.

Los de Linux y macOS (`nebula-par2-*`, `nebula-7zz-*`) los deja aquí `dev/desktop-tools.sh` y no van en git.
