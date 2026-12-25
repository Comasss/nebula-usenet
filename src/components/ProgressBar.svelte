<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  import { isAndroid } from '../lib/platform.js';
  // indeterminate: sin progreso conocido (un tramo que va y viene).
  let { value = 0, kind = 'accent', active = false, height = 8, indeterminate = false } = $props();
  const pct = $derived(Math.max(0, Math.min(100, value || 0)));
</script>

<div class="pbar {kind}" class:active class:indeterminate style="height:{height}px" role="progressbar" aria-valuenow={indeterminate ? undefined : pct} aria-valuemin="0" aria-valuemax="100">
  <!-- En Android el avance se anima con transform (scaleX) en vez de width: no recalcula el diseño. -->
  <div class="fill" style={isAndroid ? `--p:${pct / 100}` : `width:${pct}%`}></div>
</div>

<style>
  .pbar {
    position: relative;
    width: 100%;
    background: var(--panel-3);
    border-radius: 999px;
    overflow: hidden;
  }
  .fill {
    position: relative;
    height: 100%;
    min-width: 0;
    border-radius: inherit;
    background: var(--grad);
    transition: width 0.7s var(--ease), background 0.4s;
    overflow: hidden;
  }
  .active .fill { box-shadow: 0 0 16px -2px rgba(var(--accent-rgb), 0.7); }
  .active .fill::after {
    content: '';
    position: absolute;
    inset: 0;
    background: linear-gradient(calc(90deg * var(--dir)), transparent 0%, rgba(255, 255, 255, 0.32) 50%, transparent 100%);
    transform: translateX(calc(-100% * var(--dir)));
    animation: shimmer 1.8s ease-in-out infinite;
  }
  .paused .fill, .muted .fill { background: #454b5e; box-shadow: none; }
  .info .fill { background: linear-gradient(calc(90deg * var(--dir)), #3b82f6, #60a5fa); box-shadow: 0 0 14px -3px rgba(96, 165, 250, 0.7); }
  .warn .fill { background: linear-gradient(calc(90deg * var(--dir)), #f59e0b, #fbbf24); box-shadow: 0 0 14px -3px rgba(251, 191, 36, 0.7); }
  .teal .fill { background: linear-gradient(calc(90deg * var(--dir)), #14b8a6, #34d399); box-shadow: 0 0 14px -3px rgba(45, 212, 191, 0.7); }
  .ok .fill { background: linear-gradient(calc(90deg * var(--dir)), #10b981, #34d399); }
  .err .fill { background: linear-gradient(calc(90deg * var(--dir)), #ef4444, #f87171); }
  /* Android: la barra ocupa todo el ancho y se escala desde la izquierda. Se ve casi igual,
     pero con porcentajes bajos el resplandor (box-shadow) y la esquina redondeada de la
     derecha se aplanan, porque el escalado también los estrecha. */
  :global(html.android) .pbar:not(.indeterminate) .fill {
    width: 100%;
    transform: scaleX(var(--p, 0));
    transform-origin: var(--start);
    transition: transform 0.7s var(--ease), background 0.4s;
  }
  .indeterminate .fill { width: 35% !important; animation: slide 1.6s ease-in-out infinite; transition: none; }
  .indeterminate .fill::after { display: none; }
  @keyframes slide {
    from { transform: translateX(calc(-100% * var(--dir))); }
    to { transform: translateX(calc(290% * var(--dir))); }
  }
  @keyframes shimmer {
    to { transform: translateX(calc(100% * var(--dir))); }
  }
</style>
