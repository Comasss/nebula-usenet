// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

import { invoke, listen } from './transport.js';
import { t, setLanguage } from './i18n.svelte.js';
import { haptic } from './feedback.js';
import { remote, call, initRemote, routeShared } from './remote.svelte.js';
import { isAndroid } from './platform.js';

export const ui = $state({
  ready: false,
  view: 'downloads',
  settings: null,
  info: null,
  queue: {
    paused: false,
    speed: 0,
    remaining: 0,
    eta: 0,
    speedLimit: 0,
    activeConns: 0,
    jobs: [],
    servers: [],
    noServers: true,
  },
  history: [],
  logs: [],
  speedHistory: Array(120).fill(0),
  toasts: [],
  addItems: [],
  clipboard: [],
  setupOpen: false,
  // Indexadores › Desde Prowlarr / NZBHydra2 (se puede abrir desde Ajustes › Importar).
  discoverOpen: false,
  dragging: false,
  dialog: null,
  // Menú "Descargar con" (pulsación larga en Descargar).
  viaMenu: null,
  // Hoja de acciones del móvil (pulsación larga en una descarga).
  actionSheet: null,
  // Solo en Android: selector de carpetas propio, página abierta dentro de Configuración, barra
  // inferior reducida al desplazarse y acceso a los archivos.
  folderPicker: null,
  settingsPage: null,
  // Ajustes en el ordenador: la categoría o subcategoría abierta (`downloads/folders`), para volver al
  // mismo sitio después de ir a Servidores, Debrid… Ver settingsNav.js.
  settingsPath: 'general',
  navCompact: false,
  storage: true,
});

/** Duración de animaciones respetando la preferencia del usuario. */
export function d(ms) {
  return ui.settings && ui.settings.animations === false ? 0 : ms;
}

let toastSeq = 0;
export function toast(kind, message, timeout = 5500) {
  const id = ++toastSeq;
  if (kind === 'error') haptic('error');
  ui.toasts.push({ id, kind, message });
  if (ui.toasts.length > 5) ui.toasts.splice(0, ui.toasts.length - 5);
  if (timeout) setTimeout(() => dismissToast(id), timeout);
}

export function dismissToast(id) {
  const i = ui.toasts.findIndex((t) => t.id === id);
  if (i >= 0) ui.toasts.splice(i, 1);
}

export function queueAdd(items) {
  for (const it of items) {
    if (!ui.addItems.some((x) => x.value === it.value)) ui.addItems.push(it);
  }
}

/** Diálogo modal genérico. Devuelve {ok, checked, value}. */
export function ask(opts) {
  return new Promise((resolve) => {
    ui.dialog = {
      title: opts.title,
      message: opts.message ?? '',
      confirmLabel: opts.confirmLabel ?? t('common.ok'),
      cancelLabel: opts.cancelLabel ?? t('common.cancel'),
      danger: !!opts.danger,
      icon: opts.icon ?? (opts.danger ? 'alert-triangle' : 'info'),
      checkbox: opts.checkbox ?? null,
      checked: opts.checkedDefault ?? false,
      input: opts.input ?? null,
      value: opts.value ?? '',
      resolve,
    };
  });
}

export function closeDialog(result) {
  const dlg = ui.dialog;
  ui.dialog = null;
  dlg?.resolve(result);
}

// Cambios de ajustes en marcha y los ajustes que han llegado del motor mientras tanto: se aplican al
// acabar, para que un cambio no se vea deshacerse un instante.
let saving = 0;
let arrived = null;

function settingsArrived(s) {
  arrived = s;
  if (saving) return;
  arrived = null;
  if (!same(ui.settings, s)) ui.settings = s;
}

/** Cambia los ajustes de `patch`. Solo se mandan esos: lo que haya cambiado otra ventana, otro
 *  dispositivo o el propio motor no se pisa. */
export async function saveSettings(patch) {
  const before = $state.snapshot(ui.settings);
  ui.settings = { ...before, ...patch };
  saving++;
  try {
    arrived = await invoke('patch_settings', { patch });
    return true;
  } catch (e) {
    const undo = Object.fromEntries(Object.keys(patch).map((k) => [k, before[k]]));
    ui.settings = { ...$state.snapshot(ui.settings), ...undo };
    toast('error', String(e));
    return false;
  } finally {
    saving--;
    if (!saving && arrived) settingsArrived(arrived);
  }
}

export async function refreshHistory() {
  ui.history = await call('get_history');
}

function handleOpenItems(items) {
  const adds = [];
  for (const it of items) {
    if (it.kind === 'clipboard') {
      if (!ui.clipboard.includes(it.value)) ui.clipboard.push(it.value);
    } else {
      adds.push({ kind: it.kind, value: it.value });
    }
  }
  queueAdd(adds);
}

