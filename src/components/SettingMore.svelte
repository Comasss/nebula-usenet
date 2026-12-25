<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // Parte de una tarjeta de Ajustes que empieza recogida: lo que casi nadie cambia («Avanzado») o una
  // explicación larga. Cerrada, dice qué hay dentro para encontrarlo sin abrirla.
  import { getContext } from 'svelte';
  import { slide } from 'svelte/transition';
  import { cubicOut } from 'svelte/easing';
  import Icon from './Icon.svelte';
  import { t } from '../lib/i18n.svelte.js';
  import { d } from '../lib/state.svelte.js';

  // `rows`: dentro hay ajustes, así que al buscar se abre sola (cada fila se oculta si no coincide).
  let { label = null, hint = '', rows = true, children } = $props();
  const search = getContext('settings-search');
  const searching = $derived(rows && !!search?.q);
  let open = $state(false);
</script>

{#if !searching}
  <button type="button" class="more" class:open aria-expanded={open} onclick={() => (open = !open)}>
    <span class="arrow"><Icon name="chevron-right" size={16} /></span>
    <span class="text">
      <span class="label">{label ?? t('indexer.advanced')}</span>
      {#if hint && !open}<small class="truncate">{hint}</small>{/if}
    </span>
  </button>
{/if}
{#if open || searching}
  <div class="inside" class:open={!searching} transition:slide={{ duration: d(200), easing: cubicOut }}>
    {@render children()}
  </div>
{/if}

<style>
  .more {
    display: flex; align-items: center; gap: 12px;
    width: 100%; min-height: 50px; padding: 9px 18px;
    border: none; border-top: 1px solid var(--border);
    background: transparent; color: var(--text-2);
    font: inherit; text-align: start; cursor: pointer;
    transition: background 0.15s;
  }
  .more:hover { background: rgba(255, 255, 255, 0.02); }
  .arrow { display: grid; flex-shrink: 0; color: var(--muted); transition: transform 0.2s var(--ease); }
  .more.open .arrow { transform: rotate(90deg); }
  .text { flex: 1; min-width: 0; display: flex; flex-direction: column; }
  .label { font-weight: 560; }
  small { font-size: 12px; color: var(--muted); margin-top: 1px; }
  .inside.open { border-top: 1px solid var(--border); background: rgba(0, 0, 0, 0.12); }
  @media (max-width: 720px) {
    .more { padding: 9px 14px; }
  }
</style>
