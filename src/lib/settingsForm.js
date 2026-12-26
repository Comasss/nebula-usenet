// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

// Lo que comparten las secciones de Configuración (src/views/settings).
import { t } from './i18n.svelte.js';
import { copyText } from './clipboard.js';
import { saveSettings, toast } from './state.svelte.js';

/** Para guardar un ajuste cuando cambia su control: `onchange={set('animations')}`. */
export const set = (key) => (v) => saveSettings({ [key]: v });

/** Lo que hay en un apartado recogido, para su descripción. */
export const more = (...keys) => keys.map((k) => t(k)).join(' · ');

export async function copy(text) {
  if (await copyText(text)) toast('success', t('api.copied'), 2500);
}
