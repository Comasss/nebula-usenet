// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

// Prueba la app de Android en un emulador, con adb:
// - la interfaz carga y guarda ajustes;
// - un .nzb abierto desde otra app llega a la cola, y el botón «Añadir NZB» también;
// - girar el móvil no recarga la interfaz;
// - quitar Nebula de Recientes no corta la descarga, y al volver a abrirla la interfaz la sigue, también en un
//   móvil al que le cuesta;
// - lo descargado es igual que el original, y al acabar se apaga el servicio que mantiene despierto el móvil;
// - si un archivo que abre otra app no se puede leer, se dice.
//
//   node dev/android-test.mjs <app.apk> <nntp-bench> [--shots=<carpeta>]
//
// El APK tiene que ser de depuración (`npx tauri android build --apk --debug --target x86_64`): solo así deja
// ver su web por el protocolo de Chrome. Se instala y se desinstala, así que no hay que usarla en un móvil en
// el que ya esté Nebula.
import { execFileSync, spawn } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const APP = 'com.nebula.downloader';
const args = process.argv.slice(2);
const shots = args.find((a) => a.startsWith('--shots='))?.slice(8);
const [apk, bench] = args.filter((a) => !a.startsWith('--'));
if (shots) mkdirSync(shots, { recursive: true });

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const adb = (...a) => execFileSync('adb', a, { encoding: 'utf8', maxBuffer: 1 << 28 }).trim();
const sh = (cmd) => adb('shell', cmd);
const quiet = (f) => { try { return f(); } catch { return ''; } };
const pid = () => quiet(() => sh(`pidof ${APP}`));

let step = '';
function done(text) {
  console.log(`  bien  ${text}`);
}
function must(ok, detail = '') {
  if (!ok) throw new Error(`${step}: ${detail}`);
}
async function until(what, secs, f) {
  step = what;
  const end = Date.now() + secs * 1000;
  let last;
  while (Date.now() < end) {
    try {
      const v = await f();
      if (v) return v;
      last = v;
    } catch (e) {
      last = e;
    }
    await sleep(500);
  }
  throw new Error(`${what}: no llega en ${secs} s (${last?.message ?? last})`);
}
function shot(name) {
  if (shots) writeFileSync(join(shots, `${name}.png`), execFileSync('adb', ['exec-out', 'screencap', '-p'], { maxBuffer: 1 << 28 }));
}

// ---- La web de la app, por el protocolo de Chrome ----

const PORT = 9333;

/** Se conecta a la página de Nebula que esté abierta y devuelve cómo ejecutar JavaScript en ella. */
async function connect() {
  return until('la interfaz carga', 90, async () => {
    adb('forward', `tcp:${PORT}`, `localabstract:webview_devtools_remote_${pid()}`);
    const pages = await fetch(`http://127.0.0.1:${PORT}/json`).then((r) => r.json());
    for (const p of pages.filter((p) => p.type === 'page' && !p.url.startsWith('about:'))) {
      const ws = new WebSocket(p.webSocketDebuggerUrl);
      await new Promise((ok, fail) => { ws.onopen = ok; ws.onerror = () => fail(new Error('WebSocket')); });
      let n = 0;
      const waiting = new Map();
      ws.onmessage = (m) => {
        const r = JSON.parse(m.data);
        waiting.get(r.id)?.(r);
        waiting.delete(r.id);
      };
      const run = async (expression) => {
        const id = ++n;
        const answer = new Promise((ok) => waiting.set(id, ok));
        ws.send(JSON.stringify({ id, method: 'Runtime.evaluate', params: { expression, awaitPromise: true, returnByValue: true } }));
        const r = await Promise.race([answer, sleep(15_000).then(() => null)]);
        if (!r) throw new Error(`sin respuesta a ${expression.slice(0, 80)}`);
        const e = r.result?.exceptionDetails;
        if (e) throw new Error(e.exception?.description ?? e.exception?.value ?? e.text);
        return r.result.result.value;
      };
      if (await run('!!document.querySelector("[data-nav], .wizard")')) {
        run.invoke = (cmd, a = {}) => run(`window.__TAURI_INTERNALS__.invoke(${JSON.stringify(cmd)}, ${JSON.stringify(a)})`);
        return run;
      }
      ws.close();
    }
    throw new Error(JSON.stringify(pages.map((p) => p.url)));
  });
}

