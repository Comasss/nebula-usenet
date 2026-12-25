<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  import { t, side } from './lib/i18n.svelte.js';
  import { onMount, tick } from 'svelte';
  import { fly } from 'svelte/transition';
  import { cubicOut } from 'svelte/easing';
  import { getCurrentWebview } from '@tauri-apps/api/webview';
  import TitleBar from './components/TitleBar.svelte';
  import Sidebar from './components/Sidebar.svelte';
  import Toasts from './components/Toasts.svelte';
  import Dialog from './components/Dialog.svelte';
  import TransferDialog from './components/TransferDialog.svelte';
  import { tr, cancelScan } from './lib/transfer.svelte.js';
  import AddDialog from './components/AddDialog.svelte';
  import SetupWizard from './components/SetupWizard.svelte';
  import ClipboardPrompt from './components/ClipboardPrompt.svelte';
  import DropOverlay from './components/DropOverlay.svelte';
  import FolderPicker from './components/FolderPicker.svelte';
  import MobileHeader from './components/MobileHeader.svelte';
  import MobileNav from './components/MobileNav.svelte';
  import ViaMenu from './components/ViaMenu.svelte';
  import ActionSheet from './components/ActionSheet.svelte';
  import MobileSettings from './views/MobileSettings.svelte';
  import UpdatePrompt from './components/UpdatePrompt.svelte';
  import { initUpdater } from './lib/updater.svelte.js';
  import { installRipples } from './lib/feedback.js';
  import Icon from './components/Icon.svelte';
  import { invoke } from './lib/transport.js';
  import { isAndroid, isMobile, isDesktopApp, isServer, importNzbFiles } from './lib/platform.js';
  import { onBackButtonPress } from '@tauri-apps/api/app';
  import Downloads from './views/Downloads.svelte';
  import History from './views/History.svelte';
  import Servers from './views/Servers.svelte';
  import Settings from './views/Settings.svelte';
  import Logs from './views/Logs.svelte';
  import Search from './views/Search.svelte';
  import Indexers from './views/Indexers.svelte';
  import Debrid from './views/Debrid.svelte';
  import Stats from './views/Stats.svelte';
  import { ui, init, queueAdd, toast, d, still } from './lib/state.svelte.js';
  import { openPage, pageBack } from './lib/settingsNav.js';
  import RemoteBanner from './components/RemoteBanner.svelte';
  import { remote } from './lib/remote.svelte.js';
  import { ensureLan, usesLan } from './lib/lan.js';
  import { closeTopLayer } from './lib/layers.js';

  const VIEWS = { search: Search, downloads: Downloads, history: History, stats: Stats, indexers: Indexers, servers: Servers, debrid: Debrid, settings: Settings, logs: Logs };
  const ORDER = ['search', 'downloads', 'history', 'stats', 'indexers', 'servers', 'debrid', 'settings', 'logs'];
  const NEEDS = { search: 'featureIndexers', indexers: 'featureIndexers', downloads: 'featureNntp', history: 'featureNntp', servers: 'featureNntp', debrid: 'featureNntp' };

  // Si se desactiva la función de la vista actual, se salta a la primera disponible.
  $effect(() => {
    const s = ui.settings;
    if (!s) return;
    const need = NEEDS[ui.view];
    // Controlando un PC desde el móvil, Descargas e Historial son las del PC.
    if (remote.active && (ui.view === 'downloads' || ui.view === 'history')) return;
    if (need && !s[need]) ui.view = s.featureIndexers ? 'search' : 'downloads';
  });
  // Sentido del cambio de vista (1 = hacia la derecha en la barra): se calcula al cambiar la vista,
  // antes de que empiecen las transiciones de la página que entra y la que sale.
  let prevIndex = 0;
  const direction = $derived.by(() => {
    const i = ORDER.indexOf(ui.view);
    const dir = i >= prevIndex ? 1 : -1;
    prevIndex = i;
    return dir;
  });

  // En el móvil, la página nueva entra deslizándose desde el lado de su pestaña y la anterior se
  // va hacia el otro, un poco más pequeña; las dos a la vez, en la misma celda.
  function pageIn(node) {
    if (!isMobile) return fly(node, { y: 14 * direction, duration: d(320), easing: cubicOut, opacity: 0 });
    const dx = 48 * direction * side();
    return {
      duration: d(380),
      easing: cubicOut,
      css: isAndroid
        ? (t, u) => `transform: translate3d(${u * dx}px, 0, 0); opacity: ${t};`
        : (t, u) => `transform: translate3d(${u * dx}px, 0, 0) scale(${0.98 + 0.02 * t}); opacity: ${t};`,
    };
  }
  function pageOut(node) {
    if (!isMobile) return { duration: 0 };
    const dx = -32 * direction * side();
    return {
      duration: d(220),
      easing: cubicOut,
      css: isAndroid
        ? (t, u) => `transform: translate3d(${u * dx}px, 0, 0); opacity: ${t}; pointer-events: none;`
        : (t, u) => `transform: translate3d(${u * dx}px, 0, 0) scale(${0.97 + 0.03 * t}); opacity: ${t}; pointer-events: none;`,
    };
  }

  $effect(() => {
    if (!ui.settings) return;
    document.documentElement.dataset.accent = ui.settings.accent || 'nebula';
    document.documentElement.dataset.anim = still() ? 'off' : 'on';
  });

  // Android 17: si algo de lo activo está en la red local (un Prowlarr en casa…), se pide su permiso.
  let lanAsked = false;
  $effect(() => {
    if (!isAndroid || lanAsked || !ui.ready || ui.setupOpen || !ui.settings || !usesLan(ui.settings)) return;
    lanAsked = true;
    ensureLan({ auto: true });
  });

  async function grantStorage() {
    ui.storage = await invoke('request_storage_access');
  }
  let storageLater = $state(false);

  // Carga inicial. Si falla (el servidor no contesta), se dice y se puede reintentar.
  let failed = $state('');
  async function start() {
    // Ya estaba cargado: solo ha cambiado el diseño (ver platform.js).
    if (ui.ready) return;
    failed = '';
    try {
      await init();
    } catch (e) {
      console.error(e);
      failed = t('app.startError', { error: e?.message ?? e });
      return;
    }
    initUpdater();
  }

  onMount(() => {
    let unlistenDrop;
    installRipples();
    start();
    if (isDesktopApp) getCurrentWebview()
      .onDragDropEvent((ev) => {
        const p = ev.payload;
        if (p.type === 'enter' || p.type === 'over') {
          ui.dragging = true;
        } else if (p.type === 'leave') {
          ui.dragging = false;
        } else if (p.type === 'drop') {
          ui.dragging = false;
          const nzbs = (p.paths ?? []).filter((x) => /\.nzb(\.gz)?$/i.test(x));
          if (nzbs.length) queueAdd(nzbs.map((value) => ({ kind: 'file', value })));
          else toast('warn', t('app.onlyNzb'));
        }
      })
      .then((f) => (unlistenDrop = f));

    // Navegador (nebula-server): los .nzb arrastrados se suben al servidor.
    let dragCleanup;
    if (isServer) {
      const hasFiles = (e) => [...(e.dataTransfer?.types ?? [])].includes('Files');
      const over = (e) => {
        if (!hasFiles(e)) return;
        e.preventDefault();
        ui.dragging = true;
      };
      const leave = (e) => {
        if (!e.relatedTarget) ui.dragging = false;
      };
      const drop = async (e) => {
        if (!hasFiles(e)) return;
        e.preventDefault();
        ui.dragging = false;
        const files = [...e.dataTransfer.files].filter((f) => /\.nzb(\.gz)?$/i.test(f.name));
        if (!files.length) return toast('warn', t('app.onlyNzb'));
        try {
          const paths = await importNzbFiles(files);
          queueAdd(paths.map((value) => ({ kind: 'file', value })));
        } catch (err) {
          toast('error', String(err));
        }
      };
      window.addEventListener('dragover', over);
      window.addEventListener('dragleave', leave);
      window.addEventListener('drop', drop);
      dragCleanup = () => {
        window.removeEventListener('dragover', over);
        window.removeEventListener('dragleave', leave);
        window.removeEventListener('drop', drop);
      };
    }

    // Botón Atrás de Android: cierra lo que esté abierto, luego vuelve a la vista principal y,
    // desde ella, deja Nebula en segundo plano (sin cerrarla, para no cortar las descargas).
    let backListener;
    if (isAndroid) {
      onBackButtonPress(() => {
        const home = ui.settings?.featureIndexers ? 'search' : 'downloads';
        if (tr.scanning) cancelScan();
        else if (closeTopLayer()) return;
        else if (ui.view === 'settings' && ui.settingsPage) pageBack();
        else if (ui.view !== home) ui.view = home;
        else invoke('app_background');
      })
        .then((l) => (backListener = l))
        .catch(console.error);
    }

    // En la ventana de la app no hay nada que recargar. En el navegador, sí.
    const onKey = (e) => {
      if (e.key === 'F5' || (e.ctrlKey && e.key.toLowerCase() === 'r')) e.preventDefault();
    };
    if (!isServer) window.addEventListener('keydown', onKey);
    return () => {
      unlistenDrop?.();
      dragCleanup?.();
      backListener?.unregister();
      window.removeEventListener('keydown', onKey);
    };
  });

  // En el móvil, indexadores, servidores, debrid y el registro se abren dentro de Configuración.
  const IN_SETTINGS = ['indexers', 'servers', 'debrid', 'logs'];
  $effect(() => {
    if (isMobile && IN_SETTINGS.includes(ui.view)) {
      openPage(ui.view);
      ui.view = 'settings';
    }
  });

  // La barra inferior se reduce al bajar por una lista y vuelve al subir.
  let lastScroll = 0;
  function onPageScroll(e) {
    if (!isMobile) return;
    const el = e.target;
    if (!(el instanceof HTMLElement) || el.scrollHeight - el.clientHeight < 120) return;
    const y = el.scrollTop;
    if (y < 40) ui.navCompact = false;
    else if (y > lastScroll + 6) ui.navCompact = true;
    else if (y < lastScroll - 10) ui.navCompact = false;
    lastScroll = y;
  }
  $effect(() => {
    ui.view;
    ui.settingsPage;
    ui.navCompact = false;
    lastScroll = 0;
  });

  const View = $derived(isMobile && ui.view === 'settings' ? MobileSettings : (VIEWS[ui.view] ?? Downloads));

  // Android: las pestañas de la barra se montan la primera vez que se visitan y ya no se desmontan;
  // la inactiva se oculta con content-visibility (sin pintarla) y conserva su estado y su scroll.
  // Solo entra la pestaña nueva, con una animación corta; no hay animación de salida.
  const TABS = { search: Search, downloads: Downloads, history: History, stats: Stats, settings: MobileSettings };
  const TAB_ORDER = Object.keys(TABS);
  const activeTab = $derived(TABS[ui.view] ? ui.view : IN_SETTINGS.includes(ui.view) ? 'settings' : 'downloads');
  const visited = new Set();
  const mountedTabs = $derived.by(() => {
    visited.add(activeTab);
    return TAB_ORDER.filter((id) => visited.has(id));
  });
  let mainEl = $state();
  let prevTab = null;
  let tabAnim = null;
  $effect(() => {
    if (!isAndroid) return;
    const id = activeTab;
    const from = prevTab;
    prevTab = id;
    if (from === null || from === id) return;
    const dir = TAB_ORDER.indexOf(id) >= TAB_ORDER.indexOf(from) ? 1 : -1;
    tick().then(() => {
      if (prevTab !== id) return;
      const el = mainEl?.querySelector(`.page[data-tab="${id}"]`);
      tabAnim?.cancel();
      tabAnim = null;
      const duration = d(200);
      if (!el || !duration) return;
      tabAnim = el.animate(
        [
          { opacity: 0, transform: `translate3d(${20 * dir * side()}px, 0, 0)` },
          { opacity: 1, transform: 'none' },
        ],
        { duration, easing: 'cubic-bezier(0.33, 1, 0.68, 1)' }
      );
    });
  });
