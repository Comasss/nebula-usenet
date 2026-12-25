<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // Con qué se descarga: servidores NNTP o un servicio debrid.
  import { t } from '../../lib/i18n.svelte.js';
  import { debridLabel, hasNntp, usableDebrid } from '../../lib/debrid.js';
  import { more, set } from '../../lib/settingsForm.js';
  import { ui, saveSettings } from '../../lib/state.svelte.js';
  import Icon from '../../components/Icon.svelte';
  import SettingMore from '../../components/SettingMore.svelte';
  import SettingNote from '../../components/SettingNote.svelte';
  import SettingNumber from '../../components/SettingNumber.svelte';
  import SettingRow from '../../components/SettingRow.svelte';

  const s = $derived(ui.settings);
  const debridList = $derived(usableDebrid(s));
</script>

<SettingRow
  icon="download"
  label={t('settings.downloadWith')}
  description={debridList.length
    ? t(debridList.length > 1 ? 'settings.downloadWithDescMany' : 'settings.downloadWithDesc', { name: debridLabel(debridList[0]) })
    : t('settings.downloadWithNone')}>
  <div class="seg">
    <button class:sel={s.downloadVia !== 'debrid'} onclick={() => saveSettings({ downloadVia: 'nntp' })}><Icon name="server" size={14} /> Usenet (NNTP)</button>
    <button class:sel={s.downloadVia === 'debrid'} disabled={!debridList.length} onclick={() => saveSettings({ downloadVia: 'debrid' })}><Icon name="cloud" size={14} /> Debrid</button>
  </div>
</SettingRow>
{#if debridList.length && !hasNntp(s) && s.downloadVia !== 'debrid'}
  <SettingNote>{t('settings.noNntpNote', { name: debridLabel(debridList[0]) })}</SettingNote>
{/if}
<SettingRow icon="server" label={t('settings.nntpServers')} description={t('settings.nntpServersDesc')}>
  <button class="btn sm" onclick={() => (ui.view = 'servers')}>{t('settings.manage')} <Icon name="chevron-right" size={14} /></button>
</SettingRow>
<SettingRow icon="cloud" label={t('settings.debridServices')} description={debridList.length ? t('settings.debridOrder', { list: debridList.map(debridLabel).join(', ') }) : t('settings.debridNone')}>
  <button class="btn sm" onclick={() => (ui.view = 'debrid')}>{t('settings.manage')} <Icon name="chevron-right" size={14} /></button>
</SettingRow>
<SettingMore hint={more('settings.fallbackNntp', 'settings.debridConns', 'settings.debridDelete')}>
  <SettingRow label={t('settings.fallbackNntp')} description={t('settings.fallbackNntpDesc')} checked={s.debridFallbackNntp} onchange={set('debridFallbackNntp')} />
  <SettingRow label={t('settings.debridConns')} description={t('settings.debridConnsDesc')}>
    <SettingNumber name="debridConnections" min={1} max={32} />
  </SettingRow>
  <SettingRow label={t('settings.debridDelete')} description={t('settings.debridDeleteDesc')} checked={s.debridDeleteAfter} onchange={set('debridDeleteAfter')} />
</SettingMore>

<style>
  .seg { display: flex; padding: 3px; gap: 3px; border-radius: 10px; background: var(--panel-2); border: 1px solid var(--border); }
  .seg button {
    display: inline-flex; align-items: center; gap: 6px;
    height: 28px; padding: 0 12px; border: none; border-radius: 7px;
    background: transparent; color: var(--text-2); font-size: 12.5px; font-weight: 600; cursor: pointer;
    transition: background 0.15s, color 0.15s;
  }
  .seg button:hover:not(:disabled) { color: var(--text); }
  .seg button.sel { background: rgba(var(--accent-rgb), 0.2); color: var(--text); box-shadow: inset 0 0 0 1px rgba(var(--accent-rgb), 0.45); }
  .seg button:disabled { opacity: 0.4; cursor: not-allowed; }
</style>
