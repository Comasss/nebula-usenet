// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

// Lo que hay abierto por encima de la página, de abajo arriba: ventanas, desplegables y hojas. Escape y
// el botón Atrás de Android cierran solo lo de encima; con un oyente en cada componente, el mismo Escape
// que cerraba un desplegable cerraba también el formulario que lo contenía.
const open = [];

/** Apunta una capa. `close` la cierra (no hace nada si no se puede cerrar así). Devuelve cómo quitarla. */
export function pushLayer(close) {
  const me = { close };
  open.push(me);
  return () => {
    const i = open.indexOf(me);
    if (i >= 0) open.splice(i, 1);
  };
}

/** Cierra la capa de encima. Devuelve si había alguna. */
export function closeTopLayer() {
  const top = open.at(-1);
  top?.close?.();
  return !!top;
}

window.addEventListener('keydown', (e) => {
  if (e.key !== 'Escape' || e.isComposing || e.defaultPrevented) return;
  if (closeTopLayer()) e.preventDefault();
});

const FOCUSABLE = 'a[href], button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])';

/** Acción para una ventana: coge el foco al abrirse, no deja que Tab se vaya a lo de detrás y lo devuelve
 *  al cerrarse a donde estaba. El elemento tiene que llevar tabindex="-1". */
export function holdFocus(node) {
  const before = document.activeElement;
  const frame = requestAnimationFrame(() => {
    if (!node.contains(document.activeElement)) node.focus({ preventScroll: true });
  });
  function key(e) {
    if (e.key !== 'Tab') return;
    const items = [...node.querySelectorAll(FOCUSABLE)].filter((x) => x.getClientRects().length);
    const [first, last] = [items[0], items.at(-1)];
    const at = document.activeElement;
    if (!first) e.preventDefault();
    else if (e.shiftKey && (at === first || at === node)) {
      e.preventDefault();
      last.focus();
    } else if (!e.shiftKey && at === last) {
      e.preventDefault();
      first.focus();
    }
  }
  node.addEventListener('keydown', key);
  return {
    destroy() {
      cancelAnimationFrame(frame);
      node.removeEventListener('keydown', key);
      const at = document.activeElement;
      if (before?.isConnected && (!at || at === document.body || node.contains(at))) before.focus?.({ preventScroll: true });
    },
  };
}