</script>

<div class="app">
  {#if isMobile}
    <MobileHeader />
  {:else}
    <TitleBar />
  {/if}
  <div class="body">
    {#if !isMobile}<Sidebar />{/if}
    <main bind:this={mainEl}>
      {#if ui.offline && ui.ready}
        <div class="storage alert warn" role="status"><Icon name="loader" size={16} class="spin" /> <span>{t('app.offline')}</span></div>
      {:else if isAndroid && ui.ready && remote.active && ['downloads', 'history', 'stats'].includes(ui.view)}
        <RemoteBanner />
      {:else if isAndroid && ui.ready && !ui.storage && !storageLater}
        <div class="storage alert warn">
          <Icon name="folder" size={18} />
          <div class="spacer">
            <strong>{t('mobile.storageTitle')}</strong>
            <div>{t('mobile.storageText')}</div>
            <div class="st-actions">
              <button class="btn sm primary" onclick={grantStorage}>{t('mobile.storageGrant')}</button>
              <button class="btn sm ghost" onclick={() => (storageLater = true)}>{t('mobile.storageLater')}</button>
            </div>
          </div>
        </div>
      {/if}
      {#if ui.ready && isAndroid}
        {#each mountedTabs as id (id)}
          {@const Tab = TABS[id]}
          <div class="page" class:off={id !== activeTab} data-tab={id} onscrollcapture={onPageScroll}>
            <Tab />
          </div>
        {/each}
      {:else if ui.ready}
        {#key ui.view}
          <div class="page" onscrollcapture={onPageScroll} in:pageIn out:pageOut>
            <View />
          </div>
        {/key}
      {:else if failed}
        <div class="boot">
          <div class="failed">
            <Icon name="alert-triangle" size={22} />
            <p class="selectable">{failed}</p>
            <button class="btn primary" onclick={start}><Icon name="refresh" size={15} /> {t('common.retry')}</button>
          </div>
        </div>
      {:else}
        <div class="boot"><div class="spinner"></div></div>
      {/if}
    </main>
  </div>
  {#if isMobile && ui.ready}<MobileNav />{/if}
</div>

{#if ui.ready}
  <ClipboardPrompt />
  <AddDialog />
  {#if ui.setupOpen && ui.settings}
    <SetupWizard />
  {/if}
  <FolderPicker />
  <ViaMenu />
  <ActionSheet />
  <UpdatePrompt />
  <TransferDialog />
  <Dialog />
{/if}
<DropOverlay />
<Toasts />

<style>
  .app { height: 100%; display: flex; flex-direction: column; }
  .body { flex: 1; display: flex; min-height: 0; }
  main {
    flex: 1;
    min-width: 0;
    position: relative;
    display: grid;
    background:
      radial-gradient(900px 500px at 85% -10%, rgba(var(--accent-rgb), 0.09), transparent 60%),
      radial-gradient(700px 400px at 0% 110%, rgba(var(--accent-rgb), 0.05), transparent 60%),
      var(--bg-2);
    border-start-start-radius: 14px;
    border-top: 1px solid rgba(255, 255, 255, 0.04);
    border-inline-start: 1px solid rgba(255, 255, 255, 0.04);
    overflow: hidden;
  }
  .page { grid-area: 2 / 1; overflow-y: auto; min-height: 0; height: 100%; }
  /* Android: todas las pestañas visitadas comparten la celda; las ocultas ni se pintan ni reciben
     los toques. La visible no lleva z-index: sus ventanas (editar un servidor, emparejar un PC…)
     quedarían por debajo de la barra de navegación. */
  :global(html.android) .page.off { content-visibility: hidden; pointer-events: none; }
  /* WebView antiguo (anterior a la 85). */
  @supports not (content-visibility: hidden) {
    :global(html.android) .page.off { visibility: hidden; }
  }
  :global(html.mobile) .page { padding-bottom: var(--nav-space); scroll-padding-bottom: var(--nav-space); }
  main { grid-template-rows: auto minmax(0, 1fr); }
  .boot { grid-area: 2 / 1; }
  .storage { grid-area: 1 / 1; margin: 12px 12px 0; }
  .st-actions { display: flex; gap: 8px; margin-top: 10px; }
  :global(html.mobile) main { border-radius: 0; border: none; }
  .boot { display: grid; place-items: center; }
  .failed { display: flex; flex-direction: column; align-items: center; gap: 12px; max-width: 460px; padding: 24px; text-align: center; color: var(--text-2); }
  .failed > :global(svg) { color: var(--warn); }
  .failed p { margin: 0; line-height: 1.5; overflow-wrap: anywhere; }
  .spinner { width: 34px; height: 34px; border-radius: 50%; border: 3px solid var(--panel-3); border-top-color: var(--accent); animation: spin 0.8s linear infinite; }
</style>
