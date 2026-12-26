<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  import { t } from '../../lib/i18n.svelte.js';
  import { more, set } from '../../lib/settingsForm.js';
  import { ui, saveSettings } from '../../lib/state.svelte.js';
  import Select from '../../components/Select.svelte';
  import SettingMore from '../../components/SettingMore.svelte';
  import SettingNumber from '../../components/SettingNumber.svelte';
  import SettingRow from '../../components/SettingRow.svelte';

  const s = $derived(ui.settings);
  const DUP_ACTIONS = $derived(['off', 'warn', 'pause', 'skip'].map((v) => ({ value: v, label: t(`settings.duplicateAction.${v}`) })));

  /** Se escribe en MB/s, con decimales, y se guarda en KB/s. */
  function setLimit(e) {
    const v = Math.max(0, parseFloat(String(e.target.value).replace(',', '.')) || 0);
    e.target.value = v;
    saveSettings({ speedLimitKbps: Math.round(v * 1024) });
  }
</script>

<SettingRow icon="gauge" label={t('downloads.speedLimit')} description={t('settings.speedLimitDesc')}>
  <input class="input small" type="number" min="0" step="0.5" value={s.speedLimitKbps ? +(s.speedLimitKbps / 1024).toFixed(1) : 0} onchange={setLimit} />
  <span class="unit">MB/s</span>
</SettingRow>
<SettingRow label={t('add.paused')} description={t('settings.addPausedDesc')} checked={s.addPaused} onchange={set('addPaused')} />
<SettingRow icon="layers" label={t('settings.duplicates')} description={t('settings.duplicatesDesc')}>
  <Select value={s.duplicateAction ?? 'warn'} options={DUP_ACTIONS} onchange={set('duplicateAction')} label={t('settings.duplicates')} />
</SettingRow>
<SettingMore hint={more('settings.precheck', 'settings.retries', 'settings.timeout', 'settings.historyLimit')}>
  <SettingRow icon="search" label={t('settings.precheck')} description={t('settings.precheckDesc')} keywords="STAT" checked={!!s.precheck} onchange={set('precheck')} />
  <SettingRow label={t('settings.retries')} description={t('settings.retriesDesc')}>
    <SettingNumber name="maxRetries" min={0} max={10} />
  </SettingRow>
  <SettingRow label={t('settings.timeout')} description={t('settings.timeoutDesc')}>
    <SettingNumber name="timeoutSecs" min={5} max={300} unit="s" />
  </SettingRow>
  <SettingRow label={t('settings.historyLimit')} description={t('settings.historyLimitDesc')}>
    <SettingNumber name="historyLimit" min={10} max={5000} />
  </SettingRow>
</SettingMore>

<style>
  .small { width: 90px; height: 32px; text-align: end; }
  .unit { font-size: 12.5px; color: var(--muted); width: 32px; }
</style>
