# SPDX-License-Identifier: AGPL-3.0-only
# Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

# Las versiones de par2cmdline-turbo y 7-Zip que reparte Nebula, en un solo sitio. Lo leen con
# `. dev/tools.sh` dev/desktop-tools.sh (Linux y macOS), build-native-tools.sh (Android) y el Dockerfile.
#
# Cada versión va con el commit de su etiqueta: git comprueba que lo que llega es ese código y no otro,
# aunque alguien mueva la etiqueta.
#
# En Windows van los ejecutables que publican sus autores (src-tauri/bin/README.md). Al cambiar de
# versión hay que ponerlos a la vez, y también NOTICE; una prueba de nebula-core mira que coincidan.
PAR2_VERSION=1.5.0
PAR2_COMMIT=3e60f6fcfed52bf257e79c46deae616cb6135d59
SEVENZIP_VERSION=26.06
SEVENZIP_COMMIT=d3296e39e1f1f92c7b41c0c3848e65640428d42d

# source_of <par2|7zip> <carpeta>: deja ahí el código fuente (si ya está, no hace nada).
source_of() {
  case "$1" in
    par2) _repo=https://github.com/animetosho/par2cmdline-turbo.git _commit=$PAR2_COMMIT ;;
    7zip) _repo=https://github.com/ip7z/7zip.git _commit=$SEVENZIP_COMMIT ;;
    *) echo "source_of: $1" >&2; return 1 ;;
  esac
  [ "$(git -C "$2" rev-parse --verify -q HEAD 2>/dev/null)" = "$_commit" ] && return 0
  rm -rf "$2"
  git init -q "$2" \
    && git -C "$2" fetch -q --depth 1 "$_repo" "$_commit" \
    && git -C "$2" -c advice.detachedHead=false checkout -q "$_commit"
}
