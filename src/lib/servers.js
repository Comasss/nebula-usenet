// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

import { newId } from './id.js';
import { t } from './i18n.svelte.js';

/** Un servidor NNTP nuevo, con los valores habituales. */
export function blankServer(extra) {
  return {
    id: newId(),
    name: '',
    host: '',
    port: 563,
    ssl: true,
    verifyCert: true,
    username: '',
    password: '',
    passwordEnc: '',
    connections: 10,
    priority: 0,
    enabled: true,
    optional: false,
    retentionDays: 0,
    pipelining: 2,
    ...extra,
  };
}

/** Arregla lo que se cuela al pegar los datos de un servidor (espacios, `nntps://`, `host:puerto`) y dice
 *  qué falta: el texto del error, o '' si se puede usar. */
export function tidyServer(s) {
  s.host = s.host.trim().replace(/^[a-z]+:\/\//i, '').replace(/\/.*$/, '');
  const pasted = /^([^:]+):(\d+)$/.exec(s.host);
  if (pasted) [s.host, s.port] = [pasted[1], Number(pasted[2])];
  s.username = s.username.trim();
  s.name = s.name.trim();
  if (!s.host) return t('server.hostRequired');
  s.port = s.port === '' || s.port == null ? (s.ssl ? 563 : 119) : Number(s.port);
  if (!Number.isInteger(s.port) || s.port < 1 || s.port > 65535) return t('server.badPort');
  s.priority = Math.max(0, Math.round(Number(s.priority) || 0));
  s.retentionDays = Math.max(0, Math.round(Number(s.retentionDays) || 0));
  return '';
}
