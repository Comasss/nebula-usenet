<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // Las API para Sonarr, Radarr y Prowlarr.
  import { getContext } from 'svelte';
  import { t } from '../../lib/i18n.svelte.js';
  import { invoke, listen } from '../../lib/transport.js';
  import { isAndroid, isServer, openUrl } from '../../lib/platform.js';
  import { newId } from '../../lib/id.js';
  import { copy, set } from '../../lib/settingsForm.js';
  import { ui, saveSettings, ask, toast } from '../../lib/state.svelte.js';
  import Icon from '../../components/Icon.svelte';
  import SettingMore from '../../components/SettingMore.svelte';
  import SettingNote from '../../components/SettingNote.svelte';
  import SettingNumber from '../../components/SettingNumber.svelte';
  import SettingRow from '../../components/SettingRow.svelte';
  import SettingSecret from '../../components/SettingSecret.svelte';

  const DOCS_URL = 'https://github.com/Comasss/nebula-usenet/blob/main/docs/API.md';
  const SAB_DOCS_URL = 'https://github.com/Comasss/nebula-usenet/blob/main/docs/SABNZBD.md';

  const { go } = getContext('settings-search');
  const s = $derived(ui.settings);
  const indexers = $derived((s.indexers ?? []).filter((i) => i.enabled).length);
  const categories = $derived((s.categories ?? []).map((c) => c.name));
  let showKey = $state(false);

  let status = $state(null);
  $effect(() => {
    let off = null;
    invoke('api_status').then((st) => (status = st)).catch(() => {});
    listen('api-status', (e) => (status = e.payload)).then((fn) => (off = fn));
    return () => off?.();
  });

  // Dirección, host y puerto. En nebula-server, los de esta misma página (las API responden en el mismo
  // puerto); en la app, la IP de la red local si está permitida o localhost.
  const urls = $derived(isServer ? [`${location.origin}/api`] : status?.running ? status.urls : []);
  const webPort = location.port || (location.protocol === 'https:' ? '443' : '80');
  const sabPort = $derived(isServer ? webPort : s.apiPort);
  const sabHost = $derived.by(() => {
    if (isServer) return location.hostname;
    const url = status?.urls?.[status.urls.length - 1] ?? `http://localhost:${s.apiPort ?? 5077}/api`;
    try {
      return new URL(url).hostname;
    } catch {
      return 'localhost';
    }
  });

  function enable(v) {
    saveSettings(v && !s.apiKey ? { apiEnabled: true, apiKey: newId() } : { apiEnabled: v });
  }

  async function regenerateKey() {
    const r = await ask({ title: t('api.regenerateTitle'), message: t('api.regenerateText'), confirmLabel: t('api.regenerate'), danger: true, icon: 'key' });
    if (!r.ok) return;
    if (await saveSettings({ apiKey: newId() })) toast('success', t('api.regenerated'));
  }
</script>

