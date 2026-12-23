// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

// Permiso de red local (Android 17 y posteriores). Sin él, las conexiones con otros equipos de la red
// (el PC que se controla o con el que se pasan los ajustes, un Prowlarr en casa…) se quedan sin
// respuesta. Se pide justo antes de necesitarlo; en los demás sistemas no hay nada que pedir.
import { invoke } from './transport.js';
import { t } from './i18n.svelte.js';
import { ui, ask } from './state.svelte.js';
import { isAndroid } from './platform.js';

let told = false;

/** Pide el permiso si falta y devuelve si se tiene. Si se ha denegado, explica dónde darlo: siempre
 *  que venga de un botón, y una sola vez si es algo automático (`auto`). */
export async function ensureLan({ auto = false } = {}) {
  if (!isAndroid) return true;
  let granted = true;
  try {
    granted = await invoke('local_network', { ask: true });
  } catch (e) {
    console.error(e);
  }
  if (granted || (auto && (told || ui.dialog))) return granted;
  told = true;
  const r = await ask({ title: t('mobile.lanTitle'), message: t('mobile.lanText'), confirmLabel: t('mobile.lanOpen'), icon: 'wifi' });
  if (r?.ok) invoke('open_app_settings').catch(console.error);
  return false;
}

/** Lo mismo, solo si `address` (una URL o un host) es de un equipo de la red local. */
export async function ensureLanFor(address) {
  return !isLan(address) || (await ensureLan());
}

/** Si una URL o un host es de un equipo de la red local. */
export function isLan(address) {
  let host = String(address ?? '').trim().toLowerCase().replace(/^[a-z][a-z0-9+.-]*:\/\//, '').replace(/[/?#].*$/, '').replace(/^.*@/, '');
  host = host.startsWith('[') ? host.slice(1).replace(/\].*$/, '') : host.replace(/^([^:]*):\d*$/, '$1');
  if (!host || host === 'localhost' || host === '::1' || host.startsWith('127.')) return false;
  if (host.includes(':')) return /^(fe[89ab]|f[cd])[0-9a-f]{0,2}:/.test(host);
  if (/^\d+(\.\d+){3}$/.test(host)) return /^(10|192\.168|169\.254|172\.(1[6-9]|2\d|3[01]))\./.test(host);
  // Un nombre sin puntos (nas) o con los sufijos de casa.
  return !host.includes('.') || /\.(local|lan|home|internal|home\.arpa)$/.test(host);
}

/** Si algo de lo que está activo en los ajustes usa la red local. */
export function usesLan(s) {
  const on = (list, key) => (list ?? []).filter((x) => x.enabled !== false).map((x) => x[key]);
  if (s.apiEnabled && s.apiLan) return true;
  return [...on(s.servers, 'host'), ...on(s.indexers, 'url'), ...on(s.rssFeeds, 'url'), ...on(s.finishActions, 'url')].filter(Boolean).some(isLan);
}
