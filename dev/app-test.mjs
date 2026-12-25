// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

// Prueba la app de escritorio ya empaquetada, en el sistema en el que se ejecuta: abre un .nzb con Nebula
// cerrada, y otro con Nebula abierta, y espera a que los dos se descarguen de un servidor NNTP simulado, se
// reparen y se extraigan. Con eso se sabe que la ventana carga, que el sistema le pasa los archivos y que
// funcionan los par2 y 7-Zip que lleva dentro.
//
//   node dev/app-test.mjs --par2 <programa> --7z <programa> --bench <nntp-bench> -- <orden que abre un .nzb>
//
// Por ejemplo, en macOS: … -- open -a target/release/bundle/macos/Nebula.app
// Usa la carpeta de datos de siempre (así se prueba también la instancia única), por lo que solo se deja
// ejecutar si no existe: está pensado para la CI.
import { execFileSync, spawn } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

const argv = process.argv.slice(2);
const split = argv.indexOf('--');
const option = (name) => resolve(argv[argv.indexOf(name) + 1]);
const [par2, zip, bench] = ['--par2', '--7z', '--bench'].map(option);
const command = argv.slice(split + 1);

const DATA = {
  win32: () => join(process.env.APPDATA, 'Nebula'),
  darwin: () => join(homedir(), 'Library', 'Application Support', 'Nebula'),
  linux: () => join(process.env.XDG_CONFIG_HOME || join(homedir(), '.config'), 'Nebula'),
}[process.platform]();
if (existsSync(DATA)) {
  console.error(`Ya hay un Nebula en ${DATA}: esta prueba lo cambiaría`);
  process.exit(2);
}

const work = mkdtempSync(join(tmpdir(), 'nebula-app-'));
const downloads = join(work, 'bajadas');
const KEY = 'claveparalaprueba';
const API = `http://127.0.0.1:5077/api?apikey=${KEY}&output=json&mode=`;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const children = [];

/** Un NZB con un 7z en volúmenes, al que le faltan artículos que hay que reparar. */
async function publish(name, port) {
  const src = join(work, name);
  mkdirSync(src);
  const file = join(work, `${name}.bin`);
  const data = randomBytes(3_000_000);
  writeFileSync(file, data);
  execFileSync(zip, ['a', '-mx0', '-v400k', join(src, `${name}.7z`), file], { stdio: 'ignore' });
  const volumes = Array.from({ length: 8 }, (_, i) => `${name}.7z.00${i + 1}`);
  execFileSync(par2, ['create', '-q', '-s20000', '-r30', '-n2', `${name}.par2`, ...volumes], { cwd: src, stdio: 'ignore' });
  const nzb = join(work, `${name}.nzb`);
  const p = spawn(bench, ['--src', src, '--nzb', nzb, '--port', String(port), '--part', '40000', '--missing', '3'], { stdio: ['ignore', 'pipe', 'inherit'] });
  children.push(p);
  await new Promise((done, fail) => {
    p.stdout.on('data', (d) => String(d).includes('READY') && done());
    p.once('exit', (code) => fail(new Error(`nntp-bench: ${code}`)));
  });
  return { name, nzb, sum: createHash('sha256').update(data).digest('hex') };
}

function configure() {
  mkdirSync(DATA, { recursive: true });
  const server = (port) => ({ id: `s${port}`, name: `prueba-${port}`, host: '127.0.0.1', port, ssl: false, username: 'test', password: 'test', connections: 4, enabled: true });
  const settings = {
    firstRunDone: true,
    featuresChosen: true,
    askDestination: false,
    updateCheck: false,
    associateNzb: false,
    downloadDir: downloads,
    apiEnabled: true,
    apiKey: KEY,
    servers: [server(1191), { ...server(1192), priority: 1 }],
  };
  writeFileSync(join(DATA, 'config.json'), JSON.stringify(settings));
}

function launch(nzb) {
  const [bin, ...args] = command;
  console.log('$', bin, ...args, nzb);
  const p = spawn(bin, [...args, nzb], { stdio: 'inherit' });
  p.once('error', (e) => console.error(String(e)));
  children.push(p);
}

/** Espera a que esté en el historial y mira que el archivo sea el original. */
async function completed(post, secs) {
  const end = Date.now() + secs * 1000;
  let last = 'la API no contesta';
  while (Date.now() < end) {
    await sleep(1000);
    const get = (mode) => fetch(API + mode).then((r) => r.json());
    try {
      const slot = (await get('history')).history.slots.find((s) => s.name === post.name);
      if (slot?.status === 'Failed') throw Object.assign(new Error(slot.fail_message), { fatal: true });
      if (slot?.status === 'Completed') {
        const sum = createHash('sha256').update(readFileSync(join(slot.storage, `${post.name}.bin`))).digest('hex');
        if (sum !== post.sum) throw Object.assign(new Error(`${post.name}.bin no es igual al original`), { fatal: true });
        return console.log(`  bien  ${post.name}: descargado, reparado y extraído`);
      }
      last = JSON.stringify((await get('queue')).queue.slots.map((s) => [s.filename, s.status, s.percentage]));
    } catch (e) {
      if (e.fatal) throw e;
    }
  }
  throw new Error(`${post.name} no llega: ${last}`);
}

let failed;
try {
  const [one, two] = [await publish('Abierto.con.Nebula.cerrada', 1191), await publish('Abierto.con.Nebula.abierta', 1192)];
  configure();
  launch(one.nzb);
  await completed(one, 180);
  launch(two.nzb);
  await completed(two, 90);
} catch (e) {
  failed = e;
}
if (failed) {
  console.error('  MAL  ', failed.message);
  const log = join(DATA, 'logs', 'nebula.log');
  console.error(existsSync(log) ? readFileSync(log, 'utf8') : `No hay registro en ${log}`);
}
for (const p of children) p.kill();
process.exit(failed ? 1 : 0);
