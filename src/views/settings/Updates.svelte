<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  import { t, locale } from '../../lib/i18n.svelte.js';
  import * as f from '../../lib/format.js';
  import { set } from '../../lib/settingsForm.js';
  import { ui, saveSettings } from '../../lib/state.svelte.js';
  import { upd, cancelDownload, checkUpdates, startUpdate } from '../../lib/updater.svelte.js';
  import Icon from '../../components/Icon.svelte';
  import ProgressBar from '../../components/ProgressBar.svelte';
  import SettingRow from '../../components/SettingRow.svelte';

  const s = $derived(ui.settings);
  const info = $derived(upd.info);
  const status = $derived.by(() => {
    if (upd.phase === 'downloading') return t('update.downloadingPct', { pct: Math.round(upd.total ? (upd.downloaded / upd.total) * 100 : 0) });
    if (upd.phase === 'error') return upd.error;
    if (info?.available) return t('update.availableDesc');
    if (upd.checking) return t('update.checking');
    if (upd.checkedAt) return t('update.upToDateDesc', { time: new Date(upd.checkedAt).toLocaleTimeString(locale(), { hour: '2-digit', minute: '2-digit' }) });
    return t('update.neverChecked');
  });
</script>

<SettingRow
  icon="rocket"
  label={info?.available ? t('update.availableLabel', { version: info.version }) : t('update.currentLabel', { version: ui.info?.version })}
  description={status}>
  {#if info?.available}
    {#if upd.phase === 'downloading'}
      <button class="btn sm ghost" onclick={cancelDownload}>{t('common.cancel')}</button>
    {:else}
      <button class="btn sm ghost" onclick={() => (upd.open = true)}>{t('update.whatsNew')}</button>
    {/if}
    <button class="btn sm primary" onclick={startUpdate} disabled={upd.phase === 'downloading' || upd.phase === 'installing'}>
      <Icon name={info.kind ? 'download' : 'external'} size={14} /> {info.kind ? t('update.now') : t('update.openPage')}
    </button>
  {:else}
    <button class="btn sm" onclick={() => checkUpdates({ manual: true })} disabled={upd.checking}>
      <span class="spin-wrap" class:spin={upd.checking}><Icon name="refresh" size={14} /></span> {t('update.check')}
    </button>
  {/if}
</SettingRow>
{#if upd.phase === 'downloading'}
  <div class="upd-progress">
    <ProgressBar value={upd.total ? (upd.downloaded / upd.total) * 100 : 0} active height={6} />
    <span>{f.bytes(upd.downloaded)} / {f.bytes(upd.total)}{#if upd.speed > 0}{' · '}{f.speed(upd.speed)}{/if}</span>
  </div>
{/if}
<SettingRow label={t('update.auto')} description={t('update.autoDesc')} checked={s.updateCheck !== false} onchange={set('updateCheck')} />
{#if s.updateSkipped}
  <SettingRow label={t('update.skipped', { version: s.updateSkipped })} description={t('update.skippedDesc')}>
    <button class="btn sm" onclick={() => saveSettings({ updateSkipped: '' })}>{t('update.unskip')}</button>
  </SettingRow>
{/if}

<style>
  .upd-progress { display: flex; align-items: center; gap: 12px; padding: 0 0 14px; padding-inline: 64px 18px; margin-top: -4px; font-size: 12px; color: var(--muted); font-variant-numeric: tabular-nums; }
  .upd-progress span { flex-shrink: 0; }
  .spin-wrap { display: inline-flex; }
  @media (max-width: 720px) {
    .upd-progress { padding: 0 14px 14px; flex-direction: column; align-items: stretch; gap: 6px; }
  }
</style>
