// La app en el emulador, manejada por el DevTools de su WebView, contra un nebula-server que hace de PC.
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import WebSocket from 'ws';
const API = Number(process.env.API);
const APP = 'com.nebula.downloader';
const L = JSON.parse(fs.readFileSync('src/locales/en.json', 'utf8'));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const adb = (...a) => { try { return execFileSync('adb', a, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], timeout: 60000 }).trim(); } catch (e) { return `ERROR ${e.stderr || e.message}`.trim(); } };
let shot = 0;
const photo = (name) => fs.writeFileSync(`out/${String(++shot).padStart(2, '0')}-${name}.png`, execFileSync('adb', ['exec-out', 'screencap', '-p'], { maxBuffer: 1 << 26 }));
const results = [];
const log = (...a) => console.log(...a);
async function test(name, fn) {
  const t = Date.now();
  try {
    const r = await fn();
    results.push([name, 'BIEN', r ?? '']);
    log(`BIEN  ${name} (${((Date.now() - t) / 1000).toFixed(1)} s)`, r === undefined ? '' : JSON.stringify(r));
  } catch (e) {
    results.push([name, 'MAL', e.message]);
    log(`MAL   ${name}: ${e.message}`);
    try { photo('fallo-' + name.replace(/[^a-z0-9]+/gi, '-').slice(0, 40)); } catch {}
  }
}
const must = (c, m) => { if (!c) throw new Error(m); };

// ---- El PC ----
const key = JSON.parse(fs.readFileSync('out/pc/auth.json', 'utf8')).adminKey;
async function pc(cmd, args = {}) {
  const r = await fetch(`http://127.0.0.1:5090/api/v1/invoke/${cmd}`, { method: 'POST', headers: { 'x-api-key': key, 'content-type': 'application/json' }, body: JSON.stringify(args) });
  const v = await r.json();
  if (!r.ok) throw new Error(`PC ${cmd}: ${JSON.stringify(v)}`);
  return v;
}
const events = [];
(async () => {
  const r = await fetch('http://127.0.0.1:5090/api/v1/events/sse', { headers: { 'x-api-key': key } });
  const dec = new TextDecoder(); let buf = '';
  for await (const c of r.body) {
    buf += dec.decode(c, { stream: true });
    for (let i; (i = buf.indexOf('\n\n')) >= 0; buf = buf.slice(i + 2)) {
      const ev = /^event: ?(.*)$/m.exec(buf.slice(0, i))?.[1]; const data = /^data: ?(.*)$/m.exec(buf.slice(0, i))?.[1];
      if (ev) events.push({ ev, data: data ? JSON.parse(data) : null });
    }
  }
})().catch((e) => log('SSE', e.message));
async function until(fn, ms, what) {
  const end = Date.now() + ms;
  for (;;) { const v = await fn(); if (v) return v; if (Date.now() > end) throw new Error('no llega: ' + what); await sleep(250); }
}