{#snippet copyButton(text)}
  <button class="btn ghost sm icon" onclick={() => copy(text)} aria-label={t('api.copy')} title={t('api.copy')}><Icon name="copy" size={13} /></button>
{/snippet}

{#if isServer}
  <SettingNote>{t('web.apiNote', { url: `${location.origin}/api` })}</SettingNote>
{/if}
<SettingRow icon="plug" label={t('api.enable')} description={t('api.enableDesc')} keywords={`API ${t('api.key')} ${t('api.port')} ${t('api.lan')} Newznab NZBHydra`} checked={!!s.apiEnabled} onchange={enable} />
{#if s.apiEnabled}
  {#if status?.error}
    <SettingNote icon="alert-triangle" error>{status.error}</SettingNote>
  {:else if !indexers}
    <SettingNote>{t('api.noIndexers')}</SettingNote>
  {/if}
  <SettingRow label={t('api.address')} description={t('api.addressDesc')}>
    <div class="urls">
      {#each urls as url}
        <span class="url"><code>{url}</code>{@render copyButton(url)}</span>
      {:else}
        <span class="chip">{t('api.stopped')}</span>
      {/each}
    </div>
  </SettingRow>
  <SettingRow icon="key" label={t('api.key')} description={t('api.keyDesc')} wide>
    <SettingSecret value={s.apiKey} bind:shown={showKey} onrenew={regenerateKey} />
  </SettingRow>
  {#if !isServer}
    <SettingRow label={t('api.port')} description={t('api.portDesc')}>
      <SettingNumber name="apiPort" min={1024} max={65535} />
    </SettingRow>
    <SettingRow icon="wifi" label={t('api.lan')} description={t('api.lanDesc')} checked={!!s.apiLan} onchange={set('apiLan')} />
  {/if}
  <SettingMore label={t('api.sab.title')} hint={t('api.sab.desc')} rows={false}>
    <div class="sab">
      <p>{t('api.sab.desc')}</p>
      <ol>
        <li>{t('api.sab.step1')}</li>
        <li>
          {t('api.sab.step2')}
          <div class="sab-grid">
            <span>Host</span><code>{sabHost}</code>
            <span>Port</span><code>{sabPort}</code>
            <span>URL Base</span><code class="muted">{t('api.sab.empty')}</code>
            <span>API Key</span><span class="url"><code>{showKey ? s.apiKey : '•'.repeat(12)}</code>{@render copyButton(s.apiKey)}</span>
            <span>Category</span><code>{categories.join(' / ') || 'tv / movies'}</code>
          </div>
        </li>
        <li>{t('api.sab.step3')}</li>
      </ol>
      {#if !categories.length}
        <div class="sab-warn"><Icon name="alert-triangle" size={14} /> <span>{t('api.sab.noCategories')}</span> <button class="btn sm" onclick={() => go('categories')}>{t('settings.section.categories')}</button></div>
      {/if}
      {#if !isServer && !s.apiLan}
        <div class="sab-hint"><Icon name="info" size={13} /> {t('api.sab.lanHint')}</div>
      {/if}
      <button class="btn sm" onclick={() => openUrl(SAB_DOCS_URL)}><Icon name="external" size={13} /> {t('api.sab.docs')}</button>
    </div>
  </SettingMore>
  {#if isAndroid}
    <SettingNote icon="smartphone">{t('api.androidNote')}</SettingNote>
  {/if}
{/if}
<SettingRow icon="external" label={t('api.docs')} description={t('api.docsDesc')}>
  <button class="btn sm" onclick={() => openUrl(DOCS_URL)}>{t('common.open')} <Icon name="chevron-right" size={14} /></button>
</SettingRow>

<style>
  code { font-family: var(--mono); font-size: 12px; }
  .icon { width: 32px; padding: 0; justify-content: center; }
  .sab { padding: 14px 0 16px; padding-inline: 46px 18px; font-size: 12.5px; color: var(--text-2); display: flex; flex-direction: column; gap: 8px; align-items: flex-start; }
  .sab p { margin: 0; color: var(--muted); line-height: 1.5; }
  .sab > .btn { max-width: 100%; height: auto; min-height: 30px; padding-block: 5px; white-space: normal; text-align: start; }
  .sab ol { margin: 0; padding-inline-start: 18px; display: flex; flex-direction: column; gap: 6px; line-height: 1.5; }
  .sab-grid { display: grid; grid-template-columns: auto 1fr; gap: 4px 12px; align-items: center; margin-top: 6px; }
  .sab-grid > span:nth-child(odd) { color: var(--muted); font-size: 12px; }
  .sab-grid code { font-family: var(--mono); font-size: 12px; padding: 2px 7px; border-radius: 6px; background: var(--panel-3); justify-self: start; overflow-wrap: anywhere; }
  .sab-warn { display: flex; align-items: center; gap: 8px; color: var(--warn); flex-wrap: wrap; }
  .sab-hint { display: flex; align-items: center; gap: 6px; color: var(--muted); font-size: 12px; }
  .urls { display: flex; flex-direction: column; align-items: flex-end; gap: 4px; min-width: 0; }
  .url { display: inline-flex; align-items: center; gap: 4px; max-width: 100%; }
  .url code { padding: 4px 8px; border-radius: 7px; background: var(--panel-3); border: 1px solid var(--border-2); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; user-select: all; }
  @media (max-width: 720px) {
    .sab { padding: 12px 14px 14px; }
    .urls { align-items: stretch; width: 100%; }
    .url code { flex: 1; }
  }
</style>
