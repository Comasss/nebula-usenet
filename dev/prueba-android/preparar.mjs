// El PC: sus ajustes, y una imagen para la cámara con el QR completo (no caduca ni necesita red).
import fs from 'node:fs';
import { execFileSync } from 'node:child_process';
const key = JSON.parse(fs.readFileSync('out/pc/auth.json', 'utf8')).adminKey;
export async function pc(cmd, args = {}) {
  const r = await fetch(`http://127.0.0.1:5090/api/v1/invoke/${cmd}`, { method: 'POST', headers: { 'x-api-key': key, 'content-type': 'application/json' }, body: JSON.stringify(args) });
  const v = await r.json();
  if (!r.ok) throw new Error(`PC ${cmd}: ${JSON.stringify(v)}`);
  return v;
}
const srv = (id, o) => ({ id, name: '', host: 'news.example.com', port: 563, ssl: true, verifyCert: true, username: 'ana', password: 'x', connections: 20, pipelining: 2, priority: 0, enabled: false, ...o });
await pc('patch_settings', { patch: { firstRunDone: true, featuresChosen: true, featureIndexers: true, servers: [srv('pc-1', { name: 'Principal', password: 'nueva', connections: 40 }), srv('pc-2', { name: 'Bloque', host: 'block.example.org', priority: 1 })], indexers: [{ id: 'pc-i1', name: 'Geek', url: 'https://api.nzbgeek.info', apiKey: 'clave-nueva', apiPath: '/api', enabled: true }], remoteEnabled: true, remotePort: 5078 } });
const qr = await pc('transfer_export');
fs.writeFileSync('out/qr.svg', qr.svg);
console.log('QR completo:', qr.code.length, 'caracteres');
// Varias copias: la cámara del emulador recorta la imagen y así siempre se ve alguna entera.
execFileSync('rsvg-convert', ['-w', '440', '-h', '440', 'out/qr.svg', '-o', 'out/qr.png']);
execFileSync('ffmpeg', ['-loglevel', 'error', '-y', '-i', 'out/qr.png', '-vf', 'pad=500:500:30:30:gray,loop=loop=8:size=1:start=0,tile=3x3', '-frames:v', '1', 'out/camara.png']);