// ---- Prueba ----

const work = mkdtempSync(join(tmpdir(), 'nebula-android-'));
const servers = [];

/** Publica un archivo en un servidor simulado que tarda `delay` ms en dar cada artículo. */
async function publish(name, bytes, port, delay) {
  const src = join(work, name);
  mkdirSync(src);
  const data = randomBytes(bytes);
  writeFileSync(join(src, `${name}.bin`), data);
  const nzb = join(work, `${name}.nzb`);
  const p = spawn(bench, ['--src', src, '--nzb', nzb, '--port', String(port), '--part', '40000', '--delay', String(delay)], { stdio: ['ignore', 'pipe', 'inherit'] });
  servers.push(p);
  let sent = 0;
  await new Promise((ok, fail) => {
    p.once('exit', (code) => fail(new Error(`nntp-bench: ${code}`)));
    p.stdout.on('data', (d) => {
      const text = String(d);
      if (text.includes('READY')) ok();
      for (const m of text.matchAll(/SENT \d+ (\d+)/g)) sent = Number(m[1]);
    });
  });
  return { name, nzb, sum: createHash('sha256').update(data).digest('hex'), sent: () => sent };
}

const open = (extra = '') => sh(`am start -W -n ${APP}/.MainActivity ${extra}`);

async function test() {
  // Unos 40 segundos de descarga: da tiempo a cerrar la ventana y volver.
  const slow = await publish('Desde.otra.app', 12_000_000, 1191, 500);
  const quick = await publish('Desde.el.boton', 400_000, 1192, 0);

  quiet(() => adb('uninstall', APP));
  adb('install', '-g', apk);
  quiet(() => adb('logcat', '-G', '16M'));
  adb('logcat', '-c');
  open();
  let run = await connect();
  shot('1-inicio');
  done('la interfaz carga');

  step = 'guardar ajustes';
  const server = (port, priority) => ({ id: `s${port}`, name: `prueba-${port}`, host: '10.0.2.2', port, ssl: false, username: 'test', password: 'test', connections: 2, priority, enabled: true });
  const s = await run.invoke('patch_settings', {
    patch: { firstRunDone: true, featuresChosen: true, askDestination: false, updateCheck: false, language: 'es', servers: [server(1191, 0), server(1192, 1)] },
  });
  must(s.servers.length === 2, JSON.stringify(s.servers));
  await run('location.reload()').catch(() => {});
  await sleep(1500);
  run = await connect();
  must(await run('!!document.querySelector("[data-nav]")'), 'sigue el asistente');
  done(`los ajustes se guardan (carpeta de descargas: ${s.downloadDir})`);

  // Otra app abre un .nzb: Android da permiso para leer esa dirección y nada más.
  adb('push', slow.nzb, '/sdcard/Download/prueba.nzb');
  sh('content call --uri content://media --method scan_volume --arg external_primary');
  const id = await until('Android ve el archivo', 20, () => /_id=(\d+)/.exec(sh("content query --uri content://media/external/file --projection _id --where \"_display_name='prueba.nzb'\""))?.[1]);
  open(`-a android.intent.action.VIEW -t application/x-nzb -d content://media/external/file/${id} --grant-read-uri-permission`);
  const job = () => run.invoke('get_queue').then((q) => q.jobs.find((j) => j.name.includes('prueba') || j.name.includes(slow.name)));
  await until('el .nzb de otra app llega a la cola', 30, job);
  await until('empieza a bajar', 30, async () => (await job()).done > 0);
  shot('2-bajando');
  done('un .nzb abierto desde otra app se descarga');

  step = 'girar el móvil';
  await run('window.siguesAqui = true');
  sh('settings put system accelerometer_rotation 0');
  sh('settings put system user_rotation 1');
  await sleep(2500);
  must(await run('window.siguesAqui === true'), 'la interfaz se ha recargado');
  shot('3-girado');
  sh('settings put system user_rotation 0');
  await sleep(1500);
  done('girar el móvil no recarga la interfaz');

  // Quitarla de Recientes, como con el dedo.
  step = 'quitar de Recientes';
  const before = pid();
  const task = /(?:Task\{[^}]*?#|taskId=|Task id #)(\d+)[^\n]*com\.nebula\.downloader/.exec(sh('dumpsys activity activities'))?.[1];
  must(task, 'no se encuentra la tarea');
  sh(`am stack remove ${task}`);
  await sleep(3000);
  shot('4-cerrada');
  must(!sh('dumpsys activity activities').match(/ResumedActivity[^\n]*com\.nebula\.downloader/), 'la ventana sigue');
  must(pid() === before, 'el proceso se ha cerrado');
  const sent = slow.sent();
  await sleep(4000);
  must(slow.sent() > sent, `la descarga se ha parado (${sent})`);
  done('quitarla de Recientes no corta la descarga');

  open('--ei nebula.slow 8000');
  run = await connect();
  must(pid() === before, 'se ha abierto otro proceso');
  const percent = () => run('document.querySelector(".job")?.innerText');
  const first = await until('la interfaz vuelve con la descarga', 30, percent);
  shot('5-de-vuelta');
  await until('y la descarga avanza en pantalla', 30, async () => (await percent()) !== first);
  done('al volver a abrirla, la interfaz sigue la misma descarga');

  // El botón «Añadir NZB»: el contenido va en base64.
  step = 'añadir desde la app';
  const path = await run.invoke('import_nzb', { name: 'botón.nzb', data: readFileSync(quick.nzb).toString('base64') });
  const preview = await run.invoke('inspect_nzb_file', { path });
  await run.invoke('add_job', { req: { token: preview.token, name: quick.name, destDir: '', password: null, paused: false, top: true, options: null, via: null } });
  done('el botón «Añadir NZB» funciona');

  const history = await until('las dos descargas terminan', 180, async () => {
    const h = await run.invoke('get_history');
    return h.length >= 2 && h;
  });
  shot('6-historial');
  for (const h of history) {
    must(h.status === 'completed', JSON.stringify(h));
    const post = h.name === quick.name ? quick : slow;
    step = `el contenido de ${h.name}`;
    const file = `${h.dest}/${post.name}.bin`;
    const sum = quiet(() => sh(`run-as ${APP} sha256sum '${file}'`)) || sh(`sha256sum '${file}'`);
    must(sum.startsWith(post.sum), `${file}: ${sum}`);
  }
  done('lo descargado es igual que el original');

  await until('sin descargas, el servicio se apaga', 30, () => !sh(`dumpsys activity services ${APP}`).includes('KeepAliveService'));
  done('al acabar se apaga el servicio que mantiene despierto el móvil');

  open('-a android.intent.action.VIEW -t application/x-nzb -d content://media/external/file/99999999');
  await until('se avisa de un archivo que no se puede leer', 30, () => run('[...document.querySelectorAll(".toast")].some((x) => x.innerText.includes("No se pudo leer el archivo"))'));
  shot('7-ilegible');
  done('de un archivo que no se puede leer se avisa');
}

/** Lo que hace falta para saber qué ha pasado: el registro de Nebula y lo que Android cuenta de ella. */
function diagnose() {
  quiet(() => shot('fallo'));
  console.error(quiet(() => sh(`run-as ${APP} sh -c 'cat $(find . -name nebula.log)'`)));
  const log = quiet(() => adb('logcat', '-d', '-b', 'main,system,crash,events', '-v', 'threadtime'));
  if (shots) writeFileSync(join(shots, 'logcat.txt'), log);
  const ours = /AndroidRuntime|DEBUG   |libc    : F|RustStdoutStderr|ANR in|am_(anr|crash|kill|proc_(start|died)).*nebula|Force finishing|(died|killing).*nebula/i;
  console.error(log.split('\n').filter((l) => ours.test(l) && !l.includes('s_glBindAttribLocation')).slice(-100).join('\n'));
  // Si se quedó parada, dónde estaba el hilo principal.
  quiet(() => { adb('root'); adb('wait-for-device'); });
  const traces = quiet(() => sh('cat /data/anr/* 2>/dev/null'));
  if (shots && traces) writeFileSync(join(shots, 'anr.txt'), traces);
  const at = traces.indexOf(`Cmd line: ${APP}`);
  if (at >= 0) console.error(/"main" prio[\s\S]*?\n\n/.exec(traces.slice(at))?.[0] ?? '');
}

let failed;
try {
  await test();
} catch (e) {
  failed = e;
  console.error('  MAL  ', e.message);
  diagnose();
}
for (const p of servers) p.kill();
process.exit(failed ? 1 : 0);
