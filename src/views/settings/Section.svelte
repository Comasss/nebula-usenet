<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // Una sección, con su título. Si la página ya se llama así, no se repite. Al buscar, el título dice de dónde es
  // y lleva allí.
  import { getContext } from 'svelte';
  import { fly } from 'svelte/transition';
  import Icon from '../../components/Icon.svelte';
  import { fold } from '../../lib/format.js';
  import { groupTitle, placeOf, searchText, sectionTitle, subTitle } from '../../lib/settingsNav.js';
  import { d } from '../../lib/state.svelte.js';

  // `sub`: la subcategoría que se está viendo.
  let { id, icon, card = true, sub, children } = $props();
  const search = getContext('settings-search');
  // Si coincide el nombre de la sección, se muestra entera.
  const hit = $derived(!!search.q && fold(searchText(id)).includes(search.q));
</script>

<section id="sec-{id}" class:hit in:fly={{ y: 8, duration: search.q ? 0 : d(200) }}>
  {#if search.q}
    <h2><button type="button" class="jump" onclick={() => search.go(id)}><Icon name={icon} size={18} /> {sectionTitle(id)} <small>{groupTitle(placeOf(id).group)}</small> <Icon name="chevron-right" size={14} /></button></h2>
  {:else if sub.sections.length > 1 && sectionTitle(id) !== subTitle(sub.id)}
    <h2><Icon name={icon} size={18} /> {sectionTitle(id)}</h2>
  {/if}
  {#if card}
    <div class="card group">{@render children()}</div>
  {:else}
    {@render children()}
  {/if}
</section>

<style>
  section { margin-bottom: 26px; }
  h2 { display: flex; align-items: center; gap: 10px; font-size: 15px; font-weight: 650; margin: 0 0 12px; color: var(--text); }
  h2 :global(svg) { color: var(--accent-2); }
  .jump { display: flex; align-items: center; gap: 10px; padding: 0; border: none; background: none; color: inherit; font: inherit; text-align: start; cursor: pointer; }
  .jump small { font-size: 12px; font-weight: 500; color: var(--muted); }
  .jump :global(svg:last-child) { color: var(--muted); }
  .jump:hover small, .jump:hover :global(svg:last-child) { color: var(--text-2); }
  .group { overflow: hidden; }
  @media (max-width: 720px) {
    section { margin-bottom: 24px; }
  }
</style>
