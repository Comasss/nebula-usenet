// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

// Mueve un elemento al final de <body>. Las hojas y menús flotantes se pintan así por encima de
// todo (la barra de navegación incluida) aunque su componente esté dentro de un contexto de
// apilamiento (un z-index, un transform o un filtro de un antecesor).
export function portal(node) {
  document.body.appendChild(node);
  return {
    destroy() {
      node.remove();
    },
  };
}
