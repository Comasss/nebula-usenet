<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // Los enlaces a NZB que se copian, y cómo se reconocen.
  import { scale } from 'svelte/transition';
  import { t, th } from '../../lib/i18n.svelte.js';
  import { invoke } from '../../lib/transport.js';
  import { isAndroid } from '../../lib/platform.js';
  import { set } from '../../lib/settingsForm.js';
  import { ui, saveSettings, d } from '../../lib/state.svelte.js';
  import Icon from '../../components/Icon.svelte';
  import SettingBox from '../../components/SettingBox.svelte';
  import SettingRow from '../../components/SettingRow.svelte';

  const s = $derived(ui.settings);
  let newPattern = $state('');

  function addPattern(e) {
    e.preventDefault();
    const p = newPattern.trim();
    if (!p || s.clipboardPatterns.includes(p)) return;
    saveSettings({ clipboardPatterns: [...s.clipboardPatterns, p] });
    newPattern = '';
  }
  const restore = async () => saveSettings({ clipboardPatterns: await invoke('default_patterns') });
</script>

<SettingRow icon="clipboard" label={t('settings.clipboard')} description={t('settings.clipboardDesc')} checked={s.clipboardMonitor} onchange={set('clipboardMonitor')} />
<SettingRow label={t('settings.clipboardInspect')} description={t('settings.clipboardInspectDesc')} checked={s.clipboardInspect} onchange={set('clipboardInspect')} disabled={!s.clipboardMonitor} />
{#if !isAndroid}
  <SettingRow label={t('settings.clipboardShow')} description={t('settings.clipboardShowDesc')} checked={s.clipboardShowWindow} onchange={set('clipboardShowWindow')} disabled={!s.clipboardMonitor} />
{/if}
<SettingBox title={t('settings.patterns')} disabled={!s.clipboardMonitor} onrestore={restore}>
  {#snippet info()}{@html th('settings.patternsDesc')}{/snippet}
  <div class="chips">
    {#each s.clipboardPatterns as p (p)}
      <span class="pchip" in:scale={{ start: 0.7, duration: d(200) }}>
        <code>{p}</code>
        <button onclick={() => saveSettings({ clipboardPatterns: s.clipboardPatterns.filter((x) => x !== p) })} aria-label={t('settings.removePattern')}><Icon name="x" size={12} /></button>
      </span>
    {/each}
    <form class="p-add" onsubmit={addPattern}>
      <input class="input" placeholder={t('settings.addPattern')} bind:value={newPattern} />
    </form>
  </div>
</SettingBox>

<style>
  code { font-family: var(--mono); font-size: 12px; }
  .chips { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 12px; align-items: center; }
  .pchip { display: inline-flex; align-items: center; gap: 4px; height: 28px; padding: 0; padding-inline: 10px 4px; border-radius: 8px; background: var(--panel-3); border: 1px solid var(--border-2); }
  .pchip button { display: grid; place-items: center; width: 20px; height: 20px; border: none; border-radius: 5px; background: none; color: var(--muted); cursor: pointer; }
  .pchip button:hover { background: rgba(248, 113, 113, 0.18); color: var(--err); }
  .p-add .input { height: 28px; width: 160px; font-size: 12.5px; }
</style>
