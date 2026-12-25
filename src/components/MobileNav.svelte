<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // Navegación de la versión móvil: barra flotante de cristal líquido con las vistas principales.
  // Una "lente" de cristal marca la pestaña activa y se desliza con un muelle; se puede arrastrar
  // el dedo por la barra para cambiar de pestaña. Indexadores, servidores, debrid y el registro
  // están dentro de Configuración.
  // Rendimiento: el desenfoque vive en la propia barra y no cambia; la lente es una capa aparte
  // que solo se mueve con transform, y las pestañas crecen con la misma curva que la lente.
  import { t, side } from '../lib/i18n.svelte.js';
  import Icon from './Icon.svelte';
  import { ui } from '../lib/state.svelte.js';
  import { remote } from '../lib/remote.svelte.js';
  import { upd } from '../lib/updater.svelte.js';
  import { haptic } from '../lib/feedback.js';
  import { onMount } from 'svelte';

  // La barra entra cuando la primera vista ya está pintada, así el cristal no compite con el
  // arranque de la app.
  let shown = $state(false);
  onMount(() => {
    const id = requestAnimationFrame(() => requestAnimationFrame(() => (shown = true)));
    return () => cancelAnimationFrame(id);
  });

  const ALL = [
    { id: 'search', icon: 'search', feature: 'indexers' },
    { id: 'downloads', icon: 'download', feature: 'nntp' },
    { id: 'history', icon: 'history', feature: 'nntp' },
    { id: 'stats', icon: 'chart' },
    { id: 'settings', icon: 'settings' },
  ];
  // Vistas que viven dentro de Configuración.
  const IN_SETTINGS = ['settings', 'indexers', 'servers', 'debrid', 'logs'];

  const items = $derived(
    ALL.filter((i) => !i.feature || (i.feature === 'nntp' ? !!remote.active || ui.settings?.featureNntp !== false : ui.settings?.featureIndexers))
  );
  const activeId = $derived(IN_SETTINGS.includes(ui.view) ? 'settings' : ui.view);
  const active = $derived(Math.max(0, items.findIndex((i) => i.id === activeId)));

  const queueCount = $derived(ui.queue.jobs.length);
  const failedCount = $derived(ui.history.filter((h) => h.status === 'failed').length);
  const errorLogs = $derived(ui.logs.filter((l) => l.level === 'error').length);

  // La pestaña activa es más ancha y es la única que muestra su nombre.
  const PAD = 6;
  const GROW = 2;
  let width = $state(0);
  let bar;
  const unit = $derived(items.length ? (width - PAD * 2) / (items.length - 1 + GROW) : 0);
  const tabLeft = (i, act) => PAD + i * unit + (i > act ? (GROW - 1) * unit : 0);
  const tabWidth = (i, act) => (i === act ? GROW * unit : unit);

  // Arrastre de la lente.
  let drag = $state(null); // { x, index } mientras se arrastra
  let press = null;
  let squish = $state(false);
  let lastActive = -1;
  let squishTimer;

  $effect(() => {
    const a = active;
    if (lastActive >= 0 && a !== lastActive) {
      squish = false;
      // Un frame sin la clase para que la animación vuelva a empezar si se cambia muy rápido.
      requestAnimationFrame(() => (squish = true));
      clearTimeout(squishTimer);
      squishTimer = setTimeout(() => (squish = false), 620);
    }
    lastActive = a;
  });

  // tabLeft cuenta desde donde empieza la barra, que en árabe es la derecha; la lente, siempre desde la izquierda.
  const lens = $derived.by(() => {
    if (drag) return { x: drag.x, w: unit * 1.35 };
    const [x, w] = [tabLeft(active, active), tabWidth(active, active)];
    return { x: side() > 0 ? x : width - x - w, w };
  });

  function indexAt(clientX) {
    const r = bar.getBoundingClientRect();
    const x = side() > 0 ? clientX - r.left : r.right - clientX;
    for (let i = items.length - 1; i > 0; i--) if (x >= tabLeft(i, active)) return i;
    return 0;
  }

  function down(e) {
    press = { x: e.clientX, id: e.pointerId, moved: false, index: indexAt(e.clientX) };
  }
  function move(e) {
    if (!press || e.pointerId !== press.id) return;
    if (!press.moved && Math.abs(e.clientX - press.x) < 8) return;
    if (!press.moved) {
      press.moved = true;
      bar.setPointerCapture?.(e.pointerId);
    }
    const r = bar.getBoundingClientRect();
    const w = unit * 1.35;
    const x = Math.max(PAD, Math.min(width - PAD - w, e.clientX - r.left - w / 2));
    const index = indexAt(e.clientX);
    if (index !== press.index) {
      press.index = index;
      haptic('tick');
    }
    drag = { x, index };
  }
  function up(e) {
    if (!press || e.pointerId !== press.id) return;
    const p = press;
    press = null;
    if (p.moved) {
      drag = null;
      go(items[p.index].id, true);
    }
  }

  function go(id, fromDrag = false) {
    if (!fromDrag && press?.moved) return;
    if (id !== activeId || ui.settingsPage) haptic('tap');
    if (id === 'settings' && activeId === 'settings') ui.settingsPage = null;
    ui.view = id;
  }
