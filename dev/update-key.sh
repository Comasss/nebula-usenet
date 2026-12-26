#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

# La clave que firma las actualizaciones (docs/RELEASING.md). La mitad pública está en
# src-tauri/update-key.pub y va dentro de las apps; la privada es el secreto UPDATE_SIGNING_KEY de
# GitHub, que llega aquí en SIGNING_KEY.
#
#   dev/update-key.sh              comprueba que las dos mitades son de la misma clave
#   dev/update-key.sh <archivo>    y además lo firma, en <archivo>.sig
#
# Con PUBLISHES=true se va a publicar, y entonces no puede faltar ninguna de las dos.
set -euo pipefail

public=$(tr -d '[:space:]' < "$(dirname "$0")/../src-tauri/update-key.pub")

if [ -z "${SIGNING_KEY:-}" ]; then
  if [ -z "$public" ]; then
    echo "::warning::Las versiones no van firmadas: faltan el secreto UPDATE_SIGNING_KEY y src-tauri/update-key.pub (docs/RELEASING.md)"
  elif [ "${PUBLISHES:-}" = true ]; then
    echo "::error::Falta el secreto UPDATE_SIGNING_KEY: ninguna app aceptaría esta versión sin su firma (docs/RELEASING.md)"
    exit 1
  else
    echo "::warning::Falta el secreto UPDATE_SIGNING_KEY: desde aquí no se podría publicar (docs/RELEASING.md)"
  fi
  exit 0
fi

dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
umask 077

# Se saca lo que hay entre las líneas BEGIN y END, así que da igual si al pegarla se perdieron los saltos de línea.
printf '%s' "$SIGNING_KEY" | sed 's/-----[A-Z ]*-----//g' | tr -d '[:space:]' | base64 -d > "$dir/key" 2>/dev/null || true
openssl pkey -inform DER -in "$dir/key" -pubout -outform DER -out "$dir/pub" 2>/dev/null || true
# Una clave pública Ed25519 en DER son estos 12 bytes y los 32 de la clave.
if [ "$(head -c 12 "$dir/pub" 2>/dev/null | od -An -tx1 | tr -d ' \n')" != 302a300506032b6570032100 ]; then
  echo "::error::UPDATE_SIGNING_KEY no es una clave privada Ed25519: tiene que ser todo lo que hay en nebula-update.pem (docs/RELEASING.md)"
  exit 1
fi
mine=$(tail -c 32 "$dir/pub" | base64 -w0)
if [ "$public" != "$mine" ]; then
  echo "::error::src-tauri/update-key.pub no es la mitad pública de UPDATE_SIGNING_KEY. Si la clave buena es la del secreto, el archivo tiene que decir: $mine"
  exit 1
fi

if [ $# -gt 0 ]; then
  openssl pkeyutl -sign -rawin -keyform DER -inkey "$dir/key" -in "$1" -out "$dir/sig"
  openssl pkeyutl -verify -rawin -pubin -keyform DER -inkey "$dir/pub" -in "$1" -sigfile "$dir/sig"
  base64 -w0 "$dir/sig" > "$1.sig"
fi
echo "::notice::La clave de las actualizaciones está bien puesta: $mine"
