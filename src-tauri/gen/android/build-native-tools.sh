#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

# Compila 7-Zip (7zz) y par2cmdline-turbo para Android (arm64) con el NDK y los deja como
# bibliotecas nativas del APK: lib7zz.so y libpar2.so. Android solo deja ejecutar programas
# que estén en la carpeta de bibliotecas de la app, por eso llevan ese nombre.
#
# Uso: NDK_HOME=/ruta/al/ndk ./build-native-tools.sh   (lo ejecuta el workflow de GitHub)
# Las versiones están en dev/tools.sh.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
. "$HERE/../../../dev/tools.sh"
API=24

NDK="${NDK_HOME:-${ANDROID_NDK_HOME:-}}"
[ -d "$NDK" ] || { echo "Falta NDK_HOME" >&2; exit 1; }
TC="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
CC="$TC/aarch64-linux-android$API-clang"
CXX="$TC/aarch64-linux-android$API-clang++"
STRIP="$TC/llvm-strip"

OUT="$HERE/app/src/main/jniLibs/arm64-v8a"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$OUT"
JOBS="$(nproc)"

# ---- 7-Zip ----
echo "::group::7-Zip $SEVENZIP_VERSION"
source_of 7zip "$WORK/7z"
# El NDK no tiene libpthread aparte (va dentro de libc): una vacía para que enlace.
mkdir -p "$WORK/stub"
"$TC/llvm-ar" rc "$WORK/stub/libpthread.a"
(
  cd "$WORK/7z/CPP/7zip/Bundles/Alone2"
  make -j"$JOBS" -f ../../cmpl_clang_arm64.mak \
    CC="$CC" CXX="$CXX" \
    CFLAGS_WARN_WALL="-Wall" \
    LDFLAGS_STATIC_2="-L$WORK/stub -static-libstdc++"
)
SEVENZ="$(find "$WORK/7z/CPP/7zip/Bundles/Alone2" -type f -name 7zz | head -1)"
[ -n "$SEVENZ" ] || { echo "No se generó 7zz" >&2; exit 1; }
cp "$SEVENZ" "$OUT/lib7zz.so"
echo "::endgroup::"

# ---- par2cmdline-turbo ----
echo "::group::par2cmdline-turbo $PAR2_VERSION"
source_of par2 "$WORK/par2"
(
  cd "$WORK/par2"
  ./automake.sh
  # libtool descarta -static-libstdc++ si va en LDFLAGS y par2 acababa pidiendo libc++_shared.so,
  # que no está en el móvil: va dentro del propio compilador para que llegue al enlazado.
  ./configure --host=aarch64-linux-android CC="$CC" CXX="$CXX -static-libstdc++" AR="$TC/llvm-ar" RANLIB="$TC/llvm-ranlib" \
    LDFLAGS="-static-libstdc++"
  # El Makefile añade -lstdc++, que en el NDK apunta a la libc++ compartida: fuera.
  sed -i 's/ -lstdc++//g' Makefile
  make -j"$JOBS" LDFLAGS="-static-libstdc++" CXXLD="$CXX -static-libstdc++"
)
cp "$WORK/par2/par2" "$OUT/libpar2.so"
echo "::endgroup::"

"$STRIP" "$OUT/lib7zz.so" "$OUT/libpar2.so"
# Solo pueden depender de bibliotecas del sistema Android.
for f in "$OUT/lib7zz.so" "$OUT/libpar2.so"; do
  needed="$("$TC/llvm-readelf" -d "$f" | grep NEEDED || true)"
  echo "$f:"; echo "$needed"
  if echo "$needed" | grep -vE '\[(libc|libm|libdl|liblog)\.so\]' | grep -q NEEDED; then
    echo "$f depende de una biblioteca que no viene con Android" >&2; exit 1
  fi
done
chmod 755 "$OUT/lib7zz.so" "$OUT/libpar2.so"
file "$OUT"/*.so || true
ls -la "$OUT"
