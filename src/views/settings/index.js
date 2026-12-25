// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

// Las secciones de Configuración, en el orden en que salen al buscar. En qué página va cada una lo dice
// lib/settingsNav.js. `card: false`: la sección pone sus propias tarjetas.
import { isAndroid } from '../../lib/platform.js';
import Categories from '../../components/Categories.svelte';
import FinishActions from '../../components/FinishActions.svelte';
import RemoteSettings from '../../components/RemoteSettings.svelte';
import Schedule from '../../components/Schedule.svelte';
import About from './About.svelte';
import Account from './Account.svelte';
import Api from './Api.svelte';
import Features from './Features.svelte';
import Folders from './Folders.svelte';
import Import from './Import.svelte';
import Links from './Links.svelte';
import Look from './Look.svelte';
import Method from './Method.svelte';
import Queue from './Queue.svelte';
import Repair from './Repair.svelte';
import SearchOptions from './SearchOptions.svelte';
import System from './System.svelte';
import Transfer from './Transfer.svelte';
import Updates from './Updates.svelte';

export const SECTIONS = [
  { id: 'look', icon: 'palette', view: Look },
  { id: 'features', icon: 'sparkles', view: Features },
  { id: 'windows', icon: isAndroid ? 'smartphone' : 'monitor', view: System },
  { id: 'search', icon: 'search', view: SearchOptions },
  { id: 'debrid', icon: 'cloud', view: Method },
  { id: 'folders', icon: 'folder', view: Folders },
  { id: 'queue', icon: 'gauge', view: Queue },
  { id: 'schedule', icon: 'clock', view: Schedule },
  { id: 'categories', icon: 'tag', view: Categories, card: false },
  { id: 'links', icon: 'clipboard', view: Links },
  { id: 'repair', icon: 'package', view: Repair },
  { id: 'finish', icon: 'bell', view: FinishActions, card: false },
  { id: 'api', icon: 'plug', view: Api },
  { id: 'remote', icon: isAndroid ? 'monitor' : 'smartphone', view: RemoteSettings, card: false },
  { id: 'transfer', icon: 'qr', view: Transfer },
  { id: 'import', icon: 'download', view: Import },
  { id: 'server', icon: 'user', view: Account },
  { id: 'updates', icon: 'refresh', view: Updates },
  { id: 'about', icon: 'info', view: About, card: false },
];
