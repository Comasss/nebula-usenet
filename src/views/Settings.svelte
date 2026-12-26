<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // El menú, el buscador y la página que se está viendo. Las secciones están en views/settings.
  import { setContext, tick } from 'svelte';
  import { fly, slide } from 'svelte/transition';
  import { t } from '../lib/i18n.svelte.js';
  import { fold } from '../lib/format.js';
  import { ui, d } from '../lib/state.svelte.js';
  import { settingsGroups, settingsAt, groupTitle, subTitle, subHint, hasSection, openPage, openSettings } from '../lib/settingsNav.js';
  import { upd } from '../lib/updater.svelte.js';
  import Icon from '../components/Icon.svelte';
  import NavRow from '../components/NavRow.svelte';
  import { SECTIONS } from './settings/index.js';
  import Section from './settings/Section.svelte';

  // `only`: categoría o subcategoría fija (el móvil abre cada una como una página).
  // `query`: búsqueda que llega de fuera (la portada de Ajustes del móvil); sin ella se usa el buscador propio.
  let { only = null, query = null } = $props();
  // En el ordenador se ve siempre una subcategoría, y el menú despliega las de su categoría; en el móvil,
  // la que se ha abierto o la lista para elegirla. Al buscar, las secciones de todas (settingsNav.js).
  const groups = $derived(settingsGroups());
  const at = $derived(settingsAt(only ?? ui.settingsPath));
  const group = $derived(at.group);
  const sub = $derived(at.sub ?? (only ? null : group.subs[0]));
  const show = (id) => (q ? hasSection(id) : !!sub?.sections.includes(id));

  // ---- Buscador ----
  let localQuery = $state('');
  const q = $derived(fold(query ?? localQuery));
  setContext('settings-search', { get q() { return q; }, go });
  let contentEl = $state(null);
  let noResults = $state(false);

  $effect(() => {
    if (!q || !contentEl) {
      noResults = false;
      return;
    }
    tick().then(() => {
      noResults = ![...contentEl.querySelectorAll('section')].some((el) => getComputedStyle(el).display !== 'none');
    });
  });

  function search(text) {
    localQuery = text;
    if (contentEl) contentEl.scrollTop = 0;
  }

  /** Abre una categoría (`downloads`) o una subcategoría (`downloads/folders`). */
  function goTo(path) {
    if (only) return openPage(`sec:${path}`);
    ui.settingsPath = path;
    search('');
  }
  /** Va a una sección: desde otra, o desde los resultados de una búsqueda. */
  function go(id) {
    openSettings(id);
    search('');
  }
</script>

