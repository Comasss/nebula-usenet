<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // La app y sus avisos: la ventana y la bandeja en el ordenador, el permiso de archivos en el móvil.
  import { t } from '../../lib/i18n.svelte.js';
  import { invoke } from '../../lib/transport.js';
  import { isAndroid, isWindows } from '../../lib/platform.js';
  import { set } from '../../lib/settingsForm.js';
  import { ui } from '../../lib/state.svelte.js';
  import Icon from '../../components/Icon.svelte';
  import SettingRow from '../../components/SettingRow.svelte';

  const s = $derived(ui.settings);
</script>

{#if isAndroid}
  <SettingRow icon="folder" label={t('mobile.storageTitle')} description={t('mobile.storageText')}>
    {#if ui.storage}
      <span class="chip ok"><Icon name="check" size={11} stroke={3} /> OK</span>
    {:else}
      <button class="btn sm primary" onclick={async () => (ui.storage = await invoke('request_storage_access'))}>{t('mobile.storageGrant')}</button>
    {/if}
  </SettingRow>
{:else}
  <SettingRow icon="file" label={t('settings.associate')} description={t('settings.associateDesc')} checked={s.associateNzb} onchange={set('associateNzb')} />
  <SettingRow icon="power" label={isWindows ? t('settings.startWithWindows') : t('settings.startWithSystem')} checked={s.startWithWindows} onchange={set('startWithWindows')} />
  <SettingRow label={t('settings.startMinimized')} checked={s.startMinimized} onchange={set('startMinimized')} />
  <SettingRow label={t('settings.minimizeToTray')} description={t('settings.minimizeToTrayDesc')} checked={s.minimizeToTray} onchange={set('minimizeToTray')} />
  <SettingRow label={t('settings.closeToTray')} description={t('settings.closeToTrayDesc')} checked={s.closeToTray} onchange={set('closeToTray')} />
  <SettingRow icon="moon" label={t('settings.keepAwake')} description={t('settings.keepAwakeDesc')} checked={s.keepAwake !== false} onchange={set('keepAwake')} />
{/if}
<SettingRow label={t('settings.notifyComplete')} checked={s.notifyComplete} onchange={set('notifyComplete')} />
<SettingRow label={t('settings.notifyFailed')} checked={s.notifyFailed} onchange={set('notifyFailed')} />
<SettingRow label={t('settings.confirmDelete')} checked={s.confirmDelete} onchange={set('confirmDelete')} />
