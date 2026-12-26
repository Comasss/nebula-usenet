<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  import { newId } from '../lib/id.js';
  import { holdFocus, pushLayer } from '../lib/layers.js';
  import Select from '../components/Select.svelte';
  import { t, tn, num } from '../lib/i18n.svelte.js';
  import { invoke } from '../lib/transport.js';
  import { pickFolder, openUrl, isMobile } from '../lib/platform.js';
  import { portal } from '../lib/portal.js';
  import { fly, fade, scale, slide } from 'svelte/transition';
  import { cubicOut } from 'svelte/easing';
  import Icon from '../components/Icon.svelte';
  import { ui, toast, queueAdd, d } from '../lib/state.svelte.js';
  import { CATEGORIES, SORTS, groupResults, sortGroups } from '../lib/search.js';
  import * as f from '../lib/format.js';
  import { haptic, longpress, flyTo, chooseVia } from '../lib/feedback.js';
  import { viaOptions, viaLabel } from '../lib/debrid.js';
  import { remote, pcViaOptions, sendLinkToPc } from '../lib/remote.svelte.js';
  import { categoryForNewznab } from '../lib/categories.js';
  import { untrack } from 'svelte';
  import { session as S, run } from '../lib/searchSession.svelte.js';

  const STORE = 'nebula.search';
  function loadPrefs() {
    try {
      return JSON.parse(localStorage.getItem(STORE) ?? '{}');
    } catch {
      return {};
    }
  }
  const saved = loadPrefs();

  let category = $state(saved.category ?? '');
  let sort = $state(saved.sort ?? 'date');
  let selected = $state(saved.selected ?? null); // null = todos
  let pickerOpen = $state(false);

  // Controlando un PC desde el móvil se puede descargar en él aunque aquí no haya Usenet.
  const nntp = $derived(ui.settings?.featureNntp || !!remote.active);
  const indexers = $derived((ui.settings?.indexers ?? []).filter((i) => i.enabled));
  const order = $derived(indexers.map((i) => i.id));
  const active = $derived(selected ? indexers.filter((i) => selected.includes(i.id)) : indexers);
  const allItems = $derived(Object.values(S.perIndexer).flatMap((r) => r.items ?? []));
  const groups = $derived(sortGroups(groupResults(allItems, ui.settings?.searchDedup ?? true, order), sort));
  const merged = $derived(allItems.length - groups.length);
  const loading = $derived(Object.values(S.perIndexer).some((r) => r.state === 'loading'));
  const hasMore = $derived(Object.values(S.perIndexer).some((r) => r.state !== 'loading' && r.more));
  const pickerLabel = $derived(
    active.length === indexers.length
      ? t('search.allCount', { n: indexers.length })
      : active.length === 1
        ? active[0].name || t('indexer.indexer')
        : active.length === 0
          ? t('search.none')
          : t('search.someOf', { n: active.length, total: indexers.length })
  );

  $effect(() => {
    const prefs = { category, sort, selected };
    try {
      localStorage.setItem(STORE, JSON.stringify(prefs));
    } catch {}
  });

  // Móvil: categorías como fila de chips (un toque) e indexadores en una hoja desde abajo.
  let ixSheet = $state(false);
  $effect(() => {
    if (ixSheet || pickerOpen) return pushLayer(() => (ixSheet = pickerOpen = false));
  });
  let chipsEl = $state();
  function pickCategory(id) {
    if (id === category) return;
    haptic('tick');
    category = id;
    // Con resultados en pantalla, cambiar de categoría vuelve a buscar con ella.
    if (S.searched && active.length) search();
  }
  $effect(() => {
    category;
    // Deja a la vista el chip elegido (al volver a la pestaña puede estar fuera, a la derecha).
    const el = chipsEl?.querySelector('.fchip.on');
    if (!el || !chipsEl) return;
    const l = el.offsetLeft - chipsEl.scrollLeft;
    if (l < 16 || l + el.offsetWidth > chipsEl.clientWidth - 24) chipsEl.scrollTo({ left: el.offsetLeft - (chipsEl.clientWidth - el.offsetWidth) / 2, behavior: 'smooth' });
  });

  function toggleIndexer(id) {
    const cur = selected ?? indexers.map((i) => i.id);
    const next = cur.includes(id) ? cur.filter((x) => x !== id) : [...cur, id];
    selected = next.length === indexers.length ? null : next;
  }

  // Al volver a la pestaña se recupera también la posición en la lista de resultados.
  let viewEl;
  $effect(() => {
    const page = viewEl?.closest('.page');
    if (!page) return;
    untrack(() => {
      if (S.searched && S.scroll) page.scrollTop = S.scroll;
    });
    const onScroll = () => (S.scroll = page.scrollTop);
    page.addEventListener('scroll', onScroll, { passive: true });
    return () => page.removeEventListener('scroll', onScroll);
  });

  async function runIndexer(ix, gen, offset) {
    S.perIndexer[ix.id] = { ...(S.perIndexer[ix.id] ?? { items: [] }), state: 'loading', name: ix.name };
    try {
      const r = await invoke('search_indexer', { id: ix.id, query: S.lastQuery, category: category || null, offset, searchId: run.searchId });
      if (gen !== run.generation) return;
      const prev = offset > 0 ? S.perIndexer[ix.id]?.items ?? [] : [];
      // Si entretanto se ha publicado algo, lo último de antes vuelve a salir.
      const seen = new Set(prev.map((x) => x.link));
      // Muchos indexadores dan como mucho 100 por página aunque se pidan más: se sigue por donde se ha quedado, no
      // por donde se le pidió.
      const next = offset + r.items.length;
      const page = Math.min(ui.settings.searchLimit ?? 100, 100);
      S.perIndexer[ix.id] = {
        state: 'ok',
        name: ix.name,
        items: [...prev, ...r.items.filter((x) => !seen.has(x.link))],
        total: r.total,
        next,
        ms: r.ms,
        more: r.items.length > 0 && (r.total != null ? next < r.total : r.items.length >= page),
      };
    } catch (e) {
      if (gen !== run.generation) return;
      // Lo que ya había se queda, y «Cargar más» lo vuelve a intentar.
      S.perIndexer[ix.id] = { ...S.perIndexer[ix.id], state: 'error', error: String(e) };
    }
  }

  function search(e) {
    e?.preventDefault();
    if (!active.length) {
      toast('warn', t('search.selectOne'));
      return;
    }
    run.generation++;
    run.searchId = newId();
    S.lastQuery = S.query.trim();
    S.searched = true;
    S.expanded = null;
    S.perIndexer = {};
    S.scroll = 0;
    for (const ix of active) runIndexer(ix, run.generation, 0);
  }

  function loadMore() {
    for (const ix of active) {
      const r = S.perIndexer[ix.id];
      if (r?.more && r.state !== 'loading') runIndexer(ix, run.generation, r.next);
    }
  }

  function actOf(g) {
    for (const s of g.sources) if (S.actions[s.link]) return S.actions[s.link];
    return null;
  }
  function setAct(g, v) {
    for (const s of g.sources) S.actions[s.link] = v;
  }
  // Ya se está añadiendo o guardando: un segundo clic no lo repite.
  const busy = (g) => ['working', 'saving'].includes(actOf(g));

  // Prueba cada fuente (indexador) en orden hasta que una funcione. Solo para pedir el NZB: si lo que
  // falla viene después, pedírselo a otro no lo arregla y le gasta una descarga.
  async function tryEach(sources, fn) {
    let last;
    for (const src of sources) {
      try {
        return await fn(src);
      } catch (e) {
        last = e;
      }
    }
    throw last;
  }

  const vias = $derived(viaOptions(ui.settings));

  // Aviso (solo hasta que se usa una vez) de que se puede mantener pulsado Descargar.
  let viaHint = $state((() => {
    try {
      return localStorage.getItem('nebula.viaHint') !== 'seen';
    } catch {
      return true;
    }
  })());
  function seenViaHint() {
    viaHint = false;
    try {
      localStorage.setItem('nebula.viaHint', 'seen');
    } catch {}
  }

  // Mantener pulsado Descargar: elegir con qué se descarga (si hay más de una forma).
  async function downloadWith(g, sources, el) {
    if (remote.active) {
      seenViaHint();
      const choice = await chooseRemote(g, el);
      if (choice) download(g, sources, choice.via, el, choice.target);
      return;
    }
    if (vias.length < 2) {
      toast('info', t('via.onlyOne'), 3000);
      return;
    }
    seenViaHint();
    const via = await chooseVia({ title: g.title, anchor: el, options: vias });
    if (via) download(g, sources, via, el);
  }

  // Controlando un PC: el menú ofrece el PC (sus métodos) y este móvil (los suyos, si los hay).
  async function chooseRemote(g, el) {
    const pc = await pcViaOptions();
    const pcName = remote.active.name;
    const local = ui.settings?.featureNntp ? vias : [];
    const options = [
      ...(pc.length ? pc : [{ value: '', group: 'nntp', icon: 'monitor', label: t('remote.pcDefault'), sub: pcName }]).map((o) => ({
        ...o,
        value: `pc|${o.value}`,
        section: t('remote.onPc', { name: pcName }),
        sectionIcon: 'monitor',
      })),
      ...local.map((o) => ({ ...o, value: `phone|${o.value}`, section: t('remote.thisPhone'), sectionIcon: 'smartphone' })),
    ];
    const v = await chooseVia({ title: g.title, anchor: el, options });
    if (!v) return null;
    const [target, via] = v.split('|');
    return { target, via: via || null };
  }

  async function downloadOnPc(g, sources, via, el) {
    setAct(g, 'working');
    haptic('tap');
    try {
      await tryEach(sources, (src) => sendLinkToPc(src.link, g.title, via, src.categoryIds ?? []));
      setAct(g, 'queued');
      haptic('success');
      flyTo(el, 'downloads');
      toast('success', t('remote.sent', { name: g.title, pc: remote.active?.name ?? '' }), 3000);
    } catch (e) {
      setAct(g, 'error');
      haptic('error');
      toast('error', `${g.title}: ${e}`);
    }
  }

  // `target`: 'pc' o 'phone'. Sin indicarlo, mientras se controla un PC se descarga en el PC.
  async function download(g, sources = g.sources, via = null, el = null, target = null) {
    if (busy(g)) return;
    if (target === 'pc' || (!target && remote.active)) return downloadOnPc(g, sources, via, el);
    setAct(g, 'working');
    haptic('tap');
    const s = ui.settings;
    try {
      const [src, p] = await tryEach(sources, async (src) => [src, await invoke('inspect_nzb_url', { url: src.link, indexerId: src.indexerId })]);
      if (s.searchQuickAdd) {
        // Sin carpeta ni opciones: las pone la categoría que toque por sus categorías Newznab.
        await invoke('add_job', {
          req: {
            token: p.token,
            name: g.title,
            destDir: '',
            password: p.password ?? null,
            paused: s.addPaused,
            top: false,
            via,
            newznab: src.categoryIds ?? [],
          },
        });
        setAct(g, 'queued');
        haptic('success');
        flyTo(el, 'downloads');
        const label = via ? viaLabel(s, via) : '';
        toast('success', label ? t('add.queuedVia', { provider: label, name: g.title }) : t('add.queued', { name: g.title }), 3000);
      } else {
        setAct(g, null);
        queueAdd([{ kind: 'url', value: src.link, preview: { ...p, name: g.title }, via, category: categoryForNewznab(s, src.categoryIds ?? []) }]);
      }
    } catch (e) {
      setAct(g, 'error');
      haptic('error');
      toast('error', `${g.title}: ${e}`);
    }
  }

  async function saveNzb(g, sources = g.sources) {
    if (busy(g)) return;
    let dir = ui.settings.nzbSaveDir;
    if (ui.settings.nzbAskSaveDir || !dir) {
      dir = await pickFolder({ defaultPath: dir || undefined, title: t('common.whereSaveNzb') });
      if (!dir) return;
    }
    setAct(g, 'saving');
    try {
      const path = await tryEach(sources, (src) => invoke('save_nzb_url', { url: src.link, dir, name: g.title, indexerId: src.indexerId }));
      setAct(g, 'saved');
      toast('success', t('common.nzbSaved', { name: path.split(/[\\/]/).pop() }), 3500);
    } catch (e) {
      setAct(g, 'error');
      toast('error', `${g.title}: ${e}`);
    }
  }
