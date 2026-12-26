<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // Una clave que se puede enseñar, copiar y cambiar por otra.
  import { t } from '../lib/i18n.svelte.js';
  import { copy } from '../lib/settingsForm.js';
  import Icon from './Icon.svelte';

  let { value, shown = $bindable(false), onrenew } = $props();
</script>

<input class="input key" readonly type={shown ? 'text' : 'password'} {value} onfocus={(e) => e.target.select()} />
<button class="btn ghost sm icon" onclick={() => (shown = !shown)} aria-label={t('common.showApiKey')} title={t('common.showApiKey')}><Icon name={shown ? 'eye-off' : 'eye'} size={14} /></button>
<button class="btn ghost sm icon" onclick={() => copy(value)} aria-label={t('api.copy')} title={t('api.copy')}><Icon name="copy" size={14} /></button>
<button class="btn sm" onclick={onrenew}><Icon name="refresh" size={13} /> {t('api.regenerate')}</button>

<style>
  .key { width: 230px; height: 32px; font-family: var(--mono); font-size: 12px; }
  .icon { width: 32px; padding: 0; justify-content: center; }
  @media (max-width: 720px) {
    .key { flex: 1; width: auto; min-width: 0; }
  }
</style>
