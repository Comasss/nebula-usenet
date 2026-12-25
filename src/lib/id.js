// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

/** Id único (32 cifras hexadecimales). `crypto.randomUUID` no vale: solo existe con HTTPS o en localhost, y
 *  nebula-server se abre casi siempre por la IP del equipo. */
export function newId() {
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, '0')).join('');
}
