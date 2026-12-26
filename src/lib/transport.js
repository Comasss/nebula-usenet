// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

// Capa de transporte única entre la interfaz y el motor. Toda la interfaz llama al motor con
// `invoke(comando, args)` y escucha sus eventos con `listen(evento, handler)` desde aquí, nunca
// directamente desde @tauri-apps/api. El camino se elige al cargar:
// - Dentro de la app (Tauri): el IPC de Tauri.
// - En un navegador contra nebula-server: `POST /api/v1/invoke/<comando>` y un WebSocket con
//   los eventos (`/api/v1/events`), que se reconecta solo.
// En los dos casos el handler de `listen` recibe `{ event, payload }`, `listen` devuelve una
// promesa con la función para dejar de escuchar e `invoke` falla con el texto del error.
import { invoke as tauriInvoke } from '@tauri-apps/api/core';
import { listen as tauriListen } from '@tauri-apps/api/event';

/** Si la interfaz corre dentro de la app (Tauri) y no en un navegador. */
export const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

/** Estado de la sesión en el navegador: `needsAuth` se activa si el servidor pide entrar. `onLink(hay)`
 *  avisa al perder el servidor y al recuperarlo, y `unreachable()` da el texto para ese error. */
export const session = { needsAuth: false, onAuthNeeded: null, onLink: null, unreachable: null };

/** Llama a un comando del motor. Devuelve una promesa con su resultado (o su error, un texto). */
export function invoke(cmd, args, options) {
  return isTauri ? tauriInvoke(cmd, args, options) : httpInvoke(cmd, args, options);
}

/** Escucha un evento del motor ("queue", "history", "log"…). */
export function listen(event, handler) {
  return isTauri ? tauriListen(event, handler) : wsListen(event, handler);
}

// ---- Navegador (nebula-server) ----

async function httpInvoke(cmd, args, options) {
  const raw = args instanceof Uint8Array || args instanceof ArrayBuffer;
  const headers = { ...(options?.headers ?? {}) };
  if (!raw) headers['content-type'] = 'application/json';
  let res;
  try {
    res = await fetch(`api/v1/invoke/${encodeURIComponent(cmd)}`, {
      method: 'POST',
      headers,
      credentials: 'same-origin',
      body: raw ? args : JSON.stringify(args ?? {}),
    });
  } catch (e) {
    throw session.unreachable?.() ?? String(e?.message ?? e);
  }
  if (res.status === 401) authNeeded();
  const text = await res.text();
  let data = null;
  try {
    data = text ? JSON.parse(text) : null;
  } catch {
    data = text;
  }
  if (!res.ok) throw data?.error ?? (typeof data === 'string' && data ? data : `HTTP ${res.status}`);
  return data;
}

/** Petición de acceso (entrar, salir, crear el usuario). Con cabecera JSON: sin ella el servidor cree que
 *  la manda otra web. Falla con el texto del error. */
export async function authPost(what, body) {
  const res = await fetch(`api/v1/auth/${what}`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    credentials: 'same-origin',
    body: JSON.stringify(body ?? {}),
  }).catch((e) => {
    throw session.unreachable?.() ?? String(e?.message ?? e);
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw data.error ?? `HTTP ${res.status}`;
  return data;
}

function authNeeded() {
  if (session.needsAuth) return;
  session.needsAuth = true;
  session.onAuthNeeded?.();
}

const handlers = new Map();
let socket = null;
let asking = false;
let retry = 0;
let retryTimer = null;

async function connect() {
  if (socket || asking || !handlers.size || session.needsAuth) return;
  // Los eventos llevan un token que solo puede leer esta página (la cookie la manda cualquiera).
  asking = true;
  const status = await fetch('api/v1/auth', { credentials: 'same-origin', cache: 'no-store' })
    .then((r) => r.json())
    .catch(() => null);
  asking = false;
  if (!status) return again();
  if (!status.user) return authNeeded();
  const url = new URL('api/v1/events', location.href);
  url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
  url.searchParams.set('token', status.eventsToken ?? '');
  const ws = new WebSocket(url);
  socket = ws;
  ws.onopen = () => {
    session.onLink?.(true);
    retry = 0;
    // Lo que haya pasado mientras no se escuchaba se ha perdido: la interfaz vuelve a pedirlo todo.
    dispatch('reconnected', null);
  };
  ws.onmessage = (m) => {
    try {
      const { event, payload } = JSON.parse(m.data);
      dispatch(event, payload ?? null);
    } catch {
      /* mensaje no válido: se ignora */
    }
  };
  ws.onclose = () => {
    if (socket !== ws) return;
    socket = null;
    again();
  };
}

/** Vuelve a conectar, cada vez más despacio (hasta 10 s). A la segunda, se avisa de que no hay servidor. */
function again() {
  if (!handlers.size || session.needsAuth) return;
  if (retry > 0) session.onLink?.(false);
  clearTimeout(retryTimer);
  retryTimer = setTimeout(connect, Math.min(10000, 500 * 2 ** retry++));
}

function dispatch(event, payload) {
  for (const h of handlers.get(event) ?? []) {
    try {
      h({ event, payload });
    } catch (e) {
      console.error(e);
    }
  }
}

/** Vuelve a abrir los eventos (tras entrar). */
export function reconnectEvents() {
  const old = socket;
  socket = null;
  old?.close();
  clearTimeout(retryTimer);
  connect();
}

function wsListen(event, handler) {
  if (!handlers.has(event)) handlers.set(event, new Set());
  handlers.get(event).add(handler);
  connect();
  return Promise.resolve(() => handlers.get(event)?.delete(handler));
}
