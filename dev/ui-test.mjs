// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

// Prueba la interfaz en un navegador de verdad (Chrome):
// - la demo (dev/preview.html) en los 12 idiomas, en escritorio y en móvil: que ninguna pantalla, tampoco las
//   de Configuración, dé un error, se salga por los lados ni enseñe el nombre de un texto en vez del texto;
// - nebula-server abierto por la IP, como lo abre quien lo instala en un NAS: crear el usuario, el
//   asistente, añadir un NZB, quitarlo y aguantar que el servidor se reinicie.
//
//   npm ci && npm run build && cargo build -p nebula-server
//   node dev/ui-test.mjs [target/debug/nebula-server]      (--shots=<carpeta> guarda capturas)
import { chromium } from 'playwright-core';
import { createServer } from 'vite';
import { spawn } from 'node:child_process';
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs';
import { networkInterfaces, tmpdir } from 'node:os';
import { join } from 'node:path';

const args = process.argv.slice(2);
const serverBin = args.find((a) => !a.startsWith('--')) ?? 'target/debug/nebula-server';
const shots = args.find((a) => a.startsWith('--shots='))?.slice(8);
if (shots) mkdirSync(shots, { recursive: true });

const texts = Object.fromEntries(readdirSync('src/locales').map((f) => [f.replace('.json', ''), JSON.parse(readFileSync(`src/locales/${f}`, 'utf8'))]));
const es = (key) => key.split('.').reduce((o, k) => o[k], texts.es);
/** ¿Es el nombre de un texto («nav.search») y no un texto? */
const isKey = (x) => /^\w+(\.\w+)+$/.test(x) && typeof x.split('.').reduce((o, k) => o?.[k], texts.es) === 'string';

const failures = [];
function check(ok, what, detail = '') {
  if (!ok) failures.push(what);
  if (!ok || detail === true) console.log(`${ok ? '  bien ' : '  MAL  '} ${what}`, detail === true ? '' : detail);
}

/** Una página que apunta sus errores. */
async function open(browser, options, url) {
  const context = await browser.newContext(options);
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(String(e)));
  page.on('console', (m) => m.type() === 'error' && errors.push(m.text()));
  await page.goto(url, { waitUntil: 'load' });
  return { page, errors, close: () => context.close() };
}

async function shot(page, name) {
  if (shots) await page.screenshot({ path: join(shots, `${name}.png`) });
}

// ---- La demo ----

const UA = (system) => `Mozilla/5.0 (${system}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0${system.includes('Android') ? ' Mobile' : ''} Safari/537.36`;
// Sin animaciones, para no pulsar en lo que se está yendo.
const LAYOUTS = {
  pc: { viewport: { width: 1000, height: 720 }, userAgent: UA('Windows NT 10.0; Win64; x64'), reducedMotion: 'reduce' },
  movil: { viewport: { width: 360, height: 760 }, userAgent: UA('Linux; Android 15; Pixel 8'), reducedMotion: 'reduce', hasTouch: true },
};

/** Mira la pantalla que se está viendo: que quepa a lo ancho y que sus textos sean textos. */
async function look(page, what, where) {
  await page.waitForTimeout(150);
  const out = await page.evaluate(() => {
    const walk = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    const found = [];
    while (walk.nextNode()) found.push(walk.currentNode.nodeValue.trim());
    const root = document.documentElement;
    return { over: root.scrollWidth - root.clientWidth, found };
  });
  check(out.over <= 0, `${what} se sale por los lados (${where})`, `${out.over} px`);
  const raw = out.found.filter(isKey);
  check(!raw.length, `${what} enseña nombres de textos (${where})`, raw);
  await shot(page, `demo-${where.replace(', ', '-')}-${what.replaceAll('/', '-')}`);
}

