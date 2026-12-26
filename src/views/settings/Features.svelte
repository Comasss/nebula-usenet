<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  import { t } from '../../lib/i18n.svelte.js';
  import { ui, saveSettings, toast } from '../../lib/state.svelte.js';
  import SettingRow from '../../components/SettingRow.svelte';

  const s = $derived(ui.settings);

  function setFeature(key, v) {
    const other = key === 'featureNntp' ? 'featureIndexers' : 'featureNntp';
    if (!v && !s[other]) {
      toast('warn', t('settings.keepOneFeature'));
      return;
    }
    saveSettings({ [key]: v });
  }
</script>

<SettingRow icon="search" label={t('nav.indexers')} description={t('settings.featIndexersDesc')} checked={s.featureIndexers} onchange={(v) => setFeature('featureIndexers', v)} />
<SettingRow icon="server" label={t('settings.featNntp')} description={t('settings.featNntpDesc')} checked={s.featureNntp} onchange={(v) => setFeature('featureNntp', v)} />
<SettingRow icon="rocket" label={t('settings.wizard')} description={t('settings.wizardDesc')}>
  <button class="btn sm" onclick={() => (ui.setupOpen = true)}>{t('common.open')}</button>
</SettingRow>