/** Android: al volver a la app llegan los .nzb abiertos o compartidos y los enlaces del portapapeles. */
const seenClip = new Set();
async function resumed() {
  try {
    const r = await invoke('app_resumed');
    ui.storage = r.storage;
    // Si hay PCs emparejados, se pregunta si descargarlo aquí o en uno de ellos.
    routeShared([...r.files.map((value) => ({ kind: 'file', value })), ...r.urls.map((value) => ({ kind: 'url', value }))]);
    // Cada enlace se ofrece una sola vez, aunque siga en el portapapeles.
    for (const u of r.clipboard) {
      if (seenClip.has(u)) continue;
      seenClip.add(u);
      if (!ui.clipboard.includes(u)) ui.clipboard.push(u);
    }
  } catch (e) {
    console.error(e);
  }
}

const same = (a, b) => a === b || (typeof a === 'object' && typeof b === 'object' && a !== null && b !== null && JSON.stringify(a) === JSON.stringify(b));

/** Android: aplica una cola nueva sobre la actual tocando solo lo que cambia. Los trabajos se
 *  emparejan por id: se actualizan los campos distintos, se quitan los que ya no están y se
 *  añaden o recolocan los demás, así Svelte no vuelve a pintar las tarjetas que siguen igual. */
export function mergeQueue(next) {
  const q = ui.queue;
  for (const k of Object.keys(next)) {
    if (k !== 'jobs' && !same(q[k], next[k])) q[k] = next[k];
  }
  const jobs = q.jobs;
  const incoming = next.jobs || [];
  const keep = new Set(incoming.map((j) => j.id));
  for (let i = jobs.length - 1; i >= 0; i--) if (!keep.has(jobs[i].id)) jobs.splice(i, 1);
  const byId = new Map(jobs.map((j) => [j.id, j]));
  incoming.forEach((nj, i) => {
    const old = byId.get(nj.id);
    if (!old) {
      jobs.splice(i, 0, nj);
      return;
    }
    for (const k of Object.keys(nj)) if (!same(old[k], nj[k])) old[k] = nj[k];
    for (const k of Object.keys(old)) if (!(k in nj)) delete old[k];
    if (jobs[i] !== old) {
      jobs.splice(jobs.indexOf(old), 1);
      jobs.splice(i, 0, old);
    }
  });
  if (jobs.length > incoming.length) jobs.splice(incoming.length);
}

export async function init() {
  const [settings, queue, history, logs, info] = await Promise.all([
    invoke('get_settings'),
    invoke('get_queue'),
    invoke('get_history'),
    invoke('get_logs'),
    invoke('app_info'),
  ]);
  ui.settings = settings;
  setLanguage(settings.language);
  ui.queue = queue;
  ui.history = history;
  ui.logs = logs;
  ui.info = info;

  // Mientras el móvil controla un PC, la cola y el historial que se ven son los del PC.
  await listen('queue', (e) => {
    if (remote.active) return;
    if (isAndroid) mergeQueue(e.payload);
    else ui.queue = e.payload;
  });
  await listen('history', () => {
    if (!remote.active) refreshHistory();
  });
  // Ajustes cambiados desde el motor, la bandeja, otra pestaña o el móvil.
  await listen('settings', (e) => settingsArrived(e.payload));
  await listen('log', (e) => {
    ui.logs.push(e.payload);
    if (ui.logs.length > 2000) ui.logs.splice(0, ui.logs.length - 2000);
  });
  await listen('toast', (e) => {
    toast(e.payload.kind, e.payload.message);
    if (e.payload.kind === 'success') haptic('success');
  });
  await listen('open-items', (e) => handleOpenItems(e.payload));
  await listen('clipboard-nzb', (e) => {
    for (const u of e.payload) if (!ui.clipboard.includes(u)) ui.clipboard.push(u);
  });
  // Navegador: tras perder la conexión con el servidor se vuelve a pedir el estado.
  await listen('reconnected', async () => {
    try {
      const [s, q] = await Promise.all([invoke('get_settings'), invoke('get_queue')]);
      ui.settings = s;
      if (!remote.active) ui.queue = q;
      if (!remote.active) refreshHistory();
    } catch (e) {
      console.error(e);
    }
  });

  setInterval(() => {
    ui.speedHistory.push(ui.queue.paused ? 0 : ui.queue.speed);
    if (ui.speedHistory.length > 120) ui.speedHistory.shift();
  }, 500);

  await initRemote().catch(console.error);

  if (isAndroid) {
    await resumed();
    document.addEventListener('visibilitychange', () => {
      if (document.visibilityState === 'visible') resumed();
    });
  }

  // Se abre en la primera pestaña: Buscar si los indexadores están activos.
  ui.view = settings.featureIndexers ? 'search' : 'downloads';
  if (!settings.firstRunDone || !settings.featuresChosen) ui.setupOpen = true;
  ui.ready = true;
  await invoke('app_ready');
}
