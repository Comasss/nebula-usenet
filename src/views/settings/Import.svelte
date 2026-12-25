<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // Venir de SABnzbd o NZBGet, y los indexadores de Prowlarr o NZBHydra2.
  import { t } from '../../lib/i18n.svelte.js';
  import { invoke } from '../../lib/transport.js';
  import { ui, toast } from '../../lib/state.svelte.js';
  import Icon from '../../components/Icon.svelte';
  import ImportDialog from '../../components/ImportDialog.svelte';
  import SettingRow from '../../components/SettingRow.svelte';

  let input = $state(null);
  let imported = $state(null);

  async function read(e) {
    const file = e.target.files?.[0];
    e.target.value = '';
    if (!file) return;
    try {
      imported = await invoke('import_preview', { text: await file.text() });
    } catch (err) {
      toast('error', String(err));
    }
  }
</script>

{#if imported}
  <ImportDialog {imported} onclose={() => (imported = null)} />
{/if}

<SettingRow icon="upload" label={t('import.fileLabel')} description={t('import.fileDesc')} keywords="SABnzbd NZBGet sabnzbd.ini nzbget.conf">
  <button class="btn sm primary" onclick={() => input?.click()}><Icon name="folder" size={14} /> {t('import.choose')}</button>
  <input bind:this={input} type="file" accept=".ini,.conf,text/plain" hidden onchange={read} />
</SettingRow>
<SettingRow icon="layers" label={t('import.indexersLabel')} description={t('import.indexersDesc')} keywords="Prowlarr NZBHydra2">
  <button class="btn sm" onclick={() => { ui.view = 'indexers'; ui.discoverOpen = true; }}>{t('settings.manage')} <Icon name="chevron-right" size={14} /></button>
</SettingRow>
