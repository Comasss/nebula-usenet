// El APK de verdad: se instala la 1.13.0 publicada, se le ponen unos ajustes, se actualiza a la nueva
// y se baja un NZB al que le faltan artículos (par2 lo repara y 7-Zip lo extrae).
import { execFileSync, spawn } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import fs from 'node:fs';
const APP = 'com.nebula.downloader'; const DATA = `/data/data/${APP}`;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const adb = (...a) => { try { return execFileSync('adb', a, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], timeout: 180000 }).trim(); } catch (e) { return `ERROR ${e.stderr || e.message}`.trim(); } };
const sh = (c) => adb('shell', c);
let shot = 30;
const photo = (name) => fs.writeFileSync(`out/${++shot}-${name}.png`, execFileSync('adb', ['exec-out', 'screencap', '-p'], { maxBuffer: 1 << 26 }));
let bad = 0;
async function test(name, fn) {
  const t = Date.now();
  try { const r = await fn(); console.log(`BIEN  ${name} (${((Date.now() - t) / 1000).toFixed(1)} s)`, r === undefined ? '' : JSON.stringify(r)); }
  catch (e) { bad++; console.log(`MAL   ${name}: ${e.message}`); try { photo('fallo-' + name.replace(/[^a-z0-9]+/gi, '-').slice(0, 40)); } catch {} }
}
const must = (c, m) => { if (!c) throw new Error(m); };
async function until(fn, ms, what) { const end = Date.now() + ms; for (;;) { const v = await fn(); if (v) return v; if (Date.now() > end) throw new Error('no llega: ' + what); await sleep(1500); } }
const nodes = () => { sh('uiautomator dump /sdcard/w.xml'); return [...adb('exec-out', 'cat', '/sdcard/w.xml').matchAll(/<node [^>]*>/g)].map((m) => m[0]); };
const texts = () => nodes().map((n) => /text="([^"]*)"/.exec(n)?.[1] || /content-desc="([^"]*)"/.exec(n)?.[1]).filter(Boolean);
function tap(n) { const [, x1, y1, x2, y2] = /bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"/.exec(n).map(Number); sh(`input tap ${(x1 + x2) >> 1} ${(y1 + y2) >> 1}`); }
const start = () => sh(`am start -W -n ${APP}/.MainActivity`);

// Lo que se va a bajar: un 7z en volúmenes con su PAR2
fs.mkdirSync('out/src', { recursive: true });
const payload = randomBytes(24 << 20); fs.writeFileSync('out/prueba.bin', payload);
const sha = createHash('sha256').update(payload).digest('hex');
execFileSync('7z', ['a', '-mx0', '-v4m', 'src/prueba.7z', 'prueba.bin'], { cwd: 'out', stdio: 'ignore' });
execFileSync('bash', ['-c', 'par2 create -q -q -r20 -n3 prueba.par2 prueba.7z.*'], { cwd: 'out/src', stdio: 'ignore' });
const bench = spawn('target/release/nntp-bench', ['--src', 'out/src', '--nzb', 'out/Prueba.nzb', '--port', '1119', '--missing', '4'], { stdio: ['ignore', 'pipe', 'inherit'] });
await new Promise((ok) => bench.stdout.on('data', (d) => /READY/.test(d) && ok()));

adb('uninstall', APP); adb('root'); await sleep(3000); adb('wait-for-device');
await test('1.13.0 oficial con ajustes', async () => {
  const r = adb('install', 'viejo.apk'); must(/Success/.test(r), r);
  sh(`pm grant ${APP} android.permission.POST_NOTIFICATIONS; appops set --uid ${APP} MANAGE_EXTERNAL_STORAGE allow`);
  start(); await sleep(15000); sh(`am force-stop ${APP}`);
  const cfg = { language: 'en', firstRunDone: true, featuresChosen: true, featureNntp: true, featureIndexers: false, askDestination: false, downloadDir: '/storage/emulated/0/Download', servers: [{ id: 's1', name: 'Bench', host: '10.0.2.2', port: 1119, ssl: false, verifyCert: true, username: 'test', passwordEnc: Buffer.from('test').toString('base64'), connections: 4, priority: 0, enabled: true }] };
  fs.writeFileSync('out/config.json', JSON.stringify(cfg));
  adb('push', 'out/config.json', '/data/local/tmp/config.json');
  const out = sh(`cp /data/local/tmp/config.json ${DATA}/config.json && chown $(stat -c %u:%g ${DATA}) ${DATA}/config.json && chmod 600 ${DATA}/config.json && restorecon ${DATA}/config.json; ls -la ${DATA}`);
  start(); await sleep(8000);
  const ask = await until(() => nodes().find((n) => n.includes('permission_allow_button')), 25000, 'el aviso del permiso de red (el servidor está en la red local)'); tap(ask); await sleep(5000); photo('v1130');
  const seen = texts(); sh(`am force-stop ${APP}`);
  must(!seen.join(' ').includes('Welcome to'), 'no ha leído los ajustes: ' + out);
  return { archivos: out.split('\n').slice(1).map((l) => l.split(/\s+/).pop()), textos: seen.slice(0, 12) };
});
await test('actualizar a la nueva sin perder nada', async () => {
  const r = adb('install', '-r', 'nuevo.apk'); must(/Success/.test(r), r);
  start(); await sleep(14000); photo('nueva');
  must(!nodes().some((n) => n.includes('permission_allow_button')), 'vuelve a pedir el permiso');
  const cfg = JSON.parse(sh(`cat ${DATA}/config.json`));
  must(cfg.servers?.[0]?.passwordEnc === Buffer.from('test').toString('base64'), 'config.json: ' + JSON.stringify(cfg).slice(0, 300));
  const v = sh(`dumpsys package ${APP} | grep versionName`).trim(); must(v.includes('1.13.1'), v);
  return { version: v, copia: sh(`ls ${DATA} | grep bak`), textos: texts().slice(0, 12) };
});
await test('7-Zip y par2 del APK', async () => {
  const dir = sh(`pm path ${APP}`).replace('package:', '').replace(/\/base\.apk.*/s, '') + '/lib/arm64';
  const z = sh(`${dir}/lib7zz.so i | head -3`); const p = sh(`${dir}/libpar2.so -V`);
  must(/26\.06/.test(z), z || 'sin respuesta'); return { z: z.split('\n').filter(Boolean)[0], par2: p.split('\n')[0] };
});
await test('bajar, reparar y extraer un NZB', async () => {
  sh(`am force-stop ${APP}; rm -rf /sdcard/Download/Prueba*`);
  adb('push', 'out/Prueba.nzb', '/sdcard/Download/Prueba.nzb');
  sh(`am start -W -a android.intent.action.VIEW -d file:///sdcard/Download/Prueba.nzb -t application/x-nzb -n ${APP}/.MainActivity`);
  await sleep(6000); photo('bajando');
  let last = '';
  const file = await until(() => { last = sh('find /sdcard/Download -name prueba.bin -size +20000k'); return last.startsWith('/') && last; }, 1200000, 'el archivo extraído; hay: ' + sh('ls -R /sdcard/Download | head -40'));
  await sleep(4000); const got = sh(`sha256sum "${file}"`).split(' ')[0]; must(got === sha, `suma ${got}, esperada ${sha}`);
  photo('terminado');
  return { archivo: file, quedan: sh(`ls "$(dirname "${file}")"`).split('\n') };
});
await test('sin cierres inesperados (APK oficial)', async () => { const c = adb('logcat', '-d', '-b', 'crash'); must(!c.includes(APP), c.slice(0, 1500)); });
bench.kill(); fs.rmSync('out/src', { recursive: true, force: true }); fs.rmSync('out/prueba.bin', { force: true });
process.exit(bad ? 1 : 0);
