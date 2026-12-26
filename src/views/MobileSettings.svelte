<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // Configuración en el móvil: una portada con las fuentes de descarga, las categorías de ajustes
  // (settingsNav.js) y el registro; cada una se abre como una página con su botón Atrás.
  import { t, tn, side } from '../lib/i18n.svelte.js';
  import { untrack } from 'svelte';
  import { fly } from 'svelte/transition';
  import { cubicOut } from 'svelte/easing';
  import Icon from '../components/Icon.svelte';
  import logo from '../assets/logo.svg';
  import { ui, d } from '../lib/state.svelte.js';
  import { haptic } from '../lib/feedback.js';
  import { usableDebrid, nntpServers } from '../lib/debrid.js';
  import { upd } from '../lib/updater.svelte.js';
  import Settings from './Settings.svelte';
  import { fold } from '../lib/format.js';
  import { settingsGroups, settingsAt, groupTitle, subTitle, openPage, pageBack, trail } from '../lib/settingsNav.js';
  import NavRow from '../components/NavRow.svelte';
  import Indexers from './Indexers.svelte';
  import Servers from './Servers.svelte';
  import Debrid from './Debrid.svelte';
  import Logs from './Logs.svelte';
  import Rss from './Rss.svelte';

  const s = $derived(ui.settings);
  const PAGES = { indexers: Indexers, servers: Servers, debrid: Debrid, logs: Logs, rss: Rss };

  const indexerCount = $derived((s?.indexers ?? []).filter((i) => i.enabled).length);
  const serverCount = $derived(nntpServers(s).length);
  const debridCount = $derived(usableDebrid(s).length);
  const rssCount = $derived((s?.rssRules ?? []).filter((r) => r.enabled).length);
  const errorLogs = $derived(ui.logs.filter((l) => l.level === 'error').length);

  const sources = $derived(
    [
      s?.featureIndexers && { id: 'indexers', icon: 'layers', hue: 265, label: t('nav.indexers'), sub: indexerCount ? tn('msettings.active', indexerCount) : t('msettings.noneYet') },
      s?.featureNntp !== false && { id: 'servers', icon: 'server', hue: 190, label: t('nav.servers'), sub: serverCount ? tn('msettings.active', serverCount) : t('msettings.noneYet') },
      s?.featureNntp !== false && { id: 'debrid', icon: 'cloud', hue: 215, label: t('nav.debrid'), sub: debridCount ? tn('msettings.active', debridCount) : t('msettings.noneYet') },
      s?.featureNntp !== false && { id: 'rss', icon: 'rss', hue: 30, label: t('nav.rss'), sub: rssCount ? tn('rss.activeRules', rssCount) : t('msettings.noneYet'), also: t('msettings.desc.rss') },
    ].filter(Boolean)
  );

  const logs = $derived({ icon: 'logs', hue: 0, label: t('nav.logs'), sub: t('msettings.desc.logs') });
  // «Acerca de» (con las actualizaciones) se abre desde la tarjeta de Nebula.
  const prefs = $derived(settingsGroups().filter((g) => g.id !== 'about'));
  const update = $derived(upd.info?.available ? t('update.availableLabel', { version: upd.info.version }) : '');

  const page = $derived(ui.settingsPage);
  // Dentro de una subcategoría, encima de su nombre va el de la categoría.
  const at = $derived(page?.startsWith('sec:') ? settingsAt(page.slice(4)) : null);
  const inside = $derived(!!at?.sub && at.group.subs.length > 1);
  const title = $derived(inside ? subTitle(at.sub.id) : at ? groupTitle(at.group.id) : page ? t(`nav.${page}`) : '');

  // Buscador: muestra las páginas y los ajustes de todas las secciones que coinciden.
  let query = $state('');
  const pageHits = $derived.by(() => {
    const q = fold(query);
    if (!q) return [];
    return [...sources, { ...logs, id: 'logs' }].filter((r) => fold(`${r.label} ${r.sub} ${r.also ?? ''}`).includes(q));
  });

  function open(id) {
    haptic('tap');
    openPage(id);
  }
  function back() {
    haptic('tap');
    pageBack();
  }
  // Al entrar, la página llega por la derecha; al volver (también con el botón Atrás de Android), por
  // la izquierda.
  const dir = () => (page && !trail.back ? side() : -side());
  $effect(() => {
    if (!page) trail.pages.length = 0;
  });

  // La portada y sus páginas comparten el desplazamiento (el de `.page`, en App.svelte): cada página
  // se abre arriba del todo y, al volver, la portada sigue donde estaba.
  let root = $state(null);
  let homeTop = 0;
  let shown = null;
  const scroller = () => untrack(() => root)?.closest('.page');
  $effect.pre(() => {
    if (page && !shown) homeTop = scroller()?.scrollTop ?? 0;
  });
  $effect(() => {
    if (page === shown) return;
    shown = page;
    const el = scroller();
    if (el) el.scrollTop = page ? 0 : homeTop;
  });