/** Las páginas de Configuración, con lo recogido desplegado: en el ordenador, las del menú; en el móvil, se entra. */
async function settings(page, layout, where) {
  const unfold = async () => {
    for (const more of await page.locator('.content .more[aria-expanded="false"]').all()) await more.click();
  };
  if (layout === 'pc') {
    const groups = page.locator('.toc nav > button');
    for (let i = 0; i < (await groups.count()); i++) {
      await groups.nth(i).click();
      await page.waitForTimeout(100);
      const subs = page.locator('.toc nav .subs button');
      for (let j = 0; j < Math.max(1, await subs.count()); j++) {
        if (await subs.count()) await subs.nth(j).click();
        await unfold();
        await look(page, `settings/${i}/${j}`, where);
      }
    }
    await page.fill('.toc .find input', 'par2');
    await look(page, 'settings/buscar', where);
    check(await page.locator('#sec-repair').isVisible(), `el buscador de Configuración encuentra PAR2 (${where})`);
    return;
  }
  const enter = async (rows, path) => {
    const n = await page.locator(rows).count();
    for (let i = 0; i < n; i++) {
      await page.locator(rows).nth(i).click();
      await page.waitForSelector('.ms .back');
      await unfold();
      await look(page, `${path}/${i}`, where);
      await enter('.ms .list .row', `${path}/${i}`);
      await page.click('.ms .back');
      await page.waitForTimeout(100);
    }
  };
  await enter('.ms .row, .ms button.about', 'settings');
}

async function demo(browser) {
  const vite = await createServer({ logLevel: 'error', server: { port: 1430, strictPort: false } });
  await vite.listen();
  const base = `${vite.resolvedUrls.local[0]}dev/preview.html`;
  try {
    for (const lang of Object.keys(texts)) {
      for (const [layout, options] of Object.entries(LAYOUTS)) {
        const where = `${lang}, ${layout}`;
        const { page, errors, close } = await open(browser, options, `${base}?lang=${lang}&api=1`);
        await page.waitForSelector('[data-nav]');
        await page.keyboard.press('Escape');
        check((await page.evaluate(() => document.documentElement.dir)) === (lang === 'ar' ? 'rtl' : 'ltr'), `dirección del texto (${where})`);
        const views = await page.evaluate(() => [...document.querySelectorAll('[data-nav]')].map((e) => e.dataset.nav));
        check(views.length >= 4, `menú (${where})`, views);
        for (const view of views) {
          await page.click(`[data-nav="${view}"]`);
          await look(page, view, where);
          if (view === 'settings') await settings(page, layout, where);
        }
        check(!errors.length, `errores en la demo (${where})`, errors.slice(0, 3));
        await close();
      }
    }
    console.log(`Demo: ${Object.keys(texts).length} idiomas, ${Object.keys(LAYOUTS).length} diseños`);
  } finally {
    await vite.close();
  }
}

// ---- nebula-server ----

const PORT = 5187;

/** Arranca el servidor y espera a que conteste. */
async function serve(data) {
  const p = spawn(serverBin, ['--data-dir', data, '--port', String(PORT), '--download-dir', join(data, 'bajadas')], { env: { ...process.env, LANG: 'es_ES.UTF-8' } });
  let log = '';
  p.stdout.on('data', (d) => (log += d));
  p.stderr.on('data', (d) => (log += d));
  for (let i = 0; i < 100; i++) {
    const ok = await fetch(`http://127.0.0.1:${PORT}/health`).then((r) => r.ok, () => false);
    if (ok) return { log: () => log, stop: () => new Promise((done) => { p.once('exit', done); p.kill(); }) };
    if (p.exitCode != null) break;
    await new Promise((r) => setTimeout(r, 200));
  }
  throw new Error(`nebula-server no arranca:\n${log}`);
}

const NZB = `<?xml version="1.0" encoding="UTF-8"?>
<nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><file poster="a" date="1700000000" subject="&quot;prueba.bin&quot; yEnc (1/1)">
<groups><group>alt.binaries.test</group></groups><segments><segment bytes="1000" number="1">uno@prueba</segment></segments></file></nzb>`;

