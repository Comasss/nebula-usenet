// Windows: instala la 1.13.0 publicada, le pone ajustes, la actualiza igual que hace la app y comprueba que todo sigue.
import { spawn, spawnSync, execSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import WebSocket from 'ws';
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const env = { ...process.env, WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: '--remote-debugging-port=9333 --remote-allow-origins=*' };
const dir = path.join(process.env.LOCALAPPDATA, 'Nebula'); const exe = path.join(dir, 'nebula.exe'); const data = path.join(process.env.APPDATA, 'Nebula');
fs.mkdirSync('out', { recursive: true });
let bad = 0;
async function test(name, fn) {
  const t = Date.now();
  try { const r = await fn(); console.log(`BIEN  ${name} (${((Date.now() - t) / 1000).toFixed(1)} s)`, r === undefined ? '' : JSON.stringify(r)); }
  catch (e) {
    bad++; console.log(`MAL   ${name}: ${e.message}`);
    try { await photo('fallo'); } catch { desktop('escritorio'); }
  }
}
const must = (c, m) => { if (!c) throw new Error(m); };
async function until(fn, ms, what) { const end = Date.now() + ms; for (;;) { const v = await fn(); if (v) return v; if (Date.now() > end) throw new Error('no llega: ' + what); await sleep(500); } }
function desktop(name) {
  try {
    execSync(`powershell -NoProfile -Command "Add-Type -A System.Windows.Forms,System.Drawing; $b=[System.Windows.Forms.SystemInformation]::VirtualScreen; $m=New-Object System.Drawing.Bitmap $b.Width,$b.Height; [System.Drawing.Graphics]::FromImage($m).CopyFromScreen($b.Location,[System.Drawing.Point]::Empty,$b.Size); $m.Save('${path.resolve('out', name + '.png').replaceAll('\\', '/')}')"`, { stdio: 'inherit' });
    console.log(execSync('powershell -NoProfile -Command "Get-CimInstance Win32_Process | ? { $_.Name -match \'nebula|msedgewebview2\' } | % { $_.Name + \' \' + $_.CommandLine } | select -First 6"', { encoding: 'utf8' }).slice(0, 3000));
  } catch (e) { console.log('sin captura: ' + e.message.slice(0, 300)); }
}
let ws; let seq = 0; const wait = new Map(); let shot = 0;
const send = (method, params = {}) => new Promise((ok) => { const id = ++seq; wait.set(id, ok); ws.send(JSON.stringify({ id, method, params })); });
async function js(code) {
  const r = await send('Runtime.evaluate', { expression: `(async () => { ${code} })()`, awaitPromise: true, returnByValue: true });
  if (r.result?.exceptionDetails) throw new Error(r.result.exceptionDetails.exception?.description ?? String(r.result.exceptionDetails.exception?.value));
  return r.result?.result?.value;
}
const inv = (cmd, args = {}) => js(`return await window.__TAURI_INTERNALS__.invoke(${JSON.stringify(cmd)}, ${JSON.stringify(args)})`);
async function photo(name) { const r = await send('Page.captureScreenshot', { format: 'png' }); fs.writeFileSync(`out/${++shot}-${name}.png`, Buffer.from(r.result.data, 'base64')); }
const running = () => /nebula\.exe/i.test(execSync('tasklist /FI "IMAGENAME eq nebula.exe"', { encoding: 'utf8' }));
async function open() {
  spawn(exe, [], { env, detached: true, stdio: 'ignore' }).unref();
  const page = await until(async () => { try { return (await (await fetch('http://127.0.0.1:9333/json')).json()).find((x) => x.type === 'page' && /tauri/.test(x.url)); } catch { return null; } }, 60000, 'la ventana de Nebula');
  ws = new WebSocket(page.webSocketDebuggerUrl); await new Promise((ok, ko) => { ws.on('open', ok); ws.on('error', ko); });
  ws.on('message', (m) => { const d = JSON.parse(m); if (d.id && wait.has(d.id)) { wait.get(d.id)(d); wait.delete(d.id); } });
  await until(() => js(`return !!document.querySelector('aside, nav, .overlay')`).catch(() => false), 40000, 'interfaz'); await sleep(1500);
}
async function quit() { inv('quit_app').catch(() => {}); await until(() => !running(), 20000, 'que se cierre'); ws.terminate(); await sleep(1000); }

await test('instalar la 1.13.0 y ponerle ajustes', async () => {
  const r = spawnSync('viejo.exe', ['/S'], { env }); must(r.status === 0 && fs.existsSync(exe), 'instalador: ' + r.status);
  await open(); const s = await inv('get_settings');
  await inv('save_settings', { settings: { ...s, language: 'es', firstRunDone: true, featuresChosen: true, featureNntp: true, featureIndexers: true, apiKey: s.apiKey || 'clave-de-sonarr', servers: [{ id: 's1', name: 'Principal', host: 'news.example.com', port: 563, ssl: true, verifyCert: true, username: 'ana', password: 'secreta', passwordEnc: '', connections: 12, priority: 0, enabled: false, retentionDays: 0, quotaGb: 0, quotaPeriod: 'month', quotaResetDay: 1 }] } });
  const v = (await inv('app_info')).version; await photo('1130'); await quit();
  must(!fs.readFileSync(path.join(data, 'config.json'), 'utf8').includes('secreta'), 'contraseña en claro');
  return { version: v };
});
await test('actualizar como lo hace la app', async () => {
  const setup = fs.readdirSync('nuevo').find((f) => f.endsWith('-setup.exe'));
  spawn(path.resolve('nuevo', setup), ['/S', '/R', '/UPDATE'], { env, detached: true, stdio: 'ignore' }).unref();
  await until(running, 120000, 'que se abra sola tras actualizar'); await sleep(6000);
  execSync('taskkill /F /IM nebula.exe'); await sleep(2000);
  await open(); const i = await inv('app_info'); const s = await inv('get_settings'); await photo('nueva');
  must(i.version === '1.13.1', JSON.stringify(i)); must(s.servers[0]?.password === 'secreta' && s.servers[0].pipelining === 2 && s.language === 'es', JSON.stringify(s.servers));
  return { version: i.version, copia: fs.existsSync(path.join(data, 'config.json.bak')) };
});
await test('ajustes nuevos en el ordenador', async () => {
  const tap = (sel, text) => js(`const b = [...document.querySelectorAll('${sel}')].find((x) => x.textContent.trim().startsWith('${text}')); if (!b) throw new Error('no está ${text}'); b.click();`);
  await tap('aside button, nav button', 'Configuración'); await sleep(900); await photo('ajustes');
  const out = []; for (const g of ['General', 'Búsqueda', 'Descargas', 'Post-procesado', 'Apps y dispositivos', 'Acerca de']) {
    await tap('.toc nav > button', g); await sleep(500); const subs = await js(`return [...document.querySelectorAll('.toc .subs button')].map((x) => x.textContent.trim())`);
    for (const x of subs.length ? subs : [null]) { if (x) { await tap('.toc .subs button', x); await sleep(400); } must(await js(`return document.querySelectorAll('.content section').length`), 'vacía: ' + g + ' ' + x); }
    await photo('ajustes-' + out.length); out.push(g + (subs.length ? ` [${subs.join(' | ')}]` : '')); }
  await tap('.about .links button', 'Licencia'); await sleep(900); await photo('licencia'); const n = await js(`return document.querySelector('.modal .selectable').innerText.length`); must(n > 30000, n); await js(`document.querySelector('.modal header .icon-btn').click()`); await sleep(500);
  return out;
});
await test('ofrecer los ajustes por la red y bajarlos', async () => {
  const o = await inv('transfer_offer_start'); const r = await inv('transfer_fetch', { code: o.code }); await inv('transfer_stop');
  must(r.preview.servers === 1, JSON.stringify(r.preview)); return { codigo: o.code.length, ...r.preview };
});
await test('7-Zip incluido', async () => {
  const f = [dir, data].flatMap((d) => fs.readdirSync(d, { recursive: true }).map((x) => path.join(d, x))).filter((x) => /1\.13\.1.*7z\.exe$/i.test(x));
  must(f.length, 'no está'); const out = spawnSync(f[0], ['i'], { encoding: 'utf8' }).stdout; must(/26\.06/.test(out), out.slice(0, 200)); return { usa: f[0].replace(process.env.USERPROFILE, '~'), carpetas: fs.readdirSync(path.dirname(path.dirname(f[0]))) };
});
await test('un config.json roto se recupera', async () => {
  await quit(); const f = path.join(data, 'config.json'); const t = fs.readFileSync(f); fs.writeFileSync(f, t.subarray(0, t.length >> 1));
  await open(); const s = await inv('get_settings'); await photo('recuperada');
  must(s.servers[0]?.password === 'secreta', JSON.stringify(s.servers)); await quit();
  return fs.readdirSync(data).filter((x) => x.startsWith('config.json'));
});
process.exit(bad ? 1 : 0);
