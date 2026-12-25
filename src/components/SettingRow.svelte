<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  import Switch from './Switch.svelte';
  import Icon from './Icon.svelte';
  import { getContext } from 'svelte';
  import { fold } from '../lib/format.js';

  let { label, description = '', checked = undefined, onchange = null, disabled = false, icon = null, keywords = '', wide = false, children } = $props();
  const isToggle = $derived(checked !== undefined);
  // Buscador de Ajustes: la fila se oculta si no coincide con lo escrito.
  const search = getContext('settings-search');
  const miss = $derived(!!search?.q && !fold(`${label} ${description} ${keywords}`).includes(search.q));
</script>

<div
  class="srow"
  class:clickable={isToggle && !disabled}
  class:disabled
  class:custom={!isToggle}
  class:wide
  class:miss
  onclick={() => isToggle && !disabled && onchange?.(!checked)}
  role="presentation">
  {#if icon}
    <div class="s-icon"><Icon name={icon} size={17} /></div>
  {/if}
  <div class="text">
    <div class="s-label">{label}</div>
    {#if description}<div class="s-desc">{description}</div>{/if}
  </div>
  <div class="control">
    {#if isToggle}
      <Switch {checked} {onchange} {disabled} {label} />
    {:else}
      {@render children?.()}
    {/if}
  </div>
</div>

<style>
  .srow {
    display: flex;
    align-items: center;
    gap: 14px;
    padding: 13px 18px;
    border-top: 1px solid var(--border);
    transition: background 0.15s;
  }
  .srow:first-child { border-top: none; }
  .srow.miss { display: none; }
  .srow.clickable { cursor: pointer; }
  .srow.clickable:hover { background: rgba(255, 255, 255, 0.02); }
  .srow.disabled { opacity: 0.5; }
  .s-icon {
    width: 32px; height: 32px;
    border-radius: 9px;
    display: grid; place-items: center;
    background: var(--panel-3);
    color: var(--text-2);
    flex-shrink: 0;
  }
  .text { flex: 1; min-width: 0; }
  .s-label { font-weight: 560; }
  .s-desc { font-size: 12.5px; color: var(--muted); margin-top: 2px; line-height: 1.4; }
  .control { flex-shrink: 0; display: flex; align-items: center; gap: 8px; }
  /* Con mucho texto y controles anchos: los controles, debajo. */
  .srow.wide { flex-wrap: wrap; }
  .srow.wide .control { width: 100%; padding-inline-start: 46px; }
  .srow.wide .control :global(.input) { flex: 1; min-width: 0; }
  /* Móvil: los controles que caben al lado del texto se quedan ahí; los anchos (rutas, listas…) bajan
     a su propia línea y la ocupan entera. */
  @media (max-width: 720px) {
    .srow { padding: 12px 14px; gap: 12px; }
    .srow.custom { flex-wrap: wrap; }
    .srow.custom .text { flex: 1000 1 170px; }
    .srow.custom .control { flex: 1 0 auto; max-width: 100%; padding-inline-start: 0; justify-content: flex-end; }
    .srow.custom .control :global(.input:not(.small)) { flex: 1; min-width: 0; }
    .srow.custom .control :global(.select) { flex: 1; }
  }
</style>
