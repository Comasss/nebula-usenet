// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

// Índice de Configuración, el mismo en el ordenador y en el móvil: pocas categorías y, dentro de cada una,
// sus subcategorías, con una o varias secciones de Settings.svelte. En el ordenador se despliegan en el
// menú; en el móvil, se entra en ellas. Se ve una cada vez, y el buscador mira en todas.
import { t } from './i18n.svelte.js';
import { ui } from './state.svelte.js';
import { isAndroid, isMobile, isServer, isWindows } from './platform.js';

// `hue`: el color de su icono en las listas.
const GROUPS = [
  {
    id: 'general', icon: 'settings', hue: 290,
    subs: [
      { id: 'interface', icon: 'palette', hue: 300, sections: ['look', 'features'] },
      { id: 'windows', icon: isAndroid ? 'smartphone' : 'monitor', hue: 200, sections: ['windows'] },
    ],
  },
  { id: 'search', icon: 'search', hue: 265, subs: [{ id: 'search', sections: ['search'] }] },
  {
    id: 'downloads', icon: 'download', hue: 200,
    subs: [
      { id: 'debrid', icon: 'cloud', hue: 215, sections: ['debrid'] },
      { id: 'folders', icon: 'folder', hue: 40, sections: ['folders'] },
      { id: 'queue', icon: 'gauge', hue: 160, sections: ['queue', 'schedule'] },
      { id: 'categories', icon: 'tag', hue: 70, sections: ['categories'] },
      { id: 'links', icon: 'clipboard', hue: 330, sections: ['links'] },
    ],
  },
  {
    id: 'post', icon: 'package', hue: 20,
    subs: [
      { id: 'repair', icon: 'archive', hue: 20, sections: ['repair'] },
      { id: 'finish', icon: 'bell', hue: 350, sections: ['finish'] },
    ],
  },
  {
    id: 'devices', icon: 'smartphone', hue: 140,
    subs: [
      { id: 'remote', icon: isAndroid ? 'monitor' : 'smartphone', hue: 250, sections: ['remote'] },
      { id: 'transfer', icon: 'qr', hue: 50, sections: ['transfer'] },
      { id: 'api', icon: 'plug', hue: 100, sections: ['api'] },
      { id: 'import', icon: 'download', hue: 180, sections: ['import'] },
    ],
  },
  { id: 'server', icon: 'user', hue: 50, subs: [{ id: 'server', sections: ['server'] }] },
  { id: 'about', icon: 'info', hue: 250, subs: [{ id: 'about', sections: ['updates', 'about'] }] },
];

// En el navegador (nebula-server) no hay portapapeles que vigilar, ventana, bandeja ni actualizador;
// la cuenta web solo existe allí.
const NOT_HERE = isServer ? ['links', 'windows', 'updates'] : ['server'];
// Lo que solo tiene sentido con esa función activada.
const NEEDS = { search: 'featureIndexers', debrid: 'featureNntp', schedule: 'featureNntp' };

/** ¿Existe esta sección aquí? (El buscador enseña también las de las funciones desactivadas.) */
export const hasSection = (id) => !NOT_HERE.includes(id);
const inUse = (id) => hasSection(id) && (!NEEDS[id] || !!ui.settings?.[NEEDS[id]]);

/** Las categorías con sus subcategorías, sin lo que no existe aquí o no se usa. */
export function settingsGroups() {
  return GROUPS.map((g) => ({
    ...g,
    subs: g.subs.map((sub) => ({ ...sub, sections: sub.sections.filter(inUse) })).filter((sub) => sub.sections.length),
  })).filter((g) => g.subs.length);
}

/** «downloads/folders» → su categoría y su subcategoría. Sin ella, `sub` es null (la lista), salvo
 *  que la categoría solo tenga una. */
export function settingsAt(path) {
  const [g, s] = (path ?? '').split('/');
  const groups = settingsGroups();
  const group = groups.find((x) => x.id === g) ?? groups[0];
  return { group, sub: group.subs.find((x) => x.id === s) ?? (group.subs.length === 1 ? group.subs[0] : null) };
}

const systemName = () => (isAndroid ? t('mobile.appTitle') : isWindows ? t('settings.section.windows') : t('msettings.system'));

export function groupTitle(id) {
  if (id === 'general' || id === 'devices') return t(`settings.nav.${id}`);
  if (id === 'downloads') return t('nav.downloads');
  if (id === 'server') return t('web.section');
  return t(`settings.section.${id}`);
}

export function subTitle(id) {
  if (id === 'interface' || id === 'queue' || id === 'repair') return t(`settings.nav.${id}`);
  if (id === 'windows') return systemName();
  if (id === 'remote' && isAndroid) return t('remote.mobileTitle');
  if (id === 'server') return t('web.section');
  return t(`settings.section.${id}`);
}

/** Un camino dentro de Configuración, para las explicaciones: «Configuración › Apps y dispositivos › API». Sale de
 *  los propios menús para que diga siempre lo mismo que ellos. */
export const settingsPath = (group, ...rest) => [t('nav.settings'), groupTitle(group), ...rest].join(' › ');

/** Una línea con lo que hay dentro (en las listas del móvil). */
export function subHint(id) {
  if (id === 'interface') return t('msettings.desc.general');
  if (id === 'remote' && !isAndroid) return t('msettings.desc.phones');
  return t(`msettings.desc.${id}`);
}

export function sectionTitle(id) {
  if (id === 'look') return t('settings.nav.interface');
  if (id === 'debrid') return t('settings.downloadMethod');
  if (id === 'search') return t('settings.searchTitle');
  if (id === 'windows') return isAndroid ? t('mobile.appTitle') : isWindows ? t('settings.windowsTitle') : t('settings.systemTitle');
  if (id === 'api') return t('api.title');
  return subTitle(id);
}

/** Dónde está una sección: su categoría y su subcategoría. */
export function placeOf(section) {
  for (const g of GROUPS) for (const sub of g.subs) if (sub.sections.includes(section)) return { group: g.id, sub: sub.id };
  return { group: 'general', sub: 'interface' };
}

// Otras palabras por las que se encuentra una sección al buscar: su nombre hasta la 1.13.0, o lo que
// hay dentro cuando no son filas de ajustes.
const ALSO = { look: 'settings.section.look', queue: 'settings.section.network', repair: 'settings.section.post', about: 'settings.license.view' };
export const searchText = (id) => `${sectionTitle(id)} ${subTitle(placeOf(id).sub)} ${ALSO[id] ? t(ALSO[id]) : ''}`;

// ---- Páginas del móvil ----
// `ui.settingsPage`: null (la portada), `servers`, `logs`… o `sec:` y la ruta de una categoría o de una
// subcategoría. Se recuerda el camino, para que Atrás vuelva por donde se vino.
export const trail = { pages: [], back: false };

export function openPage(id) {
  if (ui.settingsPage === id) return;
  if (ui.settingsPage) trail.pages.push(ui.settingsPage);
  trail.back = false;
  ui.settingsPage = id;
}

export function pageBack() {
  trail.back = true;
  ui.settingsPage = trail.pages.pop() ?? null;
}

/** Abre Ajustes por una de sus secciones, desde cualquier parte de la app. */
export function openSettings(section) {
  const { group, sub } = placeOf(section);
  if (isMobile) openPage(`sec:${group}/${sub}`);
  else ui.settingsPath = `${group}/${sub}`;
  ui.view = 'settings';
}