async function server(browser) {
  // Por la IP y sin HTTPS, el navegador esconde varias funciones que por localhost sí están.
  const ip = Object.values(networkInterfaces()).flat().find((i) => i.family === 'IPv4' && !i.internal)?.address;
  if (!ip) console.log('  Esta máquina no tiene otra IP: se prueba por localhost');
  const url = `http://${ip ?? '127.0.0.1'}:${PORT}/`;
  const data = mkdtempSync(join(tmpdir(), 'nebula-ui-'));
  let nebula = await serve(data);
  try {
    const setup = /#setup=([\w-]+)/.exec(nebula.log())?.[1];
    check(setup, 'el registro da el enlace para crear el usuario', true);
    const { page, errors } = await open(browser, { viewport: { width: 1200, height: 800 }, locale: 'es-ES' }, `${url}#setup=${setup}`);
    const button = (key, root = page) => root.getByRole('button', { name: es(key), exact: true });
    await page.locator('input[type=password]').nth(0).fill('una-clave-larga');
    await page.locator('input[type=password]').nth(1).fill('una-clave-larga');
    await page.keyboard.press('Enter');

    await page.waitForSelector('.wizard');
    for (let i = 0; i < 8 && (await page.locator('.wizard').count()); i++) {
      const server = await page.locator('#sf-host').count();
      if (server) {
        await page.fill('#sf-host', 'nntps://news.example.com:443/');
        await page.fill('#sf-user', ' ana ');
      }
      // Se salta el paso de los indexadores.
      const skip = button('wizard.skip');
      await ((await skip.count()) && !server ? skip : page.locator('.wizard .btn.primary')).click();
      await page.waitForTimeout(500);
    }
    check(!(await page.locator('.wizard').count()), 'el asistente se termina', true);
    const invoke = (cmd, a = {}) =>
      page.evaluate(([c, x]) => fetch(`api/v1/invoke/${c}`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(x) }).then((r) => r.json()), [cmd, a]);
    const s = (await invoke('get_settings')).servers[0] ?? {};
    check(s.host === 'news.example.com' && s.port === 443 && s.username === 'ana', 'el servidor se guarda, y la dirección se arregla al pegarla', JSON.stringify([s.host, s.port, s.username]));
    await shot(page, 'servidor-inicio');

    // Añadir un NZB desde el botón, con el archivo que elige el navegador.
    await invoke('set_paused', { paused: true });
    await page.click('[data-nav=downloads]');
    const [chooser] = await Promise.all([page.waitForEvent('filechooser'), button('downloads.addNzb').first().click()]);
    await chooser.setFiles({ name: 'Prueba ñ.nzb', mimeType: 'application/x-nzb', buffer: Buffer.from(NZB) });
    await page.locator('.add-confirm').click();
    await page.waitForSelector('.job');
    check((await page.locator('.job').innerText()).includes('Prueba ñ'), 'el NZB llega a la cola', true);
    await shot(page, 'servidor-cola');

    // El servidor se reinicia: se avisa, y al volver sigue la sesión.
    await nebula.stop();
    await page.waitForFunction((x) => document.body.innerText.includes(x), es('app.offline'), { timeout: 20_000 });
    check(true, 'se avisa de que el servidor no contesta', true);
    errors.length = 0;
    nebula = await serve(data);
    await page.waitForFunction((x) => !document.body.innerText.includes(x), es('app.offline'), { timeout: 40_000 });
    await page.reload();
    await page.click('[data-nav=downloads]');
    await page.waitForSelector('.job');
    check(true, 'al volver, la cola y la sesión siguen', true);
    // Mientras no había servidor es normal que fallen las peticiones.
    errors.length = 0;

    // Todas las pantallas, y salir de la descarga.
    for (const view of await page.evaluate(() => [...document.querySelectorAll('[data-nav]')].map((e) => e.dataset.nav))) {
      await page.click(`[data-nav="${view}"]`);
      await page.waitForTimeout(400);
      await shot(page, `servidor-${view}`);
    }
    const [job] = (await invoke('get_queue')).jobs;
    await invoke('remove_job', { id: job.id, deleteFiles: true });
    await page.click('[data-nav=downloads]');
    await page.waitForFunction(() => !document.querySelector('.job'));
    check(!errors.length, 'sin errores en nebula-server', errors.slice(0, 5));
  } finally {
    await nebula.stop();
    rmSync(data, { recursive: true, force: true });
  }
}

const browser = await chromium.launch({ channel: process.env.CHROME ? undefined : 'chrome', executablePath: process.env.CHROME, args: ['--no-sandbox', '--no-proxy-server'] });
try {
  await server(browser);
  await demo(browser);
} catch (e) {
  check(false, String(e?.stack ?? e));
} finally {
  await browser.close();
}
console.log(failures.length ? `\n${failures.length} fallos` : '\nTodo bien');
process.exit(failures.length ? 1 : 0);
