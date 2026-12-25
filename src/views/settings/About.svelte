<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  import { t, th } from '../../lib/i18n.svelte.js';
  import { isDesktopApp, isServer, openUrl } from '../../lib/platform.js';
  import { call } from '../../lib/remote.svelte.js';
  import { ui } from '../../lib/state.svelte.js';
  import Icon from '../../components/Icon.svelte';
  import LicenseDialog from '../../components/LicenseDialog.svelte';

  // Autoría: las versiones modificadas tienen que conservarla, con su enlace (NOTICE, apartado 1).
  const AUTHOR = { text: 'Nebula Usenet © 2026 Genis', url: 'https://github.com/Comasss/nebula-usenet' };
  // El código de esta versión. Si repartes una modificada, o la ofreces por la red, pon aquí el del tuyo.
  const SOURCE_URL = AUTHOR.url;
  let license = $state(false);
</script>

{#if license}
  <LicenseDialog onclose={() => (license = false)} />
{/if}

<div class="card about">
  <div class="brand">
    <div class="logo-big"><Icon name="download" size={26} stroke={2.4} /></div>
    <div>
      <div class="app-name grad-text">Nebula</div>
      <div class="muted">{t('settings.version', { version: ui.info?.version })}</div>
    </div>
  </div>
  {#if isServer}
    <p class="muted data-path"><Icon name="folder" size={13} /> <code class="selectable">{ui.info?.dataDir}</code></p>
  {/if}
  <p class="legal">
    <button type="button" class="author" onclick={() => openUrl(AUTHOR.url)}>{AUTHOR.text}</button><br />
    {t('settings.license.notice')}
  </p>
  <div class="links">
    <button class="btn sm" onclick={() => openUrl(SOURCE_URL)}><Icon name="external" size={14} /> {t('settings.license.source')}</button>
    <button class="btn sm" onclick={() => (license = true)}><Icon name="book" size={14} /> {t('settings.license.view')}</button>
    {#if isDesktopApp}
      <button class="btn sm" onclick={() => call('open_path', { path: ui.info.dataDir })}><Icon name="folder" size={14} /> {t('settings.dataDir')}</button>
      <button class="btn sm" onclick={() => call('open_path', { path: ui.info.logDir })}><Icon name="logs" size={14} /> {t('settings.logsDir')}</button>
    {/if}
  </div>
  <p class="legal">{@html th('settings.legal')}</p>
</div>

<style>
  code { font-family: var(--mono); font-size: 12px; }
  .about { padding: 20px; }
  .brand { display: flex; align-items: center; gap: 16px; }
  .logo-big { width: 56px; height: 56px; border-radius: 16px; display: grid; place-items: center; background: var(--grad-diag); color: #fff; box-shadow: 0 10px 30px -10px rgba(var(--accent-rgb), 0.9); }
  .app-name { font-family: var(--font-display); font-size: 22px; font-weight: 750; }
  .links { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 16px; }
  .data-path { display: flex; align-items: center; gap: 6px; margin: 12px 0 0; font-size: 12.5px; overflow-wrap: anywhere; }
  .legal { font-size: 12px; color: var(--muted); line-height: 1.6; margin: 16px 0 0; }
  .author { border: none; background: none; padding: 0; font: inherit; font-size: 13px; font-weight: 600; color: var(--text); cursor: pointer; }
  .author:hover { color: var(--accent-2); }
</style>