{#if ui.settings}
  <div class="wrap" class:single={!!only} class:embedded={query !== null} class:searching={!!q}>
    {#if !only && query === null}
    <aside class="toc">
      <h1>{t('nav.settings')}</h1>
      <p class="saved"><Icon name="check" size={13} /> {t('settings.autosave')}</p>
      <label class="find">
        <Icon name="search" size={15} />
        <input type="search" placeholder={t('settings.searchPlaceholder')} value={localQuery} oninput={(e) => search(e.target.value)} onkeydown={(e) => e.key === 'Escape' && search('')} />
      </label>
      <nav>
        {#each groups as g (g.id)}
          {@const here = !q && group.id === g.id}
          {@const many = g.subs.length > 1}
          <button class:sel={here && !many} class:here={here && many} aria-expanded={many ? here : undefined} onclick={() => goTo(g.id)}>
            <Icon name={g.icon} size={16} /> {groupTitle(g.id)}
            {#if g.id === 'about' && upd.info?.available}<span class="new"></span>{/if}
          </button>
          {#if here && many}
            <div class="subs" transition:slide={{ duration: d(180) }}>
              {#each g.subs as x (x.id)}
                <button class:sel={sub.id === x.id} onclick={() => goTo(`${g.id}/${x.id}`)}>{subTitle(x.id)}</button>
              {/each}
            </div>
          {/if}
        {/each}
      </nav>
    </aside>
    {/if}

    <div class="content" bind:this={contentEl}>
      {#if !q}
        {#if !only}<h2>{group.subs.length > 1 ? subTitle(sub.id) : groupTitle(group.id)}</h2>{/if}
        {#if !sub}
          <div class="card list" in:fly={{ y: 8, duration: d(200) }}>
            {#each group.subs as x (x.id)}
              <NavRow icon={x.icon} hue={x.hue} label={subTitle(x.id)} sub={subHint(x.id)} onclick={() => goTo(`${group.id}/${x.id}`)} />
            {/each}
          </div>
        {/if}
      {/if}
      {#if noResults}
        <div class="empty"><Icon name="search" size={22} /> {t('settings.noResults', { q: query ?? localQuery })}</div>
      {/if}
      {#each SECTIONS as { id, icon, card, view: View } (id)}
        {#if show(id)}
          <Section {id} {icon} {card} {sub}><View /></Section>
        {/if}
      {/each}
    </div>
  </div>
{/if}

<style>
  .wrap { display: flex; height: 100%; max-width: 1140px; margin: 0 auto; }
  .toc { width: 240px; flex-shrink: 0; overflow-y: auto; padding: 26px 0 20px; padding-inline: 30px 10px; scrollbar-width: none; }
  h1 { margin: 0; font-family: var(--font-display); font-size: 26px; font-weight: 700; }
  .saved { display: flex; align-items: center; gap: 6px; margin: 6px 0 18px; font-size: 12px; color: var(--muted); }
  .toc nav { display: flex; flex-direction: column; gap: 2px; }
  .toc nav button {
    display: flex; align-items: center; gap: 10px;
    min-height: 36px; padding: 5px 12px;
    border: none; border-radius: 9px;
    background: transparent; color: var(--text-2);
    cursor: pointer; text-align: start; font-weight: 550;
    transition: background 0.2s, color 0.2s;
  }
  .toc nav button:hover { background: var(--panel-2); color: var(--text); }
  .toc nav button.sel { background: rgba(var(--accent-rgb), 0.14); color: var(--text); }
  .toc nav button.sel :global(svg) { color: var(--accent-2); }
  .toc nav button.here { color: var(--text); font-weight: 650; }
  .toc nav button.here :global(svg) { color: var(--accent-2); }
  .subs { display: flex; flex-direction: column; gap: 1px; margin: 2px 0 8px; margin-inline: 19px 0; padding-inline-start: 8px; border-inline-start: 1px solid var(--border-2); }
  .toc nav .subs button { min-height: 32px; padding: 5px 9px; font-size: 13px; }
  .toc nav .new { width: 7px; height: 7px; margin-inline-start: auto; border-radius: 50%; background: var(--accent-2); }
  .content { flex: 1; min-width: 0; overflow-y: auto; padding: 26px 0 60px; padding-inline: 20px 30px; }
  h2 { margin: 2px 0 16px; font-family: var(--font-display); font-size: 20px; font-weight: 700; color: var(--text); }
  .list { overflow: hidden; }

  .find {
    display: flex; align-items: center; gap: 8px;
    height: 36px; margin: 0 0 14px; padding: 0 12px;
    border-radius: 10px; border: 1px solid var(--border); background: var(--panel);
    color: var(--muted);
    transition: border-color 0.15s;
  }
  .find:focus-within { border-color: rgba(var(--accent-rgb), 0.5); }
  .find input { flex: 1; min-width: 0; border: none; outline: none; background: none; color: var(--text); font: inherit; font-size: 13px; }
  .empty { display: flex; flex-direction: column; align-items: center; gap: 10px; padding: 50px 20px; color: var(--muted); text-align: center; }
  /* Buscando: solo las filas que coinciden y las secciones que tienen alguna (o cuyo título coincide). */
  .searching :global(section.hit .srow.miss) { display: flex; }
  .searching :global(section:not(.hit):not(:has(.srow:not(.miss)))) { display: none; }
  .searching :global(section:not(.hit) .patterns),
  .searching :global(section:not(.hit) .note),
  .searching :global(section:not(.hit) .upd-progress) { display: none; }
  .embedded .content { padding: 0; overflow: visible; }
  .embedded :global(section) { margin-bottom: 18px; }

  .single .content { padding-top: 6px; overflow: visible; }
  .single :global(section:last-child) { margin-bottom: 0; }
  @media (max-width: 720px) {
    .wrap { flex-direction: column; }
    .toc { width: auto; padding: 16px 14px 0; }
    .find { margin-bottom: 10px; }
    .toc nav { flex-flow: row wrap; gap: 6px; padding-bottom: 10px; }
    .subs { flex-flow: row wrap; gap: 6px; order: 1; width: 100%; margin: 4px 0 0; padding: 0; border: none; }
    .toc nav button { flex-shrink: 0; height: 34px; padding: 0 12px; border-radius: 999px; background: var(--panel); border: 1px solid var(--border); white-space: nowrap; }
    .toc nav button.sel { border-color: rgba(var(--accent-rgb), 0.4); }
    h1 { font-size: 23px; }
    .saved { margin: 4px 0 12px; }
    .content { padding: 8px 14px 40px; }
  }
</style>