</script>

<svelte:window onclick={() => (pickerOpen = false)} />

<div class="view" bind:this={viewEl}>
  <header class="head">
    <div>
      <h1>{t('nav.search')}</h1>
      <p class="subtitle">
        {#if indexers.length}
          {nntp ? tn('search.subtitleDownload', indexers.length) : tn('search.subtitleSave', indexers.length)}
        {:else}
          {t('search.subtitleEmpty')}
        {/if}
      </p>
    </div>
    <button class="btn" onclick={() => (ui.view = 'indexers')}><Icon name="layers" size={16} /> {t('nav.indexers')}</button>
  </header>

  {#if !indexers.length}
    <div class="empty card" in:fade={{ duration: d(250) }}>
      <div class="orb small"><Icon name="search" size={28} stroke={2} /></div>
      <h3>{t('indexers.emptyTitle')}</h3>
      <p>{t('search.emptyText')}</p>
      <button class="btn primary" onclick={() => (ui.view = 'indexers')}><Icon name="plus" size={16} /> {t('indexers.add')}</button>
    </div>
  {:else}
    {#if isMobile}
      <form class="bar m" onsubmit={search}>
        <Icon name="search" size={18} />
        <input class="q" placeholder={t('search.placeholder')} bind:value={S.query} spellcheck="false" enterkeyhint="search" />
        {#if S.query}
          <button type="button" class="clear" onclick={() => (S.query = '')} aria-label={t('common.clear')}><Icon name="x" size={15} /></button>
        {/if}
        <button class="go" type="submit" disabled={loading && !S.searched} aria-label={t('nav.search')}>
          {#if loading}<Icon name="loader" size={18} class="spin" />{:else}<Icon name="arrow-right" size={19} stroke={2.4} />{/if}
        </button>
      </form>
      <div class="filters" bind:this={chipsEl} role="toolbar" aria-label={t('search.category')}>
        <button type="button" class="fchip ix" class:partial={selected} onclick={() => { haptic('tap'); ixSheet = true; }}>
          <Icon name="layers" size={15} /> <span>{pickerLabel}</span> <Icon name="chevron-down" size={13} />
        </button>
        <span class="fsep" aria-hidden="true"></span>
        {#each CATEGORIES as c (c.id)}
          <button type="button" class="fchip" class:on={category === c.id} aria-pressed={category === c.id} onclick={() => pickCategory(c.id)}>
            <Icon name={c.icon} size={15} /> <span>{c.label}</span>
          </button>
        {/each}
      </div>
      <div class="layer" use:portal>
        {#if ixSheet}
          <div class="backdrop" transition:fade={{ duration: d(160) }} onclick={() => (ixSheet = false)} role="presentation"></div>
          <div class="sheet" role="dialog" aria-modal="true" aria-label={t('search.searchIn')} tabindex="-1" use:holdFocus transition:fly={{ y: 320, duration: d(280), easing: cubicOut }}>
            <div class="grip"></div>
            <div class="s-head">
              <span>{t('search.searchIn')}</span>
              <button type="button" class="link" onclick={() => (selected = null)}>{t('search.all')}</button>
            </div>
            <div class="s-items">
              {#each indexers as ix (ix.id)}
                {@const on = !selected || selected.includes(ix.id)}
                <button type="button" class="s-item" class:on onclick={() => { haptic('tick'); toggleIndexer(ix.id); }}>
                  <span class="check" class:on>{#if on}<Icon name="check" size={13} stroke={3} />{/if}</span>
                  <span class="truncate">{ix.name || ix.url}</span>
                </button>
              {/each}
            </div>
            <button class="btn primary s-done" onclick={() => { ixSheet = false; if (S.searched && active.length) search(); }}>{t('common.ok')}</button>
          </div>
        {/if}
      </div>
    {:else}
    <form class="bar" onsubmit={search}>
      <Icon name="search" size={18} />
      <input class="q" placeholder={t('search.placeholder')} bind:value={S.query} spellcheck="false" />
      <div class="picker-wrap">
        <button type="button" class="pill" class:partial={selected} onclick={(e) => { e.stopPropagation(); pickerOpen = !pickerOpen; }}>
          <Icon name="layers" size={14} /> {pickerLabel} <Icon name="chevron-down" size={13} />
        </button>
        {#if pickerOpen}
          <div class="popover card" transition:scale={{ start: 0.95, duration: d(160), easing: cubicOut }} onclick={(e) => e.stopPropagation()} role="presentation">
            <div class="pop-head">
              <span>{t('search.searchIn')}</span>
              <button type="button" class="link" onclick={() => (selected = null)}>{t('search.all')}</button>
            </div>
            {#each indexers as ix (ix.id)}
              {@const on = !selected || selected.includes(ix.id)}
              <button type="button" class="pop-item" onclick={() => toggleIndexer(ix.id)}>
                <span class="check" class:on>{#if on}<Icon name="check" size={12} stroke={3} />{/if}</span>
                <span class="truncate">{ix.name || ix.url}</span>
              </button>
            {/each}
          </div>
        {/if}
      </div>
      <Select class="cat" bind:value={category} title={t('search.category')} options={CATEGORIES.map((c) => ({ value: c.id, label: c.label }))} />
      <button class="btn primary" type="submit" disabled={loading && !S.searched}>
        {#if loading}<Icon name="loader" size={15} class="spin" />{:else}<Icon name="search" size={15} />{/if} {t('nav.search')}
      </button>
    </form>
    {/if}

    {#if S.searched}
      <div class="status" in:fade={{ duration: d(200) }}>
        {#each active as ix (ix.id)}
          {@const r = S.perIndexer[ix.id]}
          <span class="ist {r?.state ?? 'loading'}" title={r?.error ?? ''}>
            {#if !r || r.state === 'loading'}
              <Icon name="loader" size={12} class="spin" />
            {:else if r.state === 'ok'}
              <span class="dot ok"></span>
            {:else}
              <Icon name="alert-triangle" size={12} />
            {/if}
            <strong>{ix.name || ix.url}</strong>
            {#if r?.state === 'ok'}
              <span class="muted">{r.total != null && r.total > r.items.length ? t('search.ofTotal', { n: num(r.items.length), total: num(r.total) }) : num(r.items.length)} · {t('time.s', { n: num(r.ms / 1000, { minimumFractionDigits: 1, maximumFractionDigits: 1 }) })}</span>
            {:else if r?.state === 'error'}
              <span class="e truncate">{r.error}</span>
            {/if}
          </span>
        {/each}
      </div>

      <div class="toolbar">
        <span class="count">
          {tn('search.results', groups.length)}
          {#if ui.settings.searchDedup && merged > 0}<span class="chip accent" title={t('search.mergedTitle')}>{tn('search.merged', merged)}</span>{/if}
        </span>
        <Select class="sort" bind:value={sort} options={SORTS.map((s) => ({ value: s.id, label: s.label }))} />
      </div>

      {#if nntp && (vias.length > 1 || remote.active) && viaHint && groups.length}
        <div class="via-hint" out:slide={{ duration: d(200) }}>
          <Icon name="zap" size={15} />
          <span>{t('via.hint')}</span>
          <button class="icon-btn" onclick={() => seenViaHint()} aria-label={t('common.close')}><Icon name="x" size={14} /></button>
        </div>
      {/if}

      <div class="list">
        {#each groups as g, i (g.key)}
          {@const a = actOf(g)}
          <article class="res card" class:open={S.expanded === g.key} in:fly={{ y: 10, duration: d(260), delay: d(Math.min(i, 15) * 18), easing: cubicOut }}>
            <div class="r-row">
              <div class="r-main" onclick={() => (S.expanded = S.expanded === g.key ? null : g.key)} role="presentation">
                <div class="r-title selectable" title={g.title}>{g.title}</div>
                <div class="r-meta">
                  {#if g.category}<span class="chip muted">{g.category}</span>{/if}
                  <span class="strong">{f.bytes(g.size)}</span>
                  {#if g.date}<span>· {f.ago(g.date)}</span>{/if}
                  {#if g.grabs != null}<span>· {tn('search.grabs', g.grabs)}</span>{/if}
                  {#if g.password}<span class="chip warn" title={t('search.passwordTitle')}><Icon name="lock" size={10} stroke={2.6} /> {t('common.password')}</span>{/if}
                  <span class="ixs">
                    <span class="chip info">{g.indexers[0]}</span>
                    {#if g.indexers.length > 1}<span class="chip accent" title={g.indexers.join(', ')}>+{g.indexers.length - 1}</span>{/if}
                  </span>
                </div>
              </div>
              <div class="r-actions">
                {#if nntp}
                  <button class="btn sm hold-ring dl {a === 'queued' ? 'done' : 'primary'}" onclick={(e) => download(g, g.sources, null, e.currentTarget)} disabled={a === 'working' || a === 'saving'}
                    use:longpress={{ onlong: (el) => downloadWith(g, g.sources, el) }} title={vias.length > 1 ? t('via.hint') : undefined}>
                    {#if a === 'working'}<Icon name="loader" size={14} class="spin" /> {t('search.adding')}
                    {:else if a === 'queued'}<Icon name="check" size={14} /> {t('status.queued')}
                    {:else}<Icon name="download" size={14} /> {t('common.download')}{/if}
                  </button>
                {/if}
                <button class="btn sm {nntp ? 'ghost' : 'primary'}" onclick={() => saveNzb(g)} disabled={a === 'working' || a === 'saving'} title={t('search.saveNzbTitle')}>
                  {#if a === 'saving'}<Icon name="loader" size={14} class="spin" />
                  {:else if a === 'saved'}<Icon name="check" size={14} />
                  {:else}<Icon name="file" size={14} />{/if}
                  {nntp ? '.nzb' : a === 'saved' ? t('search.saved') : t('common.saveNzb')}
                </button>
                <button class="icon-btn chev" class:rot={S.expanded === g.key} onclick={() => (S.expanded = S.expanded === g.key ? null : g.key)} title={t('common.details')}><Icon name="chevron-down" size={16} /></button>
              </div>
            </div>
            {#if S.expanded === g.key}
              <div class="sources" transition:slide={{ duration: d(220) }}>
                {#each g.sources as s}
                  <div class="src">
                    <span class="chip info">{s.indexerName}</span>
                    <span class="truncate s-title raw" title={s.title}>{s.title}</span>
                    <span class="muted">{f.bytes(s.size)}</span>
                    <span class="muted">{s.date ? f.ago(s.date) : ''}</span>
                    <span class="muted">{s.grabs != null ? t('search.grabsShort', { n: num(s.grabs) }) : ''}</span>
                    <span class="s-act">
                      {#if s.details}<button class="icon-btn" title={t('search.openInIndexer')} onclick={() => openUrl(s.details)}><Icon name="external" size={14} /></button>{/if}
                      {#if nntp}<button class="icon-btn hold-ring" disabled={a === 'working' || a === 'saving'} title={t('search.downloadFrom')} aria-label={t('search.downloadFrom')} onclick={(e) => download(g, [s], null, e.currentTarget)} use:longpress={{ onlong: (el) => downloadWith(g, [s], el) }}><Icon name="download" size={14} /></button>{/if}
                      <button class="icon-btn" disabled={a === 'working' || a === 'saving'} title={t('search.saveFrom')} aria-label={t('search.saveFrom')} onclick={() => saveNzb(g, [s])}><Icon name="file" size={14} /></button>
                    </span>
                  </div>
                {/each}
              </div>
            {/if}
          </article>
        {:else}
          {#if !loading}
            <div class="empty-inline" in:fade={{ duration: d(200) }}>
              <Icon name="search" size={30} stroke={1.6} />
              <p>{S.lastQuery ? t('search.noResultsFor', { query: S.lastQuery }) : t('search.noResults')}</p>
            </div>
          {:else}
            {#each Array(6) as _, i}
              <div class="skeleton card" style="animation-delay:{i * 90}ms"></div>
            {/each}
          {/if}
        {/each}
      </div>

      {#if hasMore && !loading}
        <div class="more"><button class="btn" onclick={loadMore}><Icon name="chevron-down" size={15} /> {t('search.loadMore')}</button></div>
      {/if}
    {:else}
      <div class="hint" in:fade={{ duration: d(250) }}>
        <div class="orb"><div class="orb-ring"></div><Icon name="search" size={30} stroke={2} /></div>
        <h3>{t('search.hintTitle')}</h3>
        <p>
          {active.length === indexers.length ? t('search.hintAll') : tn('search.hintSome', active.length)}
          {#if ui.settings.searchDedup}{t('search.hintDedup')}{/if}
        </p>
        <button class="btn" onclick={() => search()}><Icon name="sparkles" size={15} /> {t('search.latest')}</button>
      </div>
    {/if}
  {/if}
</div>

<style>
  .view { padding: 26px 30px 40px; max-width: 1240px; margin: 0 auto; }
  .head { display: flex; align-items: flex-end; justify-content: space-between; gap: 20px; }
  h1 { margin: 0; font-family: var(--font-display); font-size: 26px; font-weight: 700; }
  .subtitle { margin: 4px 0 0; color: var(--text-2); }

  .bar {
    margin-top: 20px;
    display: flex; align-items: center; gap: 10px;
    height: 54px; padding: 0; padding-inline: 18px 8px;
    border-radius: 14px;
    border: 1px solid var(--border-2);
    background: var(--panel);
    color: var(--muted);
    position: relative; z-index: 5;
    transition: border-color 0.2s, box-shadow 0.25s;
  }
  .bar:focus-within { border-color: rgba(var(--accent-rgb), 0.7); box-shadow: 0 0 0 4px rgba(var(--accent-rgb), 0.12), 0 10px 30px -15px rgba(var(--accent-rgb), 0.7); }
  .q { flex: 1; min-width: 0; height: 100%; border: none; outline: none; background: transparent; color: var(--text); font-size: 14.5px; user-select: text; }
  .q::placeholder { color: var(--muted); }
  .picker-wrap { position: relative; }
  .pill {
    display: inline-flex; align-items: center; gap: 7px;
    height: 36px; padding: 0 12px;
    border-radius: 10px; border: 1px solid var(--border-2);
    background: var(--panel-2); color: var(--text-2);
    font-size: 13px; font-weight: 600; cursor: pointer; white-space: nowrap;
  }
  .pill:hover { background: var(--panel-3); color: var(--text); }
  .pill.partial { border-color: rgba(var(--accent-rgb), 0.45); color: var(--text); }
  :global(.select.cat) { width: 190px; height: 36px; }
  .popover {
    position: absolute; inset-inline-end: 0; top: 44px; z-index: 40;
    width: 250px; padding: 6px;
    max-height: 320px; overflow-y: auto;
    background: var(--panel-2); box-shadow: var(--shadow);
    transform-origin: top var(--end);
  }
  .pop-head { display: flex; justify-content: space-between; align-items: center; padding: 6px 10px 8px; font-size: 11px; text-transform: uppercase; letter-spacing: 0.08em; color: var(--muted); font-weight: 650; }
  .link { border: none; background: none; color: var(--accent-2); cursor: pointer; font-size: 12px; font-weight: 600; text-transform: none; letter-spacing: 0; }
  .pop-item { width: 100%; height: 34px; display: flex; align-items: center; gap: 10px; padding: 0 10px; border: none; border-radius: 7px; background: transparent; cursor: pointer; font-size: 13px; text-align: start; }
  .pop-item:hover { background: var(--panel-3); }
  .check { width: 18px; height: 18px; border-radius: 5px; border: 1.5px solid var(--border-2); display: grid; place-items: center; flex-shrink: 0; transition: all 0.15s; }
  .check.on { background: var(--grad-diag); border-color: transparent; color: #fff; }

  /* Móvil: barra de búsqueda con botón redondo y chips de categoría que se desplazan en horizontal. */
  .bar.m { flex-wrap: nowrap; height: 52px; padding: 0; padding-inline: 16px 6px; gap: 10px; margin-top: 14px; border-radius: 16px; }
  .bar.m .q { height: 100%; font-size: 16px; flex: 1 1 auto; }
  .clear { width: 30px; height: 30px; border: none; border-radius: 50%; display: grid; place-items: center; background: var(--panel-3); color: var(--text-2); flex-shrink: 0; }
  .go {
    width: 40px; height: 40px; flex-shrink: 0;
    border: none; border-radius: 12px;
    display: grid; place-items: center;
    color: #fff; background: var(--grad-diag);
    box-shadow: 0 6px 16px -6px rgba(var(--accent-rgb), 0.9);
    transition: transform 0.15s var(--ease), opacity 0.2s;
  }
  .go:active { transform: scale(0.92); }
  .go:disabled { opacity: 0.6; }
  .filters {
    position: relative;
    display: flex; align-items: center; gap: 8px;
    margin: 10px -14px 0; padding: 2px 14px 4px;
    overflow-x: auto; scrollbar-width: none;
    scroll-snap-type: x proximity;
    -webkit-mask: linear-gradient(calc(90deg * var(--dir)), transparent, #000 14px, #000 calc(100% - 22px), transparent);
    mask: linear-gradient(calc(90deg * var(--dir)), transparent, #000 14px, #000 calc(100% - 22px), transparent);
  }
  .filters::-webkit-scrollbar { display: none; }
  .fchip {
    flex-shrink: 0; scroll-snap-align: center;
    display: inline-flex; align-items: center; gap: 7px;
    height: 36px; padding: 0 14px;
    border-radius: 999px;
    border: 1px solid var(--border-2);
    background: var(--panel);
    color: var(--text-2);
    font-size: 13.5px; font-weight: 600; white-space: nowrap;
    -webkit-tap-highlight-color: transparent;
    transition: background 0.2s, color 0.2s, border-color 0.2s, transform 0.15s var(--ease), box-shadow 0.25s;
  }
  .fchip:active { transform: scale(0.94); }
  .fchip.on {
    color: #fff; border-color: transparent;
    background: linear-gradient(135deg, rgba(var(--accent-rgb), 0.95), rgba(var(--accent-rgb), 0.65));
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.25), 0 6px 16px -8px rgba(var(--accent-rgb), 0.9);
  }
  .fchip.ix { color: var(--text); background: var(--panel-2); }
  .fchip.ix.partial { border-color: rgba(var(--accent-rgb), 0.55); }
  .fsep { width: 1px; height: 22px; background: var(--border-2); flex-shrink: 0; }
  .layer { display: contents; }
  .backdrop { position: fixed; inset: 0; z-index: 250; background: rgba(5, 6, 10, 0.62); backdrop-filter: blur(4px); }
  .sheet {
    position: fixed; inset-inline-start: 0; inset-inline-end: 0; bottom: 0; z-index: 251;
    max-height: 75vh; display: flex; flex-direction: column;
    padding: 8px 12px calc(14px + env(safe-area-inset-bottom, 0px));
    background: linear-gradient(180deg, rgba(255, 255, 255, 0.025), transparent 120px), var(--panel);
    border: 1px solid var(--border-2); border-bottom: none;
    border-radius: 22px 22px 0 0;
    box-shadow: var(--shadow);
  }
  .grip { width: 38px; height: 4px; border-radius: 4px; background: var(--panel-4); margin: 2px auto 10px; flex-shrink: 0; }
  .s-head { display: flex; justify-content: space-between; align-items: center; padding: 0 10px 8px; font-size: 12px; text-transform: uppercase; letter-spacing: 0.08em; color: var(--muted); font-weight: 650; }
  .s-head .link { font-size: 14px; }
  .s-items { overflow-y: auto; }
  .s-item { width: 100%; min-height: 50px; display: flex; align-items: center; gap: 14px; padding: 0 12px; border: none; border-radius: 12px; background: transparent; color: var(--text-2); font-size: 15px; text-align: start; }
  .s-item.on { color: var(--text); }
  .s-item:active { background: var(--panel-3); }
  .s-item .check { width: 22px; height: 22px; border-radius: 7px; }
  .s-done { margin-top: 10px; height: 46px; border-radius: 14px; font-size: 15px; }

  .status { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 14px; }
  .ist { display: inline-flex; align-items: center; gap: 7px; height: 28px; padding: 0 11px; border-radius: 99px; background: var(--panel); border: 1px solid var(--border); font-size: 12.5px; max-width: 420px; }
  .ist.error { border-color: rgba(248, 113, 113, 0.35); color: #fca5a5; }
  .ist .e { color: #fca5a5; }
  .ist.loading { color: var(--text-2); }

  .toolbar { display: flex; align-items: center; justify-content: space-between; margin: 18px 0 10px; }
  .count { display: flex; align-items: center; gap: 10px; color: var(--text-2); font-weight: 560; }
  :global(.select.sort) { width: 180px; height: 34px; }

  .list { display: flex; flex-direction: column; gap: 8px; }
  .via-hint {
    display: none; align-items: center; gap: 10px;
    margin-top: 12px; padding: 10px 0; padding-inline: 14px 8px;
    border-radius: 14px; font-size: 12.5px; color: var(--text-2);
    background: rgba(var(--accent-rgb), 0.1); border: 1px solid rgba(var(--accent-rgb), 0.25);
    animation: hint-in 0.45s var(--ease);
  }
  .via-hint > :global(svg) { color: var(--accent-2); flex-shrink: 0; }
  .via-hint span { flex: 1; }
  @keyframes hint-in { from { opacity: 0; transform: translateY(-6px); } }
  .res { padding: 12px 0; padding-inline: 16px 12px; transition: border-color 0.2s, background 0.2s; }
  .res:hover { border-color: var(--border-2); }
  .res.open { border-color: rgba(var(--accent-rgb), 0.35); }
  .r-row { display: flex; align-items: center; gap: 14px; }
  .r-main { flex: 1; min-width: 0; cursor: pointer; }
  .r-title { font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .r-meta { display: flex; align-items: center; gap: 7px; margin-top: 5px; font-size: 12.5px; color: var(--text-2); flex-wrap: wrap; }
  .strong { color: var(--text); font-weight: 600; font-variant-numeric: tabular-nums; }
  .ixs { display: inline-flex; gap: 4px; margin-inline-start: 2px; }
  .r-actions { display: flex; align-items: center; gap: 6px; flex-shrink: 0; }
  .chev :global(svg) { transition: transform 0.25s var(--ease); }
  .chev.rot :global(svg) { transform: rotate(180deg); }
  .sources { margin-top: 12px; padding-top: 10px; border-top: 1px solid var(--border); display: flex; flex-direction: column; gap: 2px; }
  .src { display: grid; grid-template-columns: auto 1fr 76px 90px 72px auto; gap: 10px; align-items: center; padding: 5px 6px; border-radius: 8px; font-size: 12.5px; }
  .src:hover { background: var(--panel-2); }
  .s-title { color: var(--text-2); }
  .s-act { display: flex; gap: 2px; }
  .skeleton { height: 68px; background: linear-gradient(calc(90deg * var(--dir)), var(--panel) 0%, var(--panel-2) 50%, var(--panel) 100%); background-size: 200% 100%; animation: shimmer-bg 1.3s ease-in-out infinite; }
  @keyframes shimmer-bg { 0% { background-position: 100% 0; } 100% { background-position: -100% 0; } }
  .more { display: flex; justify-content: center; margin-top: 16px; }

  .empty, .hint { text-align: center; padding: 50px 20px; display: flex; flex-direction: column; align-items: center; gap: 6px; margin-top: 20px; }
  .empty h3, .hint h3 { margin: 12px 0 0; font-family: var(--font-display); font-size: 19px; }
  .empty p, .hint p { margin: 4px 0 14px; color: var(--text-2); max-width: 460px; line-height: 1.5; }
  .empty-inline { text-align: center; padding: 40px; color: var(--muted); display: flex; flex-direction: column; align-items: center; gap: 4px; }
  .orb {
    position: relative; width: 84px; height: 84px; border-radius: 50%;
    display: grid; place-items: center; color: #fff;
    background: radial-gradient(circle at 30% 25%, rgba(255, 255, 255, 0.35), transparent 45%), var(--grad-diag);
    box-shadow: 0 20px 60px -15px rgba(var(--accent-rgb), 0.8);
    animation: float 4s ease-in-out infinite;
  }
  .orb.small { width: 64px; height: 64px; }
  .orb-ring { position: absolute; inset: -12px -26px; border-radius: 50%; border: 2px solid rgba(var(--accent-rgb), 0.45); transform: rotate(-18deg); animation: ring 6s linear infinite; }
  @keyframes float { 50% { transform: translateY(-8px); } }
  @keyframes ring { to { transform: rotate(342deg); } }

  @media (max-width: 720px) {
    .view { padding: 16px 14px 28px; }
    .head { align-items: flex-start; gap: 12px; }
    h1 { font-size: 23px; }
    .subtitle { font-size: 13px; }
    .head .btn { flex-shrink: 0; }
    .bar { flex-wrap: wrap; height: auto; padding: 4px 0 8px; padding-inline: 14px 8px; gap: 8px; margin-top: 14px; }
    .q { flex: 1 1 calc(100% - 30px); height: 44px; font-size: 16px; }
    .picker-wrap { flex: 0 0 auto; }
    :global(.select.cat) { flex: 1 1 0; width: auto; min-width: 0; }
    .bar .btn.primary { flex: 1 0 100%; }
    .popover { inset-inline-start: 0; inset-inline-end: auto; transform-origin: top var(--start); width: min(280px, calc(100vw - 48px)); }
    .toolbar { flex-wrap: wrap; gap: 8px; }
    :global(.select.sort) { width: auto; min-width: 150px; max-width: 60%; }
    .res { padding: 12px; }
    .r-row { flex-wrap: wrap; gap: 10px; }
    .r-main { flex-basis: 100%; }
    .r-title { white-space: normal; word-break: break-all; display: -webkit-box; -webkit-line-clamp: 2; line-clamp: 2; -webkit-box-orient: vertical; }
    .r-actions { width: 100%; justify-content: flex-end; }
    .r-actions .dl { flex: 1; height: 40px; border-radius: 12px; font-size: 14px; }
    .r-actions .dl.done { background: rgba(52, 211, 153, 0.12); border-color: rgba(52, 211, 153, 0.35); color: #6ee7b7; }
    .via-hint { display: flex; }
    .src { grid-template-columns: auto 1fr auto auto; row-gap: 4px; }
    .ist { max-width: 100%; }
    .empty, .hint { padding: 30px 8px; }
  }
</style>
