<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // Fila que lleva a otra página de Ajustes: icono de color, nombre y una línea con lo que hay dentro.
  import Icon from './Icon.svelte';

  let { icon, hue = 260, label, sub = '', badge = 0, onclick } = $props();
</script>

<button type="button" class="row" {onclick} style="--h:{hue}">
  <span class="tile"><Icon name={icon} size={17} stroke={2.2} /></span>
  <span class="text">
    <strong>{label}</strong>
    {#if sub}<small>{sub}</small>{/if}
  </span>
  {#if badge}<span class="badge">{badge}</span>{/if}
  <Icon name="chevron-right" size={16} />
</button>

<style>
  .row {
    display: flex; align-items: center; gap: 13px;
    width: 100%; min-height: 60px; padding: 8px 14px;
    border: none; background: transparent; color: var(--text-2);
    font: inherit; text-align: start; cursor: pointer;
    transition: background 0.15s;
  }
  .row:not(:first-child) { border-top: 1px solid rgba(255, 255, 255, 0.04); }
  .row:active { background: rgba(255, 255, 255, 0.04); }
  .row:active .tile { transform: scale(0.9); }
  @media (hover: hover) {
    .row:hover { background: rgba(255, 255, 255, 0.03); }
  }
  .tile {
    width: 36px; height: 36px; border-radius: 11px; flex-shrink: 0;
    display: grid; place-items: center;
    color: hsl(var(--h) 90% 78%);
    background: linear-gradient(135deg, hsl(var(--h) 70% 45% / 0.35), hsl(var(--h) 70% 35% / 0.18));
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.12), inset 0 0 0 1px hsl(var(--h) 70% 60% / 0.25);
    transition: transform 0.25s cubic-bezier(0.34, 1.56, 0.64, 1);
  }
  .text { display: flex; flex-direction: column; flex: 1; min-width: 0; }
  strong { color: var(--text); font-size: 15px; font-weight: 600; }
  small { font-size: 12.5px; line-height: 1.35; color: var(--muted); }
  .badge { min-width: 22px; height: 22px; padding: 0 7px; border-radius: 999px; display: grid; place-items: center; font-size: 11.5px; font-weight: 700; color: #fff; background: #dc5050; }
  .row > :global(svg:last-child) { color: var(--muted); flex-shrink: 0; }
</style>