// ---- El móvil ----
let ws; let seq = 0; const wait = new Map();
async function attach() {
  const pid = await until(() => { const p = adb('shell', 'pidof', APP); return /^\d+$/.test(p) && p; }, 30000, 'proceso de la app');
  adb('forward', 'tcp:9222', `localabstract:webview_devtools_remote_${pid}`);
  const page = await until(async () => { try { return (await (await fetch('http://127.0.0.1:9222/json')).json()).find((x) => x.type === 'page'); } catch { return null; } }, 40000, 'WebView');
  ws?.terminate();
  ws = new WebSocket(page.webSocketDebuggerUrl.replace(/ws:\/\/[^/]*/, 'ws://127.0.0.1:9222'));
  await new Promise((ok, ko) => { ws.on('open', ok); ws.on('error', ko); });
  ws.on('message', (m) => { const d = JSON.parse(m); if (d.id && wait.has(d.id)) { wait.get(d.id)(d); wait.delete(d.id); } });
  return pid;
}
const send = (method, params = {}) => new Promise((ok) => { const id = ++seq; wait.set(id, ok); ws.send(JSON.stringify({ id, method, params })); });
async function js(code, ms = 60000) {
  const r = await Promise.race([send('Runtime.evaluate', { expression: `(async () => { ${code} })()`, awaitPromise: true, returnByValue: true, userGesture: true }), sleep(ms).then(() => null)]);
  if (!r) throw new Error('sin respuesta de la interfaz: ' + code.slice(0, 80));
  if (r.result?.exceptionDetails) throw new Error(r.result.exceptionDetails.exception?.description ?? r.result.exceptionDetails.exception?.value ?? r.result.exceptionDetails.text);
  return r.result?.result?.value;
}
const inv = (cmd, args = {}, ms) => js(`try { return { ok: await window.__TAURI_INTERNALS__.invoke(${JSON.stringify(cmd)}, ${JSON.stringify(args)}) }; } catch (e) { return { err: String(e) }; }`, ms);
const click = (text, sel = 'button') => js(`const all = [...document.querySelectorAll(${JSON.stringify(sel)})].filter((x) => x.textContent.trim().includes(${JSON.stringify(text)}) && x.offsetParent !== null); const b = all.find((x) => x.textContent.trim() === ${JSON.stringify(text)}) ?? all[0]; if (!b) throw new Error('no está el botón «' + ${JSON.stringify(text)} + '»: ' + [...document.querySelectorAll('button')].map((x) => x.textContent.trim()).filter(Boolean).slice(0, 60).join(' | ')); b.click();`);
const titles = () => js(`return [...document.querySelectorAll('.modal h2')].map((x) => x.textContent)`);
// Botones de la ventana abierta que se pueden tocar de verdad (sin nada encima)
const reach = () => js(`const m = [...document.querySelectorAll('.modal')].at(-1); return m && Object.fromEntries([...m.querySelectorAll('footer button')].map((x) => { const r = x.getBoundingClientRect(); return [x.textContent.trim(), x.contains(document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2))]; }))`);
/** Ajustes › categoría › subcategoría, tocando como lo haría una persona. */
const home = async () => { for (let i = 0; i < 2; i++) { await js(`[...document.querySelectorAll('.mnav button, nav button')].at(-1).click()`); await sleep(500); } };
async function section(group, sub) {
  await home(); await click(group, '.src, .ms .row'); await sleep(700);
  if (sub) { await click(sub, '.list .row'); await sleep(900); }
}
/** Dónde está: [categoría, página] según la barra, o la portada. */
const where = () => js(`const b = document.querySelector('.page:not(.off) .bar .names') ?? document.querySelector('.bar .names'); return b ? [b.querySelector('small')?.textContent, b.querySelector('h2').textContent].filter(Boolean).join(' › ') : (document.querySelector('.hero h1')?.textContent ?? '?')`);
const D = L.settings.nav.devices;
/** El aviso del sistema: sus textos, y toca el botón. */
function dumpUi() {
  adb('shell', 'uiautomator', 'dump', '/sdcard/w.xml');
  return adb('exec-out', 'cat', '/sdcard/w.xml');
}
async function systemPrompt(allow, ms = 15000) {
  const id = allow ? 'permission_allow_button' : 'permission_deny';
  const node = await until(() => { const x = dumpUi(); const n = [...x.matchAll(/<node [^>]*>/g)].map((m) => m[0]); const b = n.find((q) => q.includes(id)); return b && { b, texts: n.map((q) => /text="([^"]*)"/.exec(q)?.[1]).filter(Boolean) }; }, ms, 'aviso de permiso de Android');
  photo('permiso-del-sistema');
  const [, x1, y1, x2, y2] = /bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"/.exec(node.b).map(Number);
  adb('shell', 'input', 'tap', String((x1 + x2) >> 1), String((y1 + y2) >> 1));
  await sleep(1200);
  return node.texts;
}
const LAN = 'android.permission.ACCESS_LOCAL_NETWORK';
const start = async () => { adb('shell', 'am', 'start', '-W', '-n', `${APP}/.MainActivity`); const pid = await attach(); await until(() => js(`return !!document.querySelector('.mnav, nav') || !!document.querySelector('.overlay')`).catch(() => false), 40000, 'interfaz'); await sleep(800); return pid; };

const srv = (id, o) => ({ id, name: '', host: 'news.example.com', port: 563, ssl: true, verifyCert: true, username: 'ana', password: 'x', connections: 20, pipelining: 2, priority: 0, enabled: false, ...o });

await test('instalar y abrir', async () => {
  const r = adb('install', '-r', 'apk/nebula.apk'); must(/Success/.test(r), r);
  adb('shell', 'pm', 'grant', APP, 'android.permission.POST_NOTIFICATIONS');
  await start(); await sleep(1500); photo('asistente');
  const i = await inv('app_info'); must(i.ok, JSON.stringify(i));
  return { version: i.ok.version, agente: await js('return navigator.userAgent') };
});
await test('ajustes que se guardan', async () => {
  const r = await inv('patch_settings', { patch: { firstRunDone: true, featuresChosen: true, featureNntp: true, featureIndexers: true, animations: false, servers: [srv('mv-1', { name: 'Principal', password: 'vieja', connections: 8 })] } });
  must(!r.err, r.err);
  adb('shell', 'am', 'force-stop', APP); await start();
  const s = (await inv('get_settings')).ok; must(s.servers[0]?.password === 'vieja' && s.firstRunDone, JSON.stringify(s.servers));
  photo('inicio');
});
await test('permiso antes de pedirlo', async () => {
  const g = (await inv('local_network', { ask: false })).ok;
  must(g === (API < 37), `concedido=${g}`);
  return { concedido: g, sistema: adb('shell', `dumpsys package ${APP} | grep -i LOCAL_NETWORK`) };
});
// 10.0.2.2 es el equipo que ejecuta el emulador: está en la subred de su Wi-Fi, como un PC en casa.
const local = (code) => code.replace(/:[\d.]+:/, ':10.0.2.2:');
let offer = await pc('transfer_offer_start');
offer.code = local(offer.code);
log('código corto del PC:', offer.code.replace(/\/.*/, '/…'));
if (API >= 37)
  await test('la causa: sin el permiso, la Wi-Fi no responde', async () => {
    const t = Date.now(); const r = await inv('transfer_fetch', { code: offer.code }, 90000);
    must(r.err, 'ha funcionado sin permiso: ' + JSON.stringify(r).slice(0, 200));
    return { error: r.err, segundos: (Date.now() - t) / 1000 };
  });
await test('PC → móvil pegando el código corto', async () => {
  await section(D, L.settings.section.transfer); photo('pasar-ajustes');
  await click(L.transfer.paste); await sleep(600);
  await js(`const t = document.querySelector('textarea'); t.value = ${JSON.stringify(offer.code)}; t.dispatchEvent(new Event('input', { bubbles: true }));`);
  await click(L.transfer.continue);
  const texts = API >= 37 ? await systemPrompt(true) : undefined;
  await until(async () => (await titles()).includes(L.transfer.importTitle), 20000, 'confirmación; ' + JSON.stringify(await titles()));
  photo('importar'); const b = await reach(); must(Object.values(b).every(Boolean), 'botones tapados: ' + JSON.stringify(b));
  await click(L.transfer.import, '.modal footer button'); await sleep(1500);
  const s = (await inv('get_settings')).ok;
  const got = s.servers.map((x) => [x.id, x.password, x.connections]);
  must(got.length === 2 && got[0][0] === 'mv-1' && got[0][1] === 'nueva' && s.indexers[0]?.apiKey === 'clave-nueva', JSON.stringify(got));
  photo('importado');
  return { aviso: texts, servidores: got };
});
await test('móvil → PC pegando el código', async () => {
  const rx = await pc('transfer_receive_start'); rx.code = local(rx.code); events.length = 0;
  await section(D, L.settings.section.transfer);
  await click(L.transfer.paste); await sleep(600);
  await js(`const t = document.querySelector('textarea'); t.value = ${JSON.stringify(rx.code)}; t.dispatchEvent(new Event('input', { bubbles: true }));`);
  await click(L.transfer.continue); await sleep(1200); photo('enviar');
  await click(L.transfer.send, '.modal footer button');
  const e = await until(() => events.find((x) => x.ev === 'transfer-received'), 20000, 'ajustes en el PC');
  return e.data.preview;
});
await test('emparejar y controlar el PC', async () => {
  const ip = '10.0.2.2'; events.length = 0;
  await section(D, L.remote.mobileTitle); await sleep(1500); photo('controlar');
  await js(`const t = document.querySelector('.manual input'); t.value = ${JSON.stringify(ip + ':5078')}; t.dispatchEvent(new Event('input', { bubbles: true }));`);
  await click(L.remote.add, '.manual button');
  const req = await until(() => events.find((x) => x.ev === 'remote-pair-request'), 20000, 'petición en el PC');
  await sleep(800); photo('emparejar');
  const shown = (await js(`return document.querySelector('.modal .code')?.textContent ?? ''`)).replace(/\s/g, '');
  const b = await reach();
  must(shown === req.data.code, `móvil ${shown}, PC ${req.data.code}`); must(Object.values(b).every(Boolean), 'botones tapados: ' + JSON.stringify(b));
  await pc('remote_pair_answer', { req: req.data.req, ok: true });
  await until(() => js(`return document.querySelector('.page:not(.off)')?.dataset.tab === 'downloads'`), 15000, 'pantalla del PC');
  await sleep(1500); photo('controlando');
  const st = (await inv('remote_session')).ok;
  return { codigo: shown, sesion: st, movil: (await pc('remote_devices')).map((d) => [d.name, d.online]) };
});
await test('ventanas por encima de la barra', async () => {
  await inv('remote_disconnect');
  await section(L.nav.servers); await js(`document.querySelector('button[aria-label*="dit"], button[title*="dit"]').click()`); await sleep(900);
  photo('editar-servidor'); const b = await reach(); must(Object.values(b).every(Boolean), JSON.stringify(b));
  adb('shell', 'input', 'keyevent', '4'); await sleep(900);
  must((await titles()).length === 0, 'Atrás no cierra la ventana');
  return b;
});
await test('escanear el QR con la cámara', async () => {
  adb('shell', 'pm', 'grant', APP, 'android.permission.CAMERA');
  await section(D, L.settings.section.transfer);
  const t = Date.now();
  await click(L.transfer.scan);
  await sleep(2500); photo('camara');
  try {
    await until(async () => (await titles()).includes(L.transfer.importTitle), 60000, 'lectura del QR');
  } finally { photo('escaneado'); }
  const s = (Date.now() - t) / 1000;
  const p = await js(`return [...document.querySelectorAll('.counts strong')].map((x) => x.textContent)`);
  await click(L.common.cancel, '.modal footer button'); await sleep(500);
  return { segundos: s, contiene: p };
});
if (API >= 37)
  await test('permiso denegado: se explica', async () => {
    adb('shell', 'am', 'force-stop', APP); adb('shell', 'pm', 'revoke', APP, LAN); adb('shell', 'pm', 'clear-permission-flags', APP, LAN, 'user-set', 'user-fixed');
    await start(); await section(D, L.remote.mobileTitle);
    const texts = await systemPrompt(false); await sleep(800); photo('denegado');
    must((await titles()).includes(L.mobile.lanTitle), JSON.stringify(await titles()));
    await click(L.mobile.lanOpen, '.modal footer button'); await sleep(2500); photo('ajustes-de-la-app');
    return { aviso: texts, ventana: adb('shell', 'dumpsys window | grep mCurrentFocus') };
  });
// La prueba anterior deja delante los ajustes de Android y el permiso denegado (vuelve a pedirlo).
if (API >= 37) { adb('shell', 'pm', 'grant', APP, LAN); await start(); await sleep(1500); }
await test('ajustes: entrar, y Atrás (el botón del móvil) vuelve por donde se vino', async () => {
  await home(); photo('ajustes-portada'); const seen = [await where()];
  await click(L.nav.downloads, '.ms .row'); await sleep(700); photo('ajustes-descargas'); seen.push(await where());
  await click(L.settings.section.folders, '.list .row'); await sleep(700); photo('ajustes-carpetas'); seen.push(await where());
  for (let i = 0; i < 2; i++) { adb('shell', 'input', 'keyevent', '4'); await sleep(900); seen.push(await where()); }
  must(seen.join(' | ') === [L.nav.settings, L.nav.downloads, `${L.nav.downloads} › ${L.settings.section.folders}`, L.nav.downloads, L.nav.settings].join(' | '), seen.join(' | '));
  return seen;
});
await test('ajustes: todas las páginas se abren y nada se sale', async () => {
  await home(); const out = []; const n = await js(`return document.querySelectorAll('.ms .row').length`);
  const wide = () => js(`const w = document.documentElement.clientWidth; return [...document.querySelectorAll('.ms *')].filter((e) => { const r = e.getBoundingClientRect(); return r.width && r.right > w + 1; }).length`);
  for (let i = 0; i < n; i++) {
    await js(`document.querySelectorAll('.ms .row')[${i}].click()`); await sleep(600); const m = await js(`return document.querySelectorAll('.list .row').length`);
    if (!m) { const t = await where(); must((await wide()) === 0, 'se sale: ' + t); out.push(t); }
    for (let j = 0; j < m; j++) {
      await js(`document.querySelectorAll('.list .row')[${j}].click()`); await sleep(600); const t = await where(); must(t.includes('›') && (await wide()) === 0, 'mal: ' + t);
      must(await js(`return document.querySelectorAll('.content section').length`), 'vacía: ' + t); out.push(t); photo('pagina-' + i + '-' + j); await js(`document.querySelector('.bar .back').click()`); await sleep(500);
    }
    await js(`document.querySelector('.bar .back').click()`); await sleep(500);
  }
  must(out.length >= 14, out.join(', ')); return out;
});
await test('ajustes: buscar lleva al sitio, y la tarjeta de Nebula abre la licencia', async () => {
  await home(); await js(`const i = document.querySelector('.find input'); i.value = 'timeout'; i.dispatchEvent(new Event('input', { bubbles: true }));`); await sleep(700); photo('buscar');
  await js(`[...document.querySelectorAll('.jump')].find((x) => x.offsetParent).click()`); await sleep(700); const at = await where();
  must(at === `${L.nav.downloads} › ${L.settings.nav.queue}`, at);
  await home(); await js(`document.querySelector('.find button')?.click()`); await sleep(400); await js(`document.querySelector('.about.card').click()`); await sleep(700); photo('acerca-de');
  const v = await js(`return document.querySelector('.about .brand')?.textContent`); must(v.includes('1.13.1'), v);
  await click(L.settings.license.view, '.about .links button'); await sleep(900); photo('licencia');
  const words = await js(`return document.querySelector('.modal .selectable').innerText.split(/\\s+/).length`); must(words > 6000, words + ' palabras');
  adb('shell', 'input', 'keyevent', '4'); await sleep(800); must((await titles()).length === 0 && (await where()) === L.settings.section.about, 'Atrás no cierra la licencia');
  return { sitio: at, version: v.trim(), palabras: words };
});
await test('sin cierres inesperados', async () => {
  const c = adb('logcat', '-d', '-b', 'crash'); must(!c.includes(APP), c.slice(0, 1500));
});
fs.writeFileSync('out/resultados.json', JSON.stringify(results, null, 1));
log('\n' + results.map((r) => r.slice(0, 2).reverse().join('  ')).join('\n'));
process.exit(results.some((r) => r[1] === 'MAL') ? 1 : 0);
