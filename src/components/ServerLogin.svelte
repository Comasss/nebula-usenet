<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // nebula-server en el navegador: crear el usuario la primera vez o entrar. Se muestra antes
  // que la interfaz; al terminar se recarga la página ya con la sesión abierta.
  import { t } from '../lib/i18n.svelte.js';
  import { authPost } from '../lib/transport.js';
  import Icon from './Icon.svelte';
  import logo from '../assets/logo.svg';

  let { status } = $props();
  // Lo que dijo el servidor al abrir la página: no cambia hasta que se recarga.
  // svelte-ignore state_referenced_locally
  const setup = !!status?.needsSetup;
  // svelte-ignore state_referenced_locally
  const min = status?.minPassword ?? 8;
  let username = $state(setup ? 'admin' : '');
  let password = $state('');
  let repeat = $state('');
  // El enlace que enseña el servidor al arrancar ya lo trae: #setup=XXXXX-XXXXX.
  let code = $state(/[#&]setup=([\w-]+)/.exec(location.hash)?.[1] ?? '');
  let busy = $state(false);
  // svelte-ignore state_referenced_locally
  let error = $state(status ? '' : t('web.unreachable'));

  async function submit(e) {
    e.preventDefault();
    error = '';
    if (setup && password !== repeat) {
      error = t('web.mismatch');
      return;
    }
    busy = true;
    try {
      await authPost(setup ? 'setup' : 'login', { username, password, code: code.trim() });
      if (location.hash) history.replaceState(null, '', location.pathname + location.search);
      location.reload();
    } catch (err) {
      error = String(err);
      busy = false;
    }
  }
</script>

<div class="screen">
  <form class="box card" onsubmit={submit}>
    <div class="brand">
      <img src={logo} alt="" width="44" height="44" />
      <div>
        <div class="name grad-text">Nebula</div>
        <div class="muted small">Nebula Server{status?.version ? ` ${status.version}` : ''}</div>
      </div>
    </div>
    <h1>{setup ? t('web.setupTitle') : t('web.loginTitle')}</h1>
    {#if setup}<p class="muted">{t('web.setupDesc', { n: min })}</p>{/if}
    {#if setup}
      <label>
        <span>{t('web.setupCode')}</span>
        <input class="input code" bind:value={code} autocomplete="one-time-code" autocapitalize="characters" spellcheck="false" placeholder="XXXXX-XXXXX" required />
        <small class="muted">{t('web.setupCodeDesc')}</small>
      </label>
    {/if}
    <label>
      <span>{t('web.username')}</span>
      <input class="input" bind:value={username} autocomplete="username" autocapitalize="off" spellcheck="false" required />
    </label>
    <label>
      <span>{t('web.password')}</span>
      <input class="input" type="password" bind:value={password} autocomplete={setup ? 'new-password' : 'current-password'} minlength={setup ? min : undefined} required />
    </label>
    {#if setup}
      <label>
        <span>{t('web.repeat')}</span>
        <input class="input" type="password" bind:value={repeat} autocomplete="new-password" required />
      </label>
    {/if}
    {#if error}<div class="err"><Icon name="alert-triangle" size={14} /> {error}</div>{/if}
    <button class="btn primary" type="submit" disabled={busy || !username.trim() || !password || (setup && !code.trim())}>
      {#if busy}<Icon name="loader" size={16} class="spin" />{/if}
      {setup ? t('web.create') : t('web.signIn')}
    </button>
  </form>
</div>

<style>
  .screen { min-height: 100vh; display: grid; place-items: center; padding: 16px; background: var(--bg); }
  .box { width: min(400px, 100%); padding: 26px 24px; display: flex; flex-direction: column; gap: 14px; }
  .brand { display: flex; align-items: center; gap: 12px; }
  .name { font-family: var(--font-display); font-size: 22px; font-weight: 700; }
  .small { font-size: 12px; }
  h1 { margin: 6px 0 0; font-family: var(--font-display); font-size: 20px; font-weight: 650; }
  p { margin: 0; font-size: 13px; line-height: 1.5; }
  label { display: flex; flex-direction: column; gap: 6px; }
  label span { font-size: 12.5px; color: var(--muted); font-weight: 600; }
  .input { height: 40px; }
  .code { text-transform: uppercase; letter-spacing: 0.08em; font-variant-numeric: tabular-nums; }
  small { font-size: 12px; line-height: 1.45; }
  .err { display: flex; align-items: center; gap: 8px; font-size: 13px; color: var(--err); }
  .btn { height: 42px; justify-content: center; }
</style>
