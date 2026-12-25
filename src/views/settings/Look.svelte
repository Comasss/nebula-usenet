<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  import { scale } from 'svelte/transition';
  import { t, LANGUAGES, setLanguage, systemLanguage } from '../../lib/i18n.svelte.js';
  import { isAndroid } from '../../lib/platform.js';
  import { set } from '../../lib/settingsForm.js';
  import { ui, saveSettings, d } from '../../lib/state.svelte.js';
  import Icon from '../../components/Icon.svelte';
  import Select from '../../components/Select.svelte';
  import SettingRow from '../../components/SettingRow.svelte';

  const ACCENTS = [
    { id: 'nebula', a: '#7c5cff', b: '#22d3ee' },
    { id: 'ocean', a: '#3b82f6', b: '#2dd4bf' },
    { id: 'emerald', a: '#10b981', b: '#a3e635' },
    { id: 'sunset', a: '#f97316', b: '#ec4899' },
    { id: 'rose', a: '#ec4899', b: '#8b5cf6' },
  ];

  const s = $derived(ui.settings);
  const systemLang = LANGUAGES.find((l) => l.code === systemLanguage())?.name ?? 'English';

  async function setLang(code) {
    if (await saveSettings({ language: code })) setLanguage(code);
  }
</script>

<SettingRow icon="globe" label={t('settings.language')} description={t('settings.languageDesc')}>
  <Select class="lang" value={s.language || ''} label={t('settings.language')} onchange={setLang}
    options={[{ value: '', label: t('settings.languageAuto', { lang: systemLang }) }, ...LANGUAGES.map((l) => ({ value: l.code, label: l.name }))]} />
</SettingRow>
<SettingRow icon="palette" label={t('settings.accent')}>
  <div class="swatches">
    {#each ACCENTS as a}
      <button class="swatch" class:sel={s.accent === a.id} style="--a:{a.a}; --b:{a.b}" title={a.id === 'nebula' ? 'Nebula' : t(`settings.accentName.${a.id}`)} onclick={() => saveSettings({ accent: a.id })}>
        {#if s.accent === a.id}<span in:scale={{ duration: d(200) }}><Icon name="check" size={14} stroke={3} /></span>{/if}
      </button>
    {/each}
  </div>
</SettingRow>
<SettingRow icon="sparkles" label={t('settings.animations')} description={t('settings.animationsDesc')} checked={s.animations} onchange={set('animations')} />
{#if isAndroid}
  <SettingRow icon="smartphone" label={t('settings.haptics')} description={t('settings.hapticsDesc')} checked={s.haptics !== false} onchange={set('haptics')} />
{/if}

<style>
  :global(.select.lang) { min-width: 220px; }
  .swatches { display: flex; gap: 10px; }
  .swatch {
    width: 30px; height: 30px; border-radius: 50%;
    border: 2px solid transparent;
    background: linear-gradient(135deg, var(--a), var(--b));
    cursor: pointer; display: grid; place-items: center; color: #fff;
    transition: transform 0.2s var(--ease), box-shadow 0.2s;
  }
  .swatch:hover { transform: scale(1.12); }
  .swatch.sel { box-shadow: 0 0 0 2px var(--bg), 0 0 0 4px var(--a); }
  @media (max-width: 720px) {
    :global(.select.lang) { min-width: 0; width: 100%; }
  }
</style>