</script>

{#snippet badge(id)}
  {#if id === 'downloads' && queueCount}
    {#key queueCount}<span class="badge">{queueCount}</span>{/key}
  {:else if id === 'history' && failedCount}
    <span class="badge err">{failedCount}</span>
  {:else if id === 'settings' && errorLogs}
    <span class="badge err small"></span>
  {:else if id === 'settings' && upd.info?.available}
    <span class="badge small upd"></span>
  {/if}
{/snippet}

<div class="fade" aria-hidden="true"></div>
<nav
  class="mnav"
  class:shown
  class:compact={ui.navCompact && !drag}
  class:dragging={!!drag}
  bind:this={bar}
  bind:clientWidth={width}
  onpointerdown={down}
  onpointermove={move}
  onpointerup={up}
  onpointercancel={up}
>
  <span class="rim" aria-hidden="true"></span>
  <span class="sheen" aria-hidden="true"></span>
  {#if unit}
    <div class="lens-track" class:dragging={!!drag} style="transform: translate3d({lens.x}px, 0, 0); width: {lens.w}px" aria-hidden="true">
      <div class="lens" class:squish class:dragging={!!drag}></div>
    </div>
  {/if}
  {#each items as it, i (it.id)}
    <button
      class="tab"
      class:active={drag ? drag.index === i : i === active}
      class:wide={i === active}
      data-nav={it.id}
      data-no-ripple
      onclick={() => go(it.id)}
      aria-label={t(`nav.${it.id}`)}
      aria-current={i === active ? 'page' : undefined}>
      <span class="ic"><Icon name={it.icon} size={21} stroke={i === active ? 2.3 : 2} />{@render badge(it.id)}</span>
      <span class="label">{t(`nav.${it.id}`)}</span>
    </button>
  {/each}
</nav>

<style>
  .fade {
    position: fixed;
    inset-inline-start: 0; inset-inline-end: 0; bottom: 0;
    height: calc(110px + env(safe-area-inset-bottom, 0px));
    background: linear-gradient(180deg, transparent, rgba(9, 10, 15, 0.55) 55%, rgba(9, 10, 15, 0.85));
    pointer-events: none;
    z-index: 58;
  }
  .mnav {
    /* Muelle con un rebote corto (curva de un muelle amortiguado); sin linear(), una cúbica parecida. */
    --spring: cubic-bezier(0.32, 1.28, 0.52, 1);
    --spring-dur: 0.55s;
    position: fixed;
    inset-inline-start: 14px; inset-inline-end: 14px;
    bottom: calc(12px + env(safe-area-inset-bottom, 0px));
    z-index: 60;
    display: flex;
    height: 66px;
    padding: 0 6px;
    border-radius: 999px;
    touch-action: pan-y;
    isolation: isolate;
    /* Cristal: casi transparente, muy desenfocado y saturado, para que lo de detrás se vea pasar. */
    background:
      linear-gradient(180deg, rgba(255, 255, 255, 0.10), rgba(255, 255, 255, 0.025) 48%, rgba(255, 255, 255, 0.05)),
      rgba(20, 22, 34, 0.38);
    -webkit-backdrop-filter: blur(22px) saturate(190%) brightness(1.08);
    backdrop-filter: blur(22px) saturate(190%) brightness(1.08);
    box-shadow:
      inset 0 1px 0.5px rgba(255, 255, 255, 0.32),
      inset 0 -1px 0.5px rgba(255, 255, 255, 0.10),
      inset 0 0 0 0.5px rgba(255, 255, 255, 0.06),
      inset 0 -10px 22px -12px rgba(var(--accent-rgb), 0.35),
      0 1px 2px rgba(0, 0, 0, 0.35),
      0 18px 38px -12px rgba(0, 0, 0, 0.7);
    transform: translate3d(0, calc(100% + 28px), 0) scale(0.96);
    transition: transform 0.6s var(--spring);
  }
  .mnav.shown { transform: none; }
  .mnav.shown.compact { transform: translate3d(0, 6px, 0) scale(0.9); }
  /* El borde: más brillante arriba a la izquierda y abajo a la derecha, como el canto de un cristal. */
  .rim {
    position: absolute; inset: 0;
    border-radius: inherit;
    padding: 1px;
    pointer-events: none;
    background: linear-gradient(135deg, rgba(255, 255, 255, 0.55), rgba(255, 255, 255, 0.08) 30%, rgba(255, 255, 255, 0.02) 55%, rgba(255, 255, 255, 0.10) 80%, rgba(255, 255, 255, 0.38));
    -webkit-mask: linear-gradient(#000 0 0) content-box, linear-gradient(#000 0 0);
    -webkit-mask-composite: xor;
    mask: linear-gradient(#000 0 0) content-box, linear-gradient(#000 0 0);
    mask-composite: exclude;
  }
  /* Reflejo especular en la mitad de arriba. */
  .sheen {
    position: absolute; inset: 0;
    border-radius: inherit;
    pointer-events: none;
    background:
      radial-gradient(60% 120% at 22% -30%, rgba(255, 255, 255, 0.14), rgba(255, 255, 255, 0) 70%),
      linear-gradient(180deg, rgba(255, 255, 255, 0.07), rgba(255, 255, 255, 0) 50%);
  }

  /* La lente: una gota de cristal que se desliza con un muelle. El contenedor solo se mueve
     (transform) y la gota se deforma (scale), así nada provoca recalcular el diseño. */
  .lens-track {
    position: absolute;
    top: 5px; bottom: 5px; left: 0;
    z-index: 0;
    pointer-events: none;
    will-change: transform;
    transition: transform var(--spring-dur) var(--spring), width 0.32s var(--ease);
  }
  .lens-track.dragging { transition: transform 0.12s cubic-bezier(0.2, 0.8, 0.3, 1), width 0.25s var(--ease); }
  .lens {
    position: absolute; inset: 0;
    border-radius: 999px;
    background:
      radial-gradient(90% 70% at 50% 0%, rgba(255, 255, 255, 0.30), rgba(255, 255, 255, 0) 62%),
      radial-gradient(70% 60% at 50% 110%, rgba(var(--accent-rgb), 0.55), rgba(var(--accent-rgb), 0) 70%),
      linear-gradient(180deg, rgba(var(--accent-rgb), 0.30), rgba(var(--accent-rgb), 0.14));
    box-shadow:
      inset 0 1px 1px rgba(255, 255, 255, 0.45),
      inset 0 -1px 1px rgba(255, 255, 255, 0.12),
      inset 0 0 0 1px rgba(255, 255, 255, 0.10),
      inset 0 0 14px rgba(var(--accent-rgb), 0.35),
      0 8px 22px -8px rgba(var(--accent-rgb), 0.9);
    transition: scale 0.35s var(--spring), background 0.3s, box-shadow 0.3s;
    will-change: transform;
  }
  /* Arrastrando, la lente se hincha y se vuelve más clara, como una lupa. */
  .lens.dragging {
    scale: 1.16 1.12;
    background:
      radial-gradient(90% 70% at 50% 0%, rgba(255, 255, 255, 0.34), rgba(255, 255, 255, 0) 62%),
      linear-gradient(180deg, rgba(255, 255, 255, 0.10), rgba(var(--accent-rgb), 0.12));
    box-shadow:
      inset 0 1px 1px rgba(255, 255, 255, 0.55),
      inset 0 -1px 1px rgba(255, 255, 255, 0.18),
      inset 0 0 0 1px rgba(255, 255, 255, 0.16),
      0 10px 26px -10px rgba(0, 0, 0, 0.6);
  }
  /* Al cambiar de pestaña la gota se estira y rebota como un líquido. */
  .lens.squish { animation: squish 0.6s var(--ease); }
  @keyframes squish {
    0% { scale: 1 1; }
    28% { scale: 1.18 0.84; }
    55% { scale: 0.96 1.05; }
    78% { scale: 1.02 0.99; }
    100% { scale: 1 1; }
  }

  .tab {
    position: relative;
    z-index: 1;
    flex: 1 1 0;
    min-width: 0;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 2px;
    border: none;
    background: transparent;
    color: rgba(232, 234, 241, 0.58);
    font-size: 11px;
    font-weight: 650;
    letter-spacing: -0.01em;
    cursor: pointer;
    /* Crece con la misma duración que la lente para que icono y lente lleguen a la vez. */
    transition: flex-grow var(--spring-dur) var(--ease), color 0.25s;
    -webkit-tap-highlight-color: transparent;
  }
  .tab.wide { flex-grow: 2; }
  .tab.active { color: var(--text); }
  .tab.active .ic { color: #fff; transform: translate3d(0, -1px, 0); filter: drop-shadow(0 0 6px rgba(var(--accent-rgb), 0.8)); }
  .tab.wide .ic :global(svg) { animation: icon-pop 0.5s var(--spring); }
  .tab:active .ic { transform: scale(0.86); }
  .ic {
    position: relative;
    display: grid;
    place-items: center;
    height: 26px;
    transition: transform 0.4s var(--spring), color 0.25s, filter 0.3s;
  }
  @keyframes icon-pop {
    0% { transform: scale(0.82); }
    60% { transform: scale(1.1); }
    100% { transform: scale(1); }
  }
  .label {
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-height: 0;
    opacity: 0;
    transform: translate3d(0, 5px, 0) scale(0.9);
    transition: opacity 0.2s, max-height 0.35s var(--ease), transform 0.4s var(--spring);
    text-shadow: 0 1px 2px rgba(0, 0, 0, 0.45);
  }
  .tab.wide .label { max-height: 16px; opacity: 1; transform: none; transition-delay: 0.06s; }
  .badge {
    position: absolute; top: -4px; inset-inline-start: 13px;
    min-width: 17px; height: 17px; padding: 0 5px;
    border-radius: 999px;
    display: grid; place-items: center;
    font-size: 10px; font-weight: 750; color: #fff;
    background: var(--grad-diag);
    box-shadow: 0 0 0 2px rgba(18, 20, 30, 0.9);
    animation: pop 0.45s cubic-bezier(0.34, 1.56, 0.64, 1);
  }
  .badge.err { background: #dc5050; }
  .badge.small.upd { background: var(--accent-2); }
  .badge.small { min-width: 9px; width: 9px; height: 9px; padding: 0; top: 0; inset-inline-start: 17px; background: var(--err); }
  @keyframes pop { from { transform: scale(0.3); } }

  /* Android: menos desenfoque y sin saturate()/brightness(), que cuestan mucho en el WebView;
     se compensa con un fondo algo más opaco para que el cristal se lea igual. Solo donde hay
     desenfoque: sin él manda el fondo opaco de abajo. */
  @supports ((backdrop-filter: blur(1px)) or (-webkit-backdrop-filter: blur(1px))) {
    :global(html.android) .mnav {
      background:
        linear-gradient(180deg, rgba(255, 255, 255, 0.10), rgba(255, 255, 255, 0.025) 48%, rgba(255, 255, 255, 0.05)),
        rgba(20, 22, 34, 0.6);
      -webkit-backdrop-filter: blur(10px);
      backdrop-filter: blur(10px);
    }
  }

  /* Android: solo se animan transform y opacity (sin flex-grow, max-height, color ni filter),
     que el compositor mueve sin recalcular el diseño ni repintar. */
  :global(html.android) .tab { transition: transform var(--spring-dur) var(--ease), opacity 0.25s; }
  :global(html.android) .ic { transition: transform 0.4s var(--spring), opacity 0.25s; }
  :global(html.android) .label { transition: opacity 0.2s, transform 0.4s var(--spring); }

  /* Sin desenfoque (WebView antiguo): un cristal más opaco para que se lea bien. */
  @supports not ((backdrop-filter: blur(1px)) or (-webkit-backdrop-filter: blur(1px))) {
    .mnav { background: linear-gradient(180deg, rgba(58, 62, 88, 0.92), rgba(22, 24, 36, 0.96)); }
  }
</style>
