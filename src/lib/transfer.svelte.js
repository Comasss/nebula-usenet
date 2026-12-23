// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

// Pasar los ajustes a otro dispositivo con un QR que se escanea con el móvil:
// - Enviar: el QR lleva la dirección de este equipo en la Wi-Fi; el otro lo escanea y baja los ajustes.
//   Sin Wi-Fi hay un QR completo, con los ajustes dentro.
// - Recibir: el QR lleva la dirección de este equipo en la Wi-Fi; el móvil lo escanea y envía los suyos.
// Si no se puede escanear, el código completo se copia y se pega como texto.
import { invoke, listen } from './transport.js';
import { scan, cancel, checkPermissions, requestPermissions, Format } from '@tauri-apps/plugin-barcode-scanner';
import { t, setLanguage } from './i18n.svelte.js';
import { ui, toast } from './state.svelte.js';
import { haptic } from './feedback.js';
import { isServer } from './platform.js';
import { ensureLan } from './lan.js';

/** mode: 'send' | 'receive' | 'paste' | 'fetch' (bajando) | 'import' (confirmar) | 'push' (confirmar el envío por la Wi-Fi).
 *  qr: el de la Wi-Fi; full: el que lleva los ajustes enteros; big: se está enseñando el completo. */
export const tr = $state({ mode: null, qr: null, full: null, big: false, error: '', loading: false, busy: false, text: '', code: '', preview: null, scanning: false });

let off = [];

function reset(mode) {
  stopListening();
  Object.assign(tr, { mode, qr: null, full: null, big: false, error: '', loading: true, busy: false, text: '', code: '', preview: null });
}

function stopListening() {
  for (const f of off) f();
  off = [];
}

/** Se ha cerrado la ventana mientras se abría el puerto: se cierra también. */
function closePort() {
  if (tr.mode !== 'receive' && tr.mode !== 'send') invoke('transfer_stop').catch(() => {});
}

async function whenClosed() {
  off.push(
    await listen('transfer-closed', () => {
      if (tr.mode !== 'receive' && tr.mode !== 'send') return;
      tr.qr = null;
      if (!tr.big) tr.error = t('transfer.expired');
    })
  );
}

export async function showSend() {
  // En el navegador se enseña el QR completo: nebula-server suele estar en Docker, donde el móvil
  // no llega a un puerto abierto sobre la marcha. En Android, el pequeño necesita permiso de red.
  const lan = !isServer && (await ensureLan({ auto: true }));
  reset('send');
  try {
    tr.full = await invoke('transfer_export');
  } catch (e) {
    tr.error = String(e);
  }
  if (lan && !tr.error) {
    try {
      off.push(
        await listen('transfer-delivered', () => {
          if (tr.mode !== 'send') return;
          haptic('success');
          toast('success', t('transfer.sent'));
          closeTransfer();
        })
      );
      await whenClosed();
      const qr = await invoke('transfer_offer_start');
      if (tr.mode !== 'send') return closePort();
      tr.qr = qr;
    } catch {
      // Sin red local: queda el completo.
      stopListening();
    }
  }
  if (!tr.qr) tr.big = true;
  tr.loading = false;
}

export async function showReceive() {
  if (!(await ensureLan())) return;
  reset('receive');
  try {
    off.push(
      await listen('transfer-received', (e) => {
        stopListening();
        haptic('success');
        openImport(e.payload.code, e.payload.preview);
      })
    );
    await whenClosed();
    const qr = await invoke('transfer_receive_start');
    if (tr.mode !== 'receive') return closePort();
    tr.qr = qr;
  } catch (e) {
    stopListening();
    tr.error = String(e);
  }
  tr.loading = false;
}

export function showPaste() {
  reset('paste');
  tr.loading = false;
}

function openImport(code, preview) {
  Object.assign(tr, { mode: preview.kind === 'receiver' ? 'push' : 'import', code, preview, qr: null, full: null, error: '', loading: false, busy: false });
}

export function closeTransfer() {
  if (tr.busy) return;
  if (tr.mode === 'receive' || tr.mode === 'send') invoke('transfer_stop').catch(() => {});
  stopListening();
  tr.mode = null;
}

/** Código escaneado o pegado: ajustes para importar, un equipo que los ofrece o uno que espera los nuestros. */
export async function handleCode(text) {
  let code = text.trim();
  try {
    let preview = await invoke('transfer_preview', { code });
    // Los otros dos van por la Wi-Fi, y en Android 17 eso necesita permiso.
    if (preview.kind !== 'settings' && !(await ensureLan())) return;
    if (preview.kind === 'sender') {
      reset('fetch');
      tr.code = code;
      const got = await invoke('transfer_fetch', { code });
      // Se ha cerrado el diálogo mientras se bajaban.
      if (tr.mode !== 'fetch' || tr.code !== code) return;
      ({ code, preview } = got);
      haptic('success');
    }
    openImport(code, preview);
  } catch (e) {
    if (tr.mode === 'paste' || tr.mode === 'fetch') {
      tr.error = String(e);
      tr.loading = false;
    } else toast('error', String(e));
  }
}

/** Cuántos servidores, indexadores y servicios debrid se han añadido o han cambiado al importar. */
function changes(before, after) {
  let added = 0;
  let updated = 0;
  for (const key of ['servers', 'indexers', 'debrid']) {
    const old = new Map((before?.[key] ?? []).map((x) => [x.id, JSON.stringify(x)]));
    for (const x of after[key] ?? []) {
      if (!old.has(x.id)) added++;
      else if (old.get(x.id) !== JSON.stringify(x)) updated++;
    }
  }
  return { added, updated };
}

export async function confirmImport() {
  tr.busy = true;
  try {
    const before = $state.snapshot(ui.settings);
    const s = await invoke('transfer_import', { code: tr.code });
    ui.settings = s;
    setLanguage(s.language);
    ui.setupOpen = false;
    tr.busy = false;
    tr.mode = null;
    haptic('success');
    const c = changes(before, s);
    toast('success', c.added || c.updated ? t('transfer.importedDetail', c) : t('transfer.imported'));
  } catch (e) {
    tr.busy = false;
    tr.error = String(e);
  }
}

export async function confirmPush() {
  tr.busy = true;
  tr.error = '';
  try {
    await invoke('transfer_send', { target: tr.code });
    tr.busy = false;
    tr.mode = null;
    haptic('success');
    toast('success', t('transfer.sent'));
  } catch (e) {
    tr.busy = false;
    tr.error = String(e);
  }
}

export async function copyCode() {
  try {
    await navigator.clipboard.writeText(tr.full.code);
    toast('success', t('transfer.copied'), 2500);
  } catch (e) {
    toast('error', String(e));
  }
}

/** Android: escanea con la cámara. La vista de la cámara queda detrás de la interfaz, que se vuelve transparente. */
export async function scanCode() {
  let perm = await checkPermissions().catch(() => 'denied');
  if (perm !== 'granted') perm = await requestPermissions().catch(() => 'denied');
  if (perm !== 'granted') {
    toast('warn', t('transfer.cameraDenied'));
    return;
  }
  tr.mode = null;
  tr.scanning = true;
  document.documentElement.classList.add('scanning');
  let content = null;
  try {
    content = (await scan({ windowed: true, formats: [Format.QRCode] }))?.content ?? null;
  } catch {
    // Cancelado.
  } finally {
    tr.scanning = false;
    document.documentElement.classList.remove('scanning');
  }
  if (content) {
    haptic('success');
    await handleCode(content);
  }
}

export function cancelScan() {
  cancel().catch(() => {});
}
