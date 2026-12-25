// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

import './app.css';
import { mount, unmount } from 'svelte';
import App from './App.svelte';
import PowerCountdown from './components/PowerCountdown.svelte';
import ServerLogin from './components/ServerLogin.svelte';
import { isAndroid, isMobile, isServer, onLayoutChange } from './lib/platform.js';
import { t, useLanguage } from './lib/i18n.svelte.js';
import { session } from './lib/transport.js';

const root = document.documentElement.classList;
root.toggle('mobile', isMobile);
root.toggle('web', isServer);
// Solo la app de Android: ajustes de fluidez (desenfoques más ligeros, animaciones más baratas).
root.toggle('android', isAndroid);

// Menú contextual del navegador desactivado salvo en campos de texto (en la app).
if (!isServer) {
  document.addEventListener('contextmenu', (e) => {
    if (!e.target.closest('input, textarea, .selectable')) e.preventDefault();
  });
}

const target = document.getElementById('app');

async function start() {
  await useLanguage();
  // En el navegador hay que entrar antes (o crear el usuario la primera vez).
  if (isServer) {
    session.unreachable = () => t('web.unreachable');
    const status = await fetch('api/v1/auth', { credentials: 'same-origin' })
      .then((r) => r.json())
      .catch(() => null);
    if (!status || status.needsSetup || !status.user) return mount(ServerLogin, { target, props: { status } });
    // Si la sesión caduca o se cierra en otra pestaña, se vuelve a pedir.
    session.onAuthNeeded = () => location.reload();
  }
  // La ventana de la cuenta atrás de apagado carga la misma página con #power.
  if (location.hash === '#power') return mount(PowerCountdown, { target });
  let app = mount(App, { target });
  onLayoutChange(() => {
    unmount(app);
    root.toggle('mobile', isMobile);
    app = mount(App, { target });
  });
  return app;
}

start();
