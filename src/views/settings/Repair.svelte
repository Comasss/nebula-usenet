<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // Qué se hace con lo descargado: verificar, reparar, extraer y limpiar.
  import { t } from '../../lib/i18n.svelte.js';
  import { invoke } from '../../lib/transport.js';
  import { isAndroid, isWindows } from '../../lib/platform.js';
  import { more, set } from '../../lib/settingsForm.js';
  import { ui, saveSettings } from '../../lib/state.svelte.js';
  import ChipList from '../../components/ChipList.svelte';
  import Icon from '../../components/Icon.svelte';
  import Select from '../../components/Select.svelte';
  import SettingBox from '../../components/SettingBox.svelte';
  import SettingMore from '../../components/SettingMore.svelte';
  import SettingRow from '../../components/SettingRow.svelte';

  const DEFAULT_UNWANTED = ['exe', 'scr', 'com', 'bat', 'cmd', 'lnk', 'vbs', 'msi', 'ps1', 'jar'];

  const s = $derived(ui.settings);
  const UNWANTED_ACTIONS = $derived(['off', 'warn', 'skip', 'fail'].map((v) => ({ value: v, label: t(`settings.unwantedAction.${v}`) })));
  const ext = (v) => v.trim().replace(/^[.*]+/, '').toLowerCase();

  // Dónde están par2 y 7-Zip. En Windows y en Android van siempre dentro de la app.
  let tools = $state([]);
  async function loadTools() {
    if (isWindows || isAndroid) return;
    tools = await invoke('tools_status').catch(() => []);
  }
  loadTools();
</script>

{#snippet toolRow(tl)}
  <SettingRow label={tl.tool === 'par2' ? t('web.par2Path') : t('web.sevenZipPath')} description={tl.found ? t('web.toolFound', { path: tl.path }) : t('web.toolMissing', { path: tl.path })}>
    {#if !tl.found}<span class="chip warn"><Icon name="alert-triangle" size={11} /> {t('web.notFound')}</span>{/if}
    <input class="input path" value={tl.tool === 'par2' ? s.par2Path : s.sevenZipPath} placeholder={t('settings.automatic')} spellcheck="false"
      onchange={async (e) => { await saveSettings({ [tl.tool === 'par2' ? 'par2Path' : 'sevenZipPath']: e.target.value.trim() }); loadTools(); }} />
  </SettingRow>
{/snippet}

<SettingRow icon="shield" label={t('settings.par2')} description={t('settings.par2Desc')} checked={s.par2Enabled} onchange={set('par2Enabled')} />
<SettingRow icon="archive" label={t('settings.extract')} description={t('settings.extractDesc')} checked={s.extractEnabled} onchange={set('extractEnabled')} />
<SettingRow label={t('settings.deleteArchives')} description={t('settings.deleteArchivesDesc')} checked={s.deleteArchives} onchange={set('deleteArchives')} disabled={!s.extractEnabled} />
<SettingRow label={t('settings.deletePar2')} checked={s.deletePar2} onchange={set('deletePar2')} />
<SettingBox title={t('settings.passwords')} description={t('settings.passwordsDesc')} disabled={!s.extractEnabled}>
  <ChipList items={s.extraPasswords ?? []} onchange={(v) => saveSettings({ extraPasswords: v })} placeholder={t('settings.addPassword')} removeLabel={t('common.remove')} />
</SettingBox>
<SettingRow icon="alert-triangle" label={t('settings.unwanted')} description={t('settings.unwantedDesc')} keywords="exe scr lnk">
  <Select value={s.unwantedAction ?? 'warn'} options={UNWANTED_ACTIONS} onchange={set('unwantedAction')} label={t('settings.unwanted')} />
</SettingRow>
{#each tools.filter((tl) => !tl.found) as tl (tl.tool)}{@render toolRow(tl)}{/each}
<SettingMore hint={more('settings.deobfuscate', 'settings.directUnpack', 'settings.abortHopeless', 'settings.unwantedList')}>
  <SettingRow icon="sparkles" label={t('settings.deobfuscate')} description={t('settings.deobfuscateDesc')} checked={s.deobfuscate !== false} onchange={set('deobfuscate')} />
  <SettingRow label={t('settings.directUnpack')} description={t('settings.directUnpackDesc')} checked={!!s.directUnpack} onchange={set('directUnpack')} disabled={!s.extractEnabled} />
  <SettingRow icon="zap" label={t('settings.abortHopeless')} description={t('settings.abortHopelessDesc')} checked={s.abortHopeless} onchange={set('abortHopeless')} />
  <SettingBox title={t('settings.unwantedList')} description={t('settings.unwantedListDesc')} disabled={(s.unwantedAction ?? 'warn') === 'off'} onrestore={() => saveSettings({ unwantedExtensions: DEFAULT_UNWANTED })}>
    <ChipList items={s.unwantedExtensions ?? []} normalize={ext} onchange={(v) => saveSettings({ unwantedExtensions: v })} placeholder={t('settings.addExtension')} removeLabel={t('common.remove')} />
  </SettingBox>
  {#each tools.filter((tl) => tl.found) as tl (tl.tool)}{@render toolRow(tl)}{/each}
</SettingMore>

<style>
  .path { width: 280px; height: 32px; font-size: 12.5px; }
  @media (max-width: 720px) {
    .path { width: 100%; }
  }
</style>
