// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

import { toast } from './state.svelte.js';

/** Copia un texto. Por http en la red local el navegador no da acceso al portapapeles: se hace a la
 *  antigua. Devuelve si se ha copiado; si no, lo dice. */
export async function copyText(text) {
  try {
    if (navigator.clipboard && window.isSecureContext) {
      await navigator.clipboard.writeText(text);
      return true;
    }
    const at = document.activeElement;
    const ta = Object.assign(document.createElement('textarea'), { value: text });
    ta.style.cssText = 'position: fixed; opacity: 0;';
    // Dentro de la ventana abierta, si la hay: fuera de ella no puede coger el foco.
    (at?.closest('[role="dialog"]') ?? document.body).append(ta);
    ta.select();
    const ok = document.execCommand('copy');
    ta.remove();
    at?.focus?.({ preventScroll: true });
    if (!ok) throw new Error('copy');
    return true;
  } catch (e) {
    toast('error', String(e?.message ?? e));
    return false;
  }
}
