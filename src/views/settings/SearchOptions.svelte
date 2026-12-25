<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  import { t } from '../../lib/i18n.svelte.js';
  import { set } from '../../lib/settingsForm.js';
  import { ui } from '../../lib/state.svelte.js';
  import Icon from '../../components/Icon.svelte';
  import SettingNumber from '../../components/SettingNumber.svelte';
  import SettingPath from '../../components/SettingPath.svelte';
  import SettingRow from '../../components/SettingRow.svelte';

  const s = $derived(ui.settings);
</script>

<SettingRow icon="layers" label={t('settings.dedup')} description={t('settings.dedupDesc')} checked={s.searchDedup} onchange={set('searchDedup')} />
<SettingRow icon="zap" label={t('settings.quickAdd')} description={t('settings.quickAddDesc')} checked={s.searchQuickAdd} onchange={set('searchQuickAdd')} disabled={!s.featureNntp} />
<SettingRow label={t('settings.searchLimit')} description={t('settings.searchLimitDesc')}>
  <SettingNumber name="searchLimit" min={10} max={500} />
</SettingRow>
<SettingRow label={t('settings.nzbDir')} description={t('settings.nzbDirDesc')}>
  <SettingPath name="nzbSaveDir" needed />
</SettingRow>
<SettingRow label={t('settings.nzbAsk')} checked={s.nzbAskSaveDir} onchange={set('nzbAskSaveDir')} />
<SettingRow icon="layers" label={t('nav.indexers')} description={t('settings.indexersDesc')}>
  <button class="btn sm" onclick={() => (ui.view = 'indexers')}>{t('settings.manage')} <Icon name="chevron-right" size={14} /></button>
</SettingRow>
