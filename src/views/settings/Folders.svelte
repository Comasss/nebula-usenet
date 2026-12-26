<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  import { t } from '../../lib/i18n.svelte.js';
  import { set } from '../../lib/settingsForm.js';
  import { ui } from '../../lib/state.svelte.js';
  import SettingPath from '../../components/SettingPath.svelte';
  import SettingRow from '../../components/SettingRow.svelte';

  const s = $derived(ui.settings);
</script>

<SettingRow label={t('settings.downloadDir')} description={t('settings.downloadDirDesc')}>
  <SettingPath name="downloadDir" needed />
</SettingRow>
<SettingRow label={t('settings.tempDir')} description={t('settings.tempDirDesc')}>
  <SettingPath name="incompleteDir" placeholder={t('settings.automatic')} />
</SettingRow>
<SettingRow label={t('settings.askDestination')} description={t('settings.askDestinationDesc')} checked={s.askDestination} onchange={set('askDestination')} />
<SettingRow label={t('settings.jobFolder')} description={t('settings.jobFolderDesc')} checked={s.createJobFolder} onchange={set('createJobFolder')} />