</script>

{#snippet tile(r)}
  <button class="card src" onclick={() => open(r.id)} style="--h:{r.hue}">
    <span class="tile"><Icon name={r.icon} size={17} stroke={2.2} /></span>
    <span class="r-text">
      <strong class="truncate">{r.label}</strong>
      <small class="truncate">{r.sub}</small>
    </span>
  </button>
{/snippet}

{#if s}
  {#key page}
    <div class="ms" bind:this={root} in:fly={{ x: 36 * dir(), duration: d(300), easing: cubicOut, opacity: 0 }}>
      {#if !page}
        <header class="hero">
          <h1>{t('nav.settings')}</h1>
          <p><Icon name="check" size={13} /> {t('settings.autosave')}</p>
        </header>

        <label class="find">
          <Icon name="search" size={16} />
          <input type="search" placeholder={t('settings.searchPlaceholder')} bind:value={query} />
          {#if query}
            <button onclick={() => (query = '')} aria-label={t('common.clear')}><Icon name="x" size={14} /></button>
          {/if}
        </label>

        {#if fold(query)}
          {#if pageHits.length}
            <div class="card group hits">
              {#each pageHits as r (r.id)}<NavRow {...r} onclick={() => open(r.id)} />{/each}
            </div>
          {/if}
          <div class="results"><Settings query={query} /></div>
        {:else}

        <button class="about card" onclick={() => open('sec:about')}>
          <img src={logo} alt="" width="52" height="52" />
          <span class="a-text">
            <strong class="grad-text">Nebula</strong>
            <span>{update || t('msettings.version', { version: ui.info?.version })}</span>
          </span>
          {#if update}<span class="r-badge">1</span>{/if}
          <Icon name="chevron-right" size={16} />
        </button>

        {#if sources.length}
          <h3>{t('msettings.sources')}</h3>
          <div class="grid">
            {#each sources as r (r.id)}{@render tile(r)}{/each}
          </div>
        {/if}

        <h3>{t('msettings.prefs')}</h3>
        <div class="card group">
          {#each prefs as g (g.id)}
            <NavRow icon={g.icon} hue={g.hue} label={groupTitle(g.id)} sub={t(`msettings.desc.${g.id}`)} onclick={() => open(`sec:${g.id}`)} />
          {/each}
        </div>

        <div class="card group tail">
          <NavRow {...logs} badge={errorLogs} onclick={() => open('logs')} />
        </div>
        {/if}
      {:else}
        <header class="bar">
          <button class="back" onclick={back} aria-label={t('common.back')}><Icon name="chevron-left" size={20} stroke={2.4} /></button>
          <div class="names">
            {#if inside}<small class="truncate">{groupTitle(at.group.id)}</small>{/if}
            <h2>{title}</h2>
          </div>
        </header>
        <div class="subpage" class:sec={page.startsWith('sec:')}>
          {#if page.startsWith('sec:')}
            <Settings only={page.slice(4)} />
          {:else}
            {@const P = PAGES[page]}
            {#if P}<P />{/if}
          {/if}
        </div>
      {/if}
    </div>
  {/key}
{/if}

<style>
  .ms { padding: 10px 14px 24px; }
  .hero { padding: 8px 4px 14px; }
  .hero h1 { margin: 0; font-family: var(--font-display); font-size: 30px; font-weight: 750; letter-spacing: -0.01em; }
  .hero p { display: flex; align-items: center; gap: 6px; margin: 4px 0 0; font-size: 12.5px; color: var(--muted); }
  .about {
    display: flex; align-items: center; gap: 14px;
    width: 100%; padding: 16px;
    color: inherit; font: inherit; text-align: start; cursor: pointer;
    background:
      radial-gradient(140% 120% at 0% 0%, rgba(var(--accent-rgb), 0.2), transparent 60%),
      linear-gradient(180deg, rgba(255, 255, 255, 0.03), transparent), var(--panel);
    border-color: rgba(var(--accent-rgb), 0.22);
  }
  .about img { border-radius: 14px; filter: drop-shadow(0 8px 18px rgba(var(--accent-rgb), 0.45)); }
  .a-text { display: flex; flex-direction: column; flex: 1; min-width: 0; }
  .a-text strong { font-family: var(--font-display); font-size: 21px; font-weight: 750; }
  .a-text span { font-size: 12.5px; color: var(--muted); }
  h3 { margin: 22px 6px 8px; font-size: 12px; font-weight: 700; text-transform: uppercase; letter-spacing: 0.08em; color: var(--muted); }
  .group { overflow: hidden; padding: 4px 0; }
  .tail { margin-top: 12px; }
  .grid { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1fr); gap: 8px; }
  .src {
    display: flex; align-items: center; gap: 9px;
    min-width: 0; padding: 12px 10px;
    color: var(--text-2); font: inherit; text-align: start; cursor: pointer;
    transition: background 0.15s;
  }
  .src strong { font-size: 14.5px; letter-spacing: -0.01em; }
  .src:active { background: var(--panel-2); }
  .src:active .tile { transform: scale(0.9); }
  .find {
    display: flex; align-items: center; gap: 10px;
    height: 44px; margin: 0 0 14px; padding: 0 14px;
    border-radius: 14px; border: 1px solid var(--border); background: var(--panel);
    color: var(--muted);
  }
  .find:focus-within { border-color: rgba(var(--accent-rgb), 0.5); }
  .find input { flex: 1; min-width: 0; border: none; outline: none; background: none; color: var(--text); font: inherit; font-size: 15px; }
  .find input::-webkit-search-cancel-button { display: none; }
  .find button { display: grid; place-items: center; width: 26px; height: 26px; border: none; border-radius: 50%; background: var(--panel-3); color: var(--text-2); }
  .hits { margin-bottom: 16px; }
  .tile {
    width: 36px; height: 36px; border-radius: 11px; flex-shrink: 0;
    display: grid; place-items: center;
    color: hsl(var(--h) 90% 78%);
    background: linear-gradient(135deg, hsl(var(--h) 70% 45% / 0.35), hsl(var(--h) 70% 35% / 0.18));
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.12), inset 0 0 0 1px hsl(var(--h) 70% 60% / 0.25);
    transition: transform 0.25s cubic-bezier(0.34, 1.56, 0.64, 1);
  }
  .r-text { display: flex; flex-direction: column; flex: 1; min-width: 0; }
  .r-text strong { color: var(--text); font-size: 15px; font-weight: 600; }
  .r-text small { font-size: 12.5px; color: var(--muted); }
  .r-badge { min-width: 22px; height: 22px; padding: 0 7px; border-radius: 999px; display: grid; place-items: center; font-size: 11.5px; font-weight: 700; color: #fff; background: #dc5050; }
  .about > :global(svg:last-child) { color: var(--muted); flex-shrink: 0; }

  .bar {
    position: sticky; top: 0; z-index: 5;
    display: flex; align-items: center; gap: 10px;
    margin: -10px -14px 0; padding: 10px 14px;
    background: linear-gradient(180deg, var(--bg-2) calc(100% - 8px), transparent);
  }
  .back {
    width: 40px; height: 40px; border-radius: 50%; flex-shrink: 0;
    display: grid; place-items: center;
    border: 1px solid var(--glass-border);
    background: var(--glass-bg);
    box-shadow: var(--glass-shine);
    -webkit-backdrop-filter: var(--glass-blur);
    backdrop-filter: var(--glass-blur);
    color: var(--text); cursor: pointer;
    transition: transform 0.2s var(--ease);
  }
  .back:active { transform: scale(0.88); }
  .names { min-width: 0; }
  .names small { display: block; font-size: 12px; font-weight: 600; color: var(--muted); }
  .bar h2 { margin: 0; font-family: var(--font-display); font-size: 21px; font-weight: 700; line-height: 1.2; }
  .subpage { margin: 0 -14px; }
  .subpage.sec { margin: 0; }
  /* Las vistas incrustadas no repiten su título (ya está en la barra). */
  .subpage :global(.view > .head h1) { display: none; }
  .subpage :global(.view) { padding-top: 4px; }
  .subpage :global(.wrap.single) { height: auto; }
  .subpage :global(.wrap.single .content) { padding: 4px 0 0; }
</style>
