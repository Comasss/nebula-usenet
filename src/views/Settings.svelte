<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  import { t, th, LANGUAGES, setLanguage, systemLanguage, locale } from '../lib/i18n.svelte.js';
  import { authPost, invoke, listen } from '../lib/transport.js';
  import { pickFolder, openUrl, isAndroid, isServer, isWindows, isDesktopApp } from '../lib/platform.js';
  import { fly, scale, slide } from 'svelte/transition';
  import Icon from '../components/Icon.svelte';
  import SettingRow from '../components/SettingRow.svelte';
  import SettingMore from '../components/SettingMore.svelte';
  import NavRow from '../components/NavRow.svelte';
  import Select from '../components/Select.svelte';
  import { ui, saveSettings, ask, toast, d } from '../lib/state.svelte.js';
  import { newId } from '../lib/id.js';
  import { call } from '../lib/remote.svelte.js';
  import { copyText } from '../lib/clipboard.js';
  import { settingsGroups, settingsAt, groupTitle, subTitle, subHint, sectionTitle, searchText, placeOf, hasSection, openPage, openSettings } from '../lib/settingsNav.js';
  import { usableDebrid, debridLabel, hasNntp } from '../lib/debrid.js';
  import ProgressBar from '../components/ProgressBar.svelte';
  import RemoteSettings from '../components/RemoteSettings.svelte';
  import * as f from '../lib/format.js';
  import { upd, checkUpdates, startUpdate, cancelDownload } from '../lib/updater.svelte.js';
  import { setContext, tick } from 'svelte';
  import { showSend, showReceive, showPaste, scanCode } from '../lib/transfer.svelte.js';
  import FinishActions from '../components/FinishActions.svelte';
  import Categories from '../components/Categories.svelte';
  import ChipList from '../components/ChipList.svelte';
  import Schedule from '../components/Schedule.svelte';
  import ImportDialog from '../components/ImportDialog.svelte';
  import LicenseDialog from '../components/LicenseDialog.svelte';

  // `only`: categoría o subcategoría fija (el móvil abre cada una como una página).
  // `query`: búsqueda que llega de fuera (la portada de Ajustes del móvil); sin ella se usa el buscador propio.
  let { only = null, query = null } = $props();
  // En el ordenador se ve siempre una subcategoría, y el menú despliega las de su categoría; en el móvil,
  // la que se ha abierto o la lista para elegirla. Al buscar, las secciones de todas (settingsNav.js).
  const groups = $derived(settingsGroups());
  const at = $derived(settingsAt(only ?? ui.settingsPath));
  const group = $derived(at.group);
  const sub = $derived(at.sub ?? (only ? null : group.subs[0]));
  const show = (id) => (q ? hasSection(id) : !!sub?.sections.includes(id));

  // ---- Buscador ----
  let localQuery = $state('');
  const q = $derived(f.fold(query ?? localQuery));
  setContext('settings-search', { get q() { return q; } });
  let contentEl = $state(null);
  let noResults = $state(false);

  // Si coincide el nombre de la sección, se muestra entera.
  const secHit = (id) => !!q && f.fold(searchText(id)).includes(q);

  $effect(() => {
    if (!q || !contentEl) {
      noResults = false;
      return;
    }
    tick().then(() => {
      noResults = ![...contentEl.querySelectorAll('section')].some((el) => getComputedStyle(el).display !== 'none');
    });
  });

  function onSearch(e) {
    localQuery = e.target.value;
    if (contentEl) contentEl.scrollTop = 0;
  }

  const s = $derived(ui.settings);
  const debridList = $derived(usableDebrid(s));
  let newPattern = $state('');

  /** Abre una categoría (`downloads`) o una subcategoría (`downloads/folders`). */
  function goTo(path) {
    if (only) return openPage(`sec:${path}`);
    ui.settingsPath = path;
    onSearch({ target: { value: '' } });
  }
  /** Va a una sección: desde otra, o desde los resultados de una búsqueda. */
  function go(id) {
    openSettings(id);
    onSearch({ target: { value: '' } });
  }
  const enter = () => ({ y: 8, duration: q ? 0 : d(200) });
  /** Lo que hay en un apartado recogido, para su descripción. */
  const more = (...keys) => keys.map((k) => t(k)).join(' · ');

  function setFeature(key, v) {
    const other = key === 'featureNntp' ? 'featureIndexers' : 'featureNntp';
    if (!v && !s[other]) {
      toast('warn', t('settings.keepOneFeature'));
      return;
    }
    saveSettings({ [key]: v });
  }

  const ACCENTS = [
    { id: 'nebula', a: '#7c5cff', b: '#22d3ee' },
    { id: 'ocean', a: '#3b82f6', b: '#2dd4bf' },
    { id: 'emerald', a: '#10b981', b: '#a3e635' },
    { id: 'sunset', a: '#f97316', b: '#ec4899' },
    { id: 'rose', a: '#ec4899', b: '#8b5cf6' },
  ];

  const systemLang = LANGUAGES.find((l) => l.code === systemLanguage())?.name ?? 'English';

  async function setLang(code) {
    if (await saveSettings({ language: code })) setLanguage(code);
  }

  function set(key) {
    return (v) => saveSettings({ [key]: v });
  }

  async function pick(key) {
    const dir = await pickFolder({ defaultPath: s[key] || undefined });
    if (dir) saveSettings({ [key]: dir });
  }

  /** Número entre `min` y `max`. Si se deja vacío o no es un número, vuelve el que había. */
  function num(key, min, max) {
    return (e) => {
      const text = String(e.target.value).trim().replace(',', '.');
      let v = Math.round(Number(text));
      if (!text || isNaN(v)) v = s[key];
      v = Math.max(min, Math.min(max, v));
      e.target.value = v;
      if (v !== s[key]) saveSettings({ [key]: v });
    };
  }

  /** Carpeta escrita a mano. `needed`: no se puede quedar sin ella, y vacía vuelve la que había. */
  function folder(key, needed) {
    return (e) => {
      let v = e.target.value.trim();
      if (!v && needed) v = s[key];
      e.target.value = v;
      if (v !== s[key]) saveSettings({ [key]: v });
    };
  }

  function addPattern() {
    const p = newPattern.trim();
    if (!p || s.clipboardPatterns.includes(p)) return;
    saveSettings({ clipboardPatterns: [...s.clipboardPatterns, p] });
    newPattern = '';
  }

  // ---- Importar de SABnzbd o NZBGet ----
  let importInput = $state(null);
  let imported = $state(null);
  async function importFile(e) {
    const file = e.target.files?.[0];
    e.target.value = '';
    if (!file) return;
    try {
      imported = await invoke('import_preview', { text: await file.text() });
    } catch (err) {
      toast('error', String(err));
    }
  }

  const DEFAULT_UNWANTED = ['exe', 'scr', 'com', 'bat', 'cmd', 'lnk', 'vbs', 'msi', 'ps1', 'jar'];
  const UNWANTED_ACTIONS = $derived(['off', 'warn', 'skip', 'fail'].map((v) => ({ value: v, label: t(`settings.unwantedAction.${v}`) })));
  const DUP_ACTIONS = $derived(['off', 'warn', 'pause', 'skip'].map((v) => ({ value: v, label: t(`settings.duplicateAction.${v}`) })));
  const ext = (v) => v.trim().replace(/^[.*]+/, '').toLowerCase();

  async function resetPatterns() {
    saveSettings({ clipboardPatterns: await invoke('default_patterns') });
  }

  // ---- Acerca de ----
  // Autoría: las versiones modificadas tienen que conservarla, con su enlace (NOTICE, apartado 1).
  const AUTHOR = { text: 'Nebula Usenet © 2026 Genis', url: 'https://github.com/Comasss/nebula-usenet' };
  // El código de esta versión. Si repartes una modificada, o la ofreces por la red, pon aquí el del tuyo.
  const SOURCE_URL = AUTHOR.url;
  let license = $state(false);

  // ---- API Newznab ----
  const DOCS_URL = 'https://github.com/Comasss/nebula-usenet/blob/main/docs/API.md';
  const SAB_DOCS_URL = 'https://github.com/Comasss/nebula-usenet/blob/main/docs/SABNZBD.md';
  // Host y puerto para Sonarr/Radarr. En nebula-server, los de esta misma página (las APIs
  // responden en el mismo puerto); en la app, la IP de la red local si está permitida o localhost.
  const webPort = location.port || (location.protocol === 'https:' ? '443' : '80');
  const sabPort = $derived(isServer ? webPort : s?.apiPort);
  const sabHost = $derived.by(() => {
    if (isServer) return location.hostname;
    const url = apiStatus?.urls?.[apiStatus.urls.length - 1] ?? `http://localhost:${s?.apiPort ?? 5077}/api`;
    try {
      return new URL(url).hostname;
    } catch {
      return 'localhost';
    }
  });
  let apiStatus = $state(null);
  let showKey = $state(false);
  const apiIndexers = $derived((s?.indexers ?? []).filter((i) => i.enabled).length);

  // Aparte, para no volver a preguntar en cada tecla del buscador.
  const apiShown = $derived(show('api'));
  $effect(() => {
    if (!apiShown) return;
    let off = null;
    invoke('api_status').then((st) => (apiStatus = st)).catch(() => {});
    listen('api-status', (e) => (apiStatus = e.payload)).then((fn) => (off = fn));
    return () => off?.();
  });

  // ---- nebula-server: herramientas y cuenta ----
  let tools = $state([]);
  async function loadTools() {
    if (isWindows || isAndroid) return;
    tools = await invoke('tools_status').catch(() => []);
  }
  loadTools();

  let account = $state({ user: '', current: '', next: '', again: '' });
  let showPw = $state(false);
  let adminKey = $state('');
  let showAdminKey = $state(false);
  if (isServer) {
    invoke('auth_admin_key')
      .then((k) => (adminKey = k))
      .catch(() => {});
    fetch('api/v1/auth', { credentials: 'same-origin' })
      .then((r) => r.json())
      .then((v) => (account.user = v.user ?? ''))
      .catch(() => {});
  }
  async function logout() {
    try {
      await authPost('logout');
      location.reload();
    } catch (err) {
      toast('error', String(err));
    }
  }
  async function changePassword(e) {
    e.preventDefault();
    if (!showPw && account.next !== account.again) return void toast('error', t('web.mismatch'));
    try {
      await invoke('auth_change', { current: account.current, password: account.next });
      account.current = account.next = account.again = '';
      toast('success', t('web.passwordChanged'));
    } catch (err) {
      toast('error', String(err));
    }
  }

  async function renewAdminKey() {
    const r = await ask({ title: t('api.regenerateTitle'), message: t('web.adminKeyRenew'), confirmLabel: t('api.regenerate'), danger: true, icon: 'key' });
    if (!r.ok) return;
    try {
      adminKey = await invoke('auth_renew_admin_key');
      toast('success', t('web.adminKeyRenewed'));
    } catch (err) {
      toast('error', String(err));
    }
  }

  function setApi(v) {
    saveSettings(v && !s.apiKey ? { apiEnabled: true, apiKey: newId() } : { apiEnabled: v });
  }

  async function regenerateKey() {
    const r = await ask({ title: t('api.regenerateTitle'), message: t('api.regenerateText'), confirmLabel: t('api.regenerate'), danger: true, icon: 'key' });
    if (!r.ok) return;
    if (await saveSettings({ apiKey: newId() })) toast('success', t('api.regenerated'));
  }

  async function copy(text) {
    if (await copyText(text)) toast('success', t('api.copied'), 2500);
  }

  const updInfo = $derived(upd.info);
  const updDesc = $derived.by(() => {
    if (upd.phase === 'downloading') return t('update.downloadingPct', { pct: Math.round(upd.total ? (upd.downloaded / upd.total) * 100 : 0) });
    if (upd.phase === 'error') return upd.error;
    if (updInfo?.available) return t('update.availableDesc');
    if (upd.checking) return t('update.checking');
    if (upd.checkedAt) return t('update.upToDateDesc', { time: new Date(upd.checkedAt).toLocaleTimeString(locale(), { hour: '2-digit', minute: '2-digit' }) });
    return t('update.neverChecked');
  });
</script>

{#snippet head(id, icon)}
  {#if q}
    <h2><button type="button" class="jump" onclick={() => go(id)}><Icon name={icon} size={18} /> {sectionTitle(id)} <small>{groupTitle(placeOf(id).group)}</small> <Icon name="chevron-right" size={14} /></button></h2>
  {:else if sub.sections.length > 1 && sectionTitle(id) !== subTitle(sub.id)}
    <h2><Icon name={icon} size={18} /> {sectionTitle(id)}</h2>
  {/if}
{/snippet}

{#snippet toolRow(tl)}
  <SettingRow label={tl.tool === 'par2' ? t('web.par2Path') : t('web.sevenZipPath')} description={tl.found ? t('web.toolFound', { path: tl.path }) : t('web.toolMissing', { path: tl.path })}>
    {#if !tl.found}<span class="chip warn"><Icon name="alert-triangle" size={11} /> {t('web.notFound')}</span>{/if}
    <input class="input path" value={tl.tool === 'par2' ? s.par2Path : s.sevenZipPath} placeholder={t('settings.automatic')} spellcheck="false"
      onchange={async (e) => { await saveSettings({ [tl.tool === 'par2' ? 'par2Path' : 'sevenZipPath']: e.target.value.trim() }); loadTools(); }} />
  </SettingRow>
{/snippet}

{#if imported}
  <ImportDialog {imported} onclose={() => (imported = null)} />
{/if}
{#if license}
  <LicenseDialog onclose={() => (license = false)} />
{/if}

{#if s}
  <div class="wrap" class:single={!!only} class:embedded={query !== null} class:searching={!!q}>
    {#if !only && query === null}
    <aside class="toc">
      <h1>{t('nav.settings')}</h1>
      <p class="saved"><Icon name="check" size={13} /> {t('settings.autosave')}</p>
      <label class="find">
        <Icon name="search" size={15} />
        <input type="search" placeholder={t('settings.searchPlaceholder')} value={localQuery} oninput={onSearch} onkeydown={(e) => e.key === 'Escape' && onSearch({ target: { value: '' } })} />
      </label>
      <nav>
        {#each groups as g (g.id)}
          {@const here = !q && group.id === g.id}
          {@const many = g.subs.length > 1}
          <button class:sel={here && !many} class:here={here && many} aria-expanded={many ? here : undefined} onclick={() => goTo(g.id)}>
            <Icon name={g.icon} size={16} /> {groupTitle(g.id)}
            {#if g.id === 'about' && updInfo?.available}<span class="new"></span>{/if}
          </button>
          {#if here && many}
            <div class="subs" transition:slide={{ duration: d(180) }}>
              {#each g.subs as x (x.id)}
                <button class:sel={sub.id === x.id} onclick={() => goTo(`${g.id}/${x.id}`)}>{subTitle(x.id)}</button>
              {/each}
            </div>
          {/if}
        {/each}
      </nav>
    </aside>
    {/if}

    <div class="content" bind:this={contentEl}>
      {#if !q}
        {#if !only}<h2 class="title">{group.subs.length > 1 ? subTitle(sub.id) : groupTitle(group.id)}</h2>{/if}
        {#if !sub}
          <div class="card group list" in:fly={enter()}>
            {#each group.subs as x (x.id)}
              <NavRow icon={x.icon} hue={x.hue} label={subTitle(x.id)} sub={subHint(x.id)} onclick={() => goTo(`${group.id}/${x.id}`)} />
            {/each}
          </div>
        {/if}
      {/if}
      {#if noResults}
        <div class="empty"><Icon name="search" size={22} /> {t('settings.noResults', { q: query ?? localQuery })}</div>
      {/if}
      {#if show('look')}
      <section id="sec-look" class:hit={secHit('look')} in:fly={enter()}>
        {@render head('look', 'palette')}
        <div class="card group">
          <SettingRow icon="globe" label={t('settings.language')} description={t('settings.languageDesc')}>
            <Select class="lang" value={s.language || ''} label={t('settings.language')} onchange={setLang}
              options={[{ value: '', label: t('settings.languageAuto', { lang: systemLang }) }, ...LANGUAGES.map((l) => ({ value: l.code, label: l.name }))]} />
          </SettingRow>
          <SettingRow icon="palette" label={t('settings.accent')}>
            <div class="swatches">
              {#each ACCENTS as a}
                <button class="swatch" class:sel={s.accent === a.id} style="--a:{a.a}; --b:{a.b}" title={a.id === 'nebula' ? 'Nebula' : t(`settings.accentName.${a.id}`)} onclick={() => saveSettings({ accent: a.id })}>
                  {#if s.accent === a.id}<span in:scale={{ duration: d(200) }}><Icon name="check" size={14} stroke={3} /></span>{/if}
                </button>
              {/each}
            </div>
          </SettingRow>
          <SettingRow icon="sparkles" label={t('settings.animations')} description={t('settings.animationsDesc')} checked={s.animations} onchange={set('animations')} />
          {#if isAndroid}
            <SettingRow icon="smartphone" label={t('settings.haptics')} description={t('settings.hapticsDesc')} checked={s.haptics !== false} onchange={set('haptics')} />
          {/if}
        </div>
      </section>
      {/if}

      {#if show('features')}
      <section id="sec-features" class:hit={secHit('features')} in:fly={enter()}>
        {@render head('features', 'sparkles')}
        <div class="card group">
          <SettingRow icon="search" label={t('nav.indexers')} description={t('settings.featIndexersDesc')} checked={s.featureIndexers} onchange={(v) => setFeature('featureIndexers', v)} />
          <SettingRow icon="server" label={t('settings.featNntp')} description={t('settings.featNntpDesc')} checked={s.featureNntp} onchange={(v) => setFeature('featureNntp', v)} />
          <SettingRow icon="rocket" label={t('settings.wizard')} description={t('settings.wizardDesc')}>
            <button class="btn sm" onclick={() => (ui.setupOpen = true)}>{t('common.open')}</button>
          </SettingRow>
        </div>
      </section>
      {/if}

      {#if show('windows')}
      <section id="sec-windows" class:hit={secHit('windows')} in:fly={enter()}>
        {@render head('windows', isAndroid ? 'smartphone' : 'monitor')}
        <div class="card group">
          {#if isAndroid}
            <SettingRow icon="folder" label={t('mobile.storageTitle')} description={t('mobile.storageText')}>
              {#if ui.storage}
                <span class="chip ok"><Icon name="check" size={11} stroke={3} /> OK</span>
              {:else}
                <button class="btn sm primary" onclick={async () => (ui.storage = await invoke('request_storage_access'))}>{t('mobile.storageGrant')}</button>
              {/if}
            </SettingRow>
          {:else}
            <SettingRow icon="file" label={t('settings.associate')} description={t('settings.associateDesc')} checked={s.associateNzb} onchange={set('associateNzb')} />
            <SettingRow icon="power" label={isWindows ? t('settings.startWithWindows') : t('settings.startWithSystem')} checked={s.startWithWindows} onchange={set('startWithWindows')} />
            <SettingRow label={t('settings.startMinimized')} checked={s.startMinimized} onchange={set('startMinimized')} />
            <SettingRow label={t('settings.minimizeToTray')} description={t('settings.minimizeToTrayDesc')} checked={s.minimizeToTray} onchange={set('minimizeToTray')} />
            <SettingRow label={t('settings.closeToTray')} description={t('settings.closeToTrayDesc')} checked={s.closeToTray} onchange={set('closeToTray')} />
            <SettingRow icon="moon" label={t('settings.keepAwake')} description={t('settings.keepAwakeDesc')} checked={s.keepAwake !== false} onchange={set('keepAwake')} />
          {/if}
          <SettingRow label={t('settings.notifyComplete')} checked={s.notifyComplete} onchange={set('notifyComplete')} />
          <SettingRow label={t('settings.notifyFailed')} checked={s.notifyFailed} onchange={set('notifyFailed')} />
          <SettingRow label={t('settings.confirmDelete')} checked={s.confirmDelete} onchange={set('confirmDelete')} />
        </div>
      </section>
      {/if}

      {#if show('search')}
      <section id="sec-search" class:hit={secHit('search')} in:fly={enter()}>
        {@render head('search', 'search')}
        <div class="card group">
          <SettingRow icon="layers" label={t('settings.dedup')} description={t('settings.dedupDesc')} checked={s.searchDedup} onchange={set('searchDedup')} />
          <SettingRow icon="zap" label={t('settings.quickAdd')} description={t('settings.quickAddDesc')} checked={s.searchQuickAdd} onchange={set('searchQuickAdd')} disabled={!s.featureNntp} />
          <SettingRow label={t('settings.searchLimit')} description={t('settings.searchLimitDesc')}>
            <input class="input small" type="number" min="10" max="500" value={s.searchLimit} onchange={num('searchLimit', 10, 500)} />
          </SettingRow>
          <SettingRow label={t('settings.nzbDir')} description={t('settings.nzbDirDesc')}>
            <input class="input path" value={s.nzbSaveDir} onchange={folder('nzbSaveDir', true)} />
            <button class="btn sm" onclick={() => pick('nzbSaveDir')}>{t('common.browse')}</button>
          </SettingRow>
          <SettingRow label={t('settings.nzbAsk')} checked={s.nzbAskSaveDir} onchange={set('nzbAskSaveDir')} />
          <SettingRow icon="layers" label={t('nav.indexers')} description={t('settings.indexersDesc')}>
            <button class="btn sm" onclick={() => (ui.view = 'indexers')}>{t('settings.manage')} <Icon name="chevron-right" size={14} /></button>
          </SettingRow>
        </div>
      </section>
      {/if}

      {#if show('debrid')}
      <section id="sec-debrid" class:hit={secHit('debrid')} in:fly={enter()}>
        {@render head('debrid', 'cloud')}
        <div class="card group">
          <SettingRow
            icon="download"
            label={t('settings.downloadWith')}
            description={debridList.length
              ? t(debridList.length > 1 ? 'settings.downloadWithDescMany' : 'settings.downloadWithDesc', { name: debridLabel(debridList[0]) })
              : t('settings.downloadWithNone')}>
            <div class="seg">
              <button class:sel={s.downloadVia !== 'debrid'} onclick={() => saveSettings({ downloadVia: 'nntp' })}><Icon name="server" size={14} /> Usenet (NNTP)</button>
              <button class:sel={s.downloadVia === 'debrid'} disabled={!debridList.length} onclick={() => saveSettings({ downloadVia: 'debrid' })}><Icon name="cloud" size={14} /> Debrid</button>
            </div>
          </SettingRow>
          {#if debridList.length && !hasNntp(s) && s.downloadVia !== 'debrid'}
            <div class="note"><Icon name="info" size={14} /> {t('settings.noNntpNote', { name: debridLabel(debridList[0]) })}</div>
          {/if}
          <SettingRow icon="server" label={t('settings.nntpServers')} description={t('settings.nntpServersDesc')}>
            <button class="btn sm" onclick={() => (ui.view = 'servers')}>{t('settings.manage')} <Icon name="chevron-right" size={14} /></button>
          </SettingRow>
          <SettingRow icon="cloud" label={t('settings.debridServices')} description={debridList.length ? t('settings.debridOrder', { list: debridList.map(debridLabel).join(', ') }) : t('settings.debridNone')}>
            <button class="btn sm" onclick={() => (ui.view = 'debrid')}>{t('settings.manage')} <Icon name="chevron-right" size={14} /></button>
          </SettingRow>
          <SettingMore hint={more('settings.fallbackNntp', 'settings.debridConns', 'settings.debridDelete')}>
            <SettingRow label={t('settings.fallbackNntp')} description={t('settings.fallbackNntpDesc')} checked={s.debridFallbackNntp} onchange={set('debridFallbackNntp')} />
            <SettingRow label={t('settings.debridConns')} description={t('settings.debridConnsDesc')}>
              <input class="input small" type="number" min="1" max="32" value={s.debridConnections} onchange={num('debridConnections', 1, 32)} />
            </SettingRow>
            <SettingRow label={t('settings.debridDelete')} description={t('settings.debridDeleteDesc')} checked={s.debridDeleteAfter} onchange={set('debridDeleteAfter')} />
          </SettingMore>
        </div>
      </section>
      {/if}

      {#if show('folders')}
      <section id="sec-folders" class:hit={secHit('folders')} in:fly={enter()}>
        {@render head('folders', 'folder')}
        <div class="card group">
          <SettingRow label={t('settings.downloadDir')} description={t('settings.downloadDirDesc')}>
            <input class="input path" value={s.downloadDir} onchange={folder('downloadDir', true)} />
            <button class="btn sm" onclick={() => pick('downloadDir')}>{t('common.browse')}</button>
          </SettingRow>
          <SettingRow label={t('settings.tempDir')} description={t('settings.tempDirDesc')}>
            <input class="input path" value={s.incompleteDir} placeholder={t('settings.automatic')} onchange={folder('incompleteDir')} />
            <button class="btn sm" onclick={() => pick('incompleteDir')}>{t('common.browse')}</button>
          </SettingRow>
          <SettingRow label={t('settings.askDestination')} description={t('settings.askDestinationDesc')} checked={s.askDestination} onchange={set('askDestination')} />
          <SettingRow label={t('settings.jobFolder')} description={t('settings.jobFolderDesc')} checked={s.createJobFolder} onchange={set('createJobFolder')} />
        </div>
      </section>
      {/if}

      {#if show('queue')}
      <section id="sec-queue" class:hit={secHit('queue')} in:fly={enter()}>
        {@render head('queue', 'gauge')}
        <div class="card group">
          <SettingRow icon="gauge" label={t('downloads.speedLimit')} description={t('settings.speedLimitDesc')}>
            <input class="input small" type="number" min="0" step="0.5" value={s.speedLimitKbps ? +(s.speedLimitKbps / 1024).toFixed(1) : 0}
              onchange={(e) => { const v = Math.max(0, parseFloat(String(e.target.value).replace(',', '.')) || 0); e.target.value = v; saveSettings({ speedLimitKbps: Math.round(v * 1024) }); }} />
            <span class="unit">MB/s</span>
          </SettingRow>
          <SettingRow label={t('add.paused')} description={t('settings.addPausedDesc')} checked={s.addPaused} onchange={set('addPaused')} />
          <SettingRow icon="layers" label={t('settings.duplicates')} description={t('settings.duplicatesDesc')}>
            <Select value={s.duplicateAction ?? 'warn'} options={DUP_ACTIONS} onchange={set('duplicateAction')} label={t('settings.duplicates')} />
          </SettingRow>
          <SettingMore hint={more('settings.precheck', 'settings.retries', 'settings.timeout', 'settings.historyLimit')}>
            <SettingRow icon="search" label={t('settings.precheck')} description={t('settings.precheckDesc')} keywords="STAT" checked={!!s.precheck} onchange={set('precheck')} />
            <SettingRow label={t('settings.retries')} description={t('settings.retriesDesc')}>
              <input class="input small" type="number" min="0" max="10" value={s.maxRetries} onchange={num('maxRetries', 0, 10)} />
            </SettingRow>
            <SettingRow label={t('settings.timeout')} description={t('settings.timeoutDesc')}>
              <input class="input small" type="number" min="5" max="300" value={s.timeoutSecs} onchange={num('timeoutSecs', 5, 300)} />
              <span class="unit">s</span>
            </SettingRow>
            <SettingRow label={t('settings.historyLimit')} description={t('settings.historyLimitDesc')}>
              <input class="input small" type="number" min="10" max="5000" value={s.historyLimit} onchange={num('historyLimit', 10, 5000)} />
            </SettingRow>
          </SettingMore>
        </div>
      </section>
      {/if}

      {#if show('schedule')}
      <section id="sec-schedule" class:hit={secHit('schedule')} in:fly={enter()}>
        {@render head('schedule', 'clock')}
        <div class="card group">
          <Schedule />
        </div>
      </section>
      {/if}

      {#if show('categories')}
      <section id="sec-categories" class:hit={secHit('categories')} in:fly={enter()}>
        {@render head('categories', 'tag')}
        <Categories />
      </section>
      {/if}

      {#if show('links')}
      <section id="sec-links" class:hit={secHit('links')} in:fly={enter()}>
        {@render head('links', 'clipboard')}
        <div class="card group">
          <SettingRow icon="clipboard" label={t('settings.clipboard')} description={t('settings.clipboardDesc')} checked={s.clipboardMonitor} onchange={set('clipboardMonitor')} />
          <SettingRow label={t('settings.clipboardInspect')} description={t('settings.clipboardInspectDesc')} checked={s.clipboardInspect} onchange={set('clipboardInspect')} disabled={!s.clipboardMonitor} />
          {#if !isAndroid}
            <SettingRow label={t('settings.clipboardShow')} description={t('settings.clipboardShowDesc')} checked={s.clipboardShowWindow} onchange={set('clipboardShowWindow')} disabled={!s.clipboardMonitor} />
          {/if}
          <div class="patterns" class:disabled={!s.clipboardMonitor}>
            <div class="p-head">
              <div>
                <div class="p-title">{t('settings.patterns')}</div>
                <div class="p-desc">{@html th('settings.patternsDesc')}</div>
              </div>
              <button class="btn ghost sm" onclick={resetPatterns}><Icon name="refresh" size={13} /> {t('settings.restore')}</button>
            </div>
            <div class="chips">
              {#each s.clipboardPatterns as p (p)}
                <span class="pchip" in:scale={{ start: 0.7, duration: d(200) }}>
                  <code>{p}</code>
                  <button onclick={() => saveSettings({ clipboardPatterns: s.clipboardPatterns.filter((x) => x !== p) })} aria-label={t('settings.removePattern')}><Icon name="x" size={12} /></button>
                </span>
              {/each}
              <form class="p-add" onsubmit={(e) => { e.preventDefault(); addPattern(); }}>
                <input class="input" placeholder={t('settings.addPattern')} bind:value={newPattern} />
              </form>
            </div>
          </div>
        </div>
      </section>
      {/if}

      {#if show('repair')}
      <section id="sec-repair" class:hit={secHit('repair')} in:fly={enter()}>
        {@render head('repair', 'package')}
        <div class="card group">
          <SettingRow icon="shield" label={t('settings.par2')} description={t('settings.par2Desc')} checked={s.par2Enabled} onchange={set('par2Enabled')} />
          <SettingRow icon="archive" label={t('settings.extract')} description={t('settings.extractDesc')} checked={s.extractEnabled} onchange={set('extractEnabled')} />
          <SettingRow label={t('settings.deleteArchives')} description={t('settings.deleteArchivesDesc')} checked={s.deleteArchives} onchange={set('deleteArchives')} disabled={!s.extractEnabled} />
          <SettingRow label={t('settings.deletePar2')} checked={s.deletePar2} onchange={set('deletePar2')} />
          <div class="patterns" class:disabled={!s.extractEnabled}>
            <div class="p-head">
              <div>
                <div class="p-title">{t('settings.passwords')}</div>
                <div class="p-desc">{t('settings.passwordsDesc')}</div>
              </div>
            </div>
            <ChipList items={s.extraPasswords ?? []} onchange={(v) => saveSettings({ extraPasswords: v })} placeholder={t('settings.addPassword')} removeLabel={t('common.remove')} />
          </div>
          <SettingRow icon="alert-triangle" label={t('settings.unwanted')} description={t('settings.unwantedDesc')} keywords="exe scr lnk">
            <Select value={s.unwantedAction ?? 'warn'} options={UNWANTED_ACTIONS} onchange={set('unwantedAction')} label={t('settings.unwanted')} />
          </SettingRow>
          {#each tools.filter((tl) => !tl.found) as tl (tl.tool)}{@render toolRow(tl)}{/each}
          <SettingMore hint={more('settings.deobfuscate', 'settings.directUnpack', 'settings.abortHopeless', 'settings.unwantedList')}>
            <SettingRow icon="sparkles" label={t('settings.deobfuscate')} description={t('settings.deobfuscateDesc')} checked={s.deobfuscate !== false} onchange={set('deobfuscate')} />
            <SettingRow label={t('settings.directUnpack')} description={t('settings.directUnpackDesc')} checked={!!s.directUnpack} onchange={set('directUnpack')} disabled={!s.extractEnabled} />
            <SettingRow icon="zap" label={t('settings.abortHopeless')} description={t('settings.abortHopelessDesc')} checked={s.abortHopeless} onchange={set('abortHopeless')} />
            <div class="patterns" class:disabled={(s.unwantedAction ?? 'warn') === 'off'}>
              <div class="p-head">
                <div>
                  <div class="p-title">{t('settings.unwantedList')}</div>
                  <div class="p-desc">{t('settings.unwantedListDesc')}</div>
                </div>
                <button class="btn ghost sm" onclick={() => saveSettings({ unwantedExtensions: DEFAULT_UNWANTED })}><Icon name="refresh" size={13} /> {t('settings.restore')}</button>
              </div>
              <ChipList items={s.unwantedExtensions ?? []} normalize={ext} onchange={(v) => saveSettings({ unwantedExtensions: v })} placeholder={t('settings.addExtension')} removeLabel={t('common.remove')} />
            </div>
            {#each tools.filter((tl) => tl.found) as tl (tl.tool)}{@render toolRow(tl)}{/each}
          </SettingMore>
        </div>
      </section>
      {/if}

      {#if show('finish')}
      <section id="sec-finish" class:hit={secHit('finish')} in:fly={enter()}>
        {@render head('finish', 'bell')}
        <FinishActions />
      </section>
      {/if}

      {#if show('api')}
      <section id="sec-api" class:hit={secHit('api')} in:fly={enter()}>
        {@render head('api', 'plug')}
        <div class="card group">
          {#if isServer}
            <div class="note"><Icon name="info" size={14} /> <span>{t('web.apiNote', { url: `${location.origin}/api` })}</span></div>
          {/if}
          <SettingRow icon="plug" label={t('api.enable')} description={t('api.enableDesc')} keywords={`API ${t('api.key')} ${t('api.port')} ${t('api.lan')} Newznab NZBHydra`} checked={!!s.apiEnabled} onchange={setApi} />
          {#if s.apiEnabled}
            {#if apiStatus?.error}
              <div class="note err"><Icon name="alert-triangle" size={14} /> {apiStatus.error}</div>
            {:else if !apiIndexers}
              <div class="note"><Icon name="info" size={14} /> {t('api.noIndexers')}</div>
            {/if}
            <SettingRow label={t('api.address')} description={t('api.addressDesc')}>
              <div class="urls">
                {#if isServer || apiStatus?.running}
                  {#each isServer ? [`${location.origin}/api`] : apiStatus.urls as url}
                    <span class="url"><code>{url}</code><button class="btn ghost sm icon" onclick={() => copy(url)} aria-label={t('api.copy')} title={t('api.copy')}><Icon name="copy" size={13} /></button></span>
                  {/each}
                {:else}
                  <span class="chip">{t('api.stopped')}</span>
                {/if}
              </div>
            </SettingRow>
            <SettingRow icon="key" label={t('api.key')} description={t('api.keyDesc')} wide>
              <input class="input key" readonly type={showKey ? 'text' : 'password'} value={s.apiKey} onfocus={(e) => e.target.select()} />
              <button class="btn ghost sm icon" onclick={() => (showKey = !showKey)} aria-label={t('common.showApiKey')} title={t('common.showApiKey')}><Icon name={showKey ? 'eye-off' : 'eye'} size={14} /></button>
              <button class="btn ghost sm icon" onclick={() => copy(s.apiKey)} aria-label={t('api.copy')} title={t('api.copy')}><Icon name="copy" size={14} /></button>
              <button class="btn sm" onclick={regenerateKey}><Icon name="refresh" size={13} /> {t('api.regenerate')}</button>
            </SettingRow>
            {#if !isServer}
              <SettingRow label={t('api.port')} description={t('api.portDesc')}>
                <input class="input small" type="number" min="1024" max="65535" value={s.apiPort} onchange={num('apiPort', 1024, 65535)} />
              </SettingRow>
              <SettingRow icon="wifi" label={t('api.lan')} description={t('api.lanDesc')} checked={!!s.apiLan} onchange={set('apiLan')} />
            {/if}
            <SettingMore label={t('api.sab.title')} hint={t('api.sab.desc')} rows={false}>
              <div class="sab">
                <p>{t('api.sab.desc')}</p>
                <ol>
                  <li>{t('api.sab.step1')}</li>
                  <li>
                    {t('api.sab.step2')}
                    <div class="sab-grid">
                      <span>Host</span><code>{sabHost}</code>
                      <span>Port</span><code>{sabPort}</code>
                      <span>URL Base</span><code class="muted">{t('api.sab.empty')}</code>
                      <span>API Key</span><span class="url"><code>{showKey ? s.apiKey : '•'.repeat(12)}</code><button class="btn ghost sm icon" onclick={() => copy(s.apiKey)} aria-label={t('api.copy')} title={t('api.copy')}><Icon name="copy" size={13} /></button></span>
                      <span>Category</span><code>{(s.categories ?? []).map((c) => c.name).join(' / ') || 'tv / movies'}</code>
                    </div>
                  </li>
                  <li>{t('api.sab.step3')}</li>
                </ol>
                {#if !(s.categories ?? []).length}
                  <div class="sab-warn"><Icon name="alert-triangle" size={14} /> <span>{t('api.sab.noCategories')}</span> <button class="btn sm" onclick={() => go('categories')}>{t('settings.section.categories')}</button></div>
                {/if}
                {#if !isServer && !s.apiLan}
                  <div class="sab-hint"><Icon name="info" size={13} /> {t('api.sab.lanHint')}</div>
                {/if}
                <button class="btn sm" onclick={() => openUrl(SAB_DOCS_URL)}><Icon name="external" size={13} /> {t('api.sab.docs')}</button>
              </div>
            </SettingMore>
            {#if isAndroid}
              <div class="note"><Icon name="smartphone" size={14} /> {t('api.androidNote')}</div>
            {/if}
          {/if}
          <SettingRow icon="external" label={t('api.docs')} description={t('api.docsDesc')}>
            <button class="btn sm" onclick={() => openUrl(DOCS_URL)}>{t('common.open')} <Icon name="chevron-right" size={14} /></button>
          </SettingRow>
        </div>
      </section>
      {/if}

      {#if show('remote')}
      <section id="sec-remote" class:hit={secHit('remote')} in:fly={enter()}>
        {@render head('remote', isAndroid ? 'monitor' : 'smartphone')}
        <RemoteSettings />
      </section>
      {/if}

      {#if show('transfer')}
      <section id="sec-transfer" class:hit={secHit('transfer')} in:fly={enter()}>
        {@render head('transfer', 'qr')}
        <div class="card group">
          {#if isAndroid}
            <SettingRow icon="scan" label={t('transfer.scanLabel')} description={t('transfer.scanDesc')}>
              <button class="btn sm primary" onclick={scanCode}><Icon name="scan" size={14} /> {t('transfer.scan')}</button>
            </SettingRow>
          {/if}
          <SettingRow icon="qr" label={t('transfer.sendLabel')} description={t('transfer.sendDesc')}>
            <button class="btn sm" onclick={showSend}>{t('transfer.showQr')}</button>
          </SettingRow>
          {#if !ui.info?.privateNetwork}
            <SettingRow icon="wifi" label={t('transfer.receiveLabel')} description={t('transfer.receiveDesc')}>
              <button class="btn sm{isAndroid ? '' : ' primary'}" onclick={showReceive}>{t('transfer.showQr')}</button>
            </SettingRow>
          {/if}
          <SettingRow icon="clipboard" label={t('transfer.pasteLabel')} description={t('transfer.pasteDescShort')}>
            <button class="btn sm" onclick={showPaste}>{t('transfer.paste')}</button>
          </SettingRow>
        </div>
      </section>
      {/if}

      {#if show('import')}
      <section id="sec-import" class:hit={secHit('import')} in:fly={enter()}>
        {@render head('import', 'download')}
        <div class="card group">
          <SettingRow icon="upload" label={t('import.fileLabel')} description={t('import.fileDesc')} keywords="SABnzbd NZBGet sabnzbd.ini nzbget.conf">
            <button class="btn sm primary" onclick={() => importInput?.click()}><Icon name="folder" size={14} /> {t('import.choose')}</button>
            <input bind:this={importInput} type="file" accept=".ini,.conf,text/plain" hidden onchange={importFile} />
          </SettingRow>
          <SettingRow icon="layers" label={t('import.indexersLabel')} description={t('import.indexersDesc')} keywords="Prowlarr NZBHydra2">
            <button class="btn sm" onclick={() => { ui.view = 'indexers'; ui.discoverOpen = true; }}>{t('settings.manage')} <Icon name="chevron-right" size={14} /></button>
          </SettingRow>
        </div>
      </section>
      {/if}

      {#if show('server')}
      <section id="sec-server" class:hit={secHit('server')} in:fly={enter()}>
        {@render head('server', 'user')}
        <div class="card group">
          <SettingRow icon="user" label={t('web.account', { user: account.user })} description={t('web.accountDesc')}>
            <button class="btn sm" onclick={logout}><Icon name="log-out" size={14} /> {t('web.signOut')}</button>
          </SettingRow>
          <form class="pw" onsubmit={changePassword}>
            <div class="pw-title">{t('web.changePassword')}</div>
            <input type="text" name="username" autocomplete="username" value={account.user} hidden readonly />
            <input class="input" type={showPw ? 'text' : 'password'} placeholder={t('web.currentPassword')} aria-label={t('web.currentPassword')} bind:value={account.current} autocomplete="current-password" />
            <input class="input" type={showPw ? 'text' : 'password'} placeholder={t('web.newPassword')} aria-label={t('web.newPassword')} bind:value={account.next} autocomplete="new-password" />
            {#if !showPw}
              <input class="input" type="password" placeholder={t('web.repeat')} aria-label={t('web.repeat')} bind:value={account.again} autocomplete="new-password" />
            {/if}
            <button type="button" class="btn ghost sm icon" onclick={() => (showPw = !showPw)} aria-label={t('common.showPassword')} title={t('common.showPassword')}><Icon name={showPw ? 'eye-off' : 'eye'} size={14} /></button>
            <button class="btn sm" type="submit" disabled={!account.current || !account.next || (!showPw && !account.again)}>{t('common.save')}</button>
          </form>
          <SettingRow icon="key" label={t('web.adminKey')} description={t('web.adminKeyDesc')} wide>
            <input class="input key" readonly type={showAdminKey ? 'text' : 'password'} value={adminKey} onfocus={(e) => e.target.select()} />
            <button class="btn ghost sm icon" onclick={() => (showAdminKey = !showAdminKey)} aria-label={t('common.showApiKey')} title={t('common.showApiKey')}><Icon name={showAdminKey ? 'eye-off' : 'eye'} size={14} /></button>
            <button class="btn ghost sm icon" onclick={() => copy(adminKey)} aria-label={t('api.copy')} title={t('api.copy')}><Icon name="copy" size={14} /></button>
            <button class="btn sm" onclick={renewAdminKey}><Icon name="refresh" size={13} /> {t('api.regenerate')}</button>
          </SettingRow>
          <SettingRow label={t('settings.confirmDelete')} checked={s.confirmDelete} onchange={set('confirmDelete')} />
        </div>
      </section>
      {/if}

      {#if show('updates')}
      <section id="sec-updates" class:hit={secHit('updates')} in:fly={enter()}>
        {@render head('updates', 'refresh')}
        <div class="card group">
          <SettingRow
            icon="rocket"
            label={updInfo?.available ? t('update.availableLabel', { version: updInfo.version }) : t('update.currentLabel', { version: ui.info?.version })}
            description={updDesc}>
            {#if updInfo?.available}
              {#if upd.phase === 'downloading'}
                <button class="btn sm ghost" onclick={cancelDownload}>{t('common.cancel')}</button>
              {:else}
                <button class="btn sm ghost" onclick={() => (upd.open = true)}>{t('update.whatsNew')}</button>
              {/if}
              <button class="btn sm primary" onclick={startUpdate} disabled={upd.phase === 'downloading' || upd.phase === 'installing'}>
                <Icon name={updInfo.kind ? 'download' : 'external'} size={14} /> {updInfo.kind ? t('update.now') : t('update.openPage')}
              </button>
            {:else}
              <button class="btn sm" onclick={() => checkUpdates({ manual: true })} disabled={upd.checking}>
                <span class="spin-wrap" class:spin={upd.checking}><Icon name="refresh" size={14} /></span> {t('update.check')}
              </button>
            {/if}
          </SettingRow>
          {#if upd.phase === 'downloading'}
            <div class="upd-progress">
              <ProgressBar value={upd.total ? (upd.downloaded / upd.total) * 100 : 0} active height={6} />
              <span>{f.bytes(upd.downloaded)} / {f.bytes(upd.total)}{#if upd.speed > 0}{' · '}{f.speed(upd.speed)}{/if}</span>
            </div>
          {/if}
          <SettingRow label={t('update.auto')} description={t('update.autoDesc')} checked={s.updateCheck !== false} onchange={set('updateCheck')} />
          {#if s.updateSkipped}
            <SettingRow label={t('update.skipped', { version: s.updateSkipped })} description={t('update.skippedDesc')}>
              <button class="btn sm" onclick={() => saveSettings({ updateSkipped: '' })}>{t('update.unskip')}</button>
            </SettingRow>
          {/if}
        </div>
      </section>
      {/if}

      {#if show('about')}
      <section id="sec-about" class:hit={secHit('about')} in:fly={enter()}>
        {@render head('about', 'info')}
        <div class="card about">
          <div class="brand">
            <div class="logo-big"><Icon name="download" size={26} stroke={2.4} /></div>
            <div>
              <div class="app-name grad-text">Nebula</div>
              <div class="muted">{t('settings.version', { version: ui.info?.version })}</div>
            </div>
          </div>
          {#if isServer}
            <p class="muted data-path"><Icon name="folder" size={13} /> <code class="selectable">{ui.info?.dataDir}</code></p>
          {/if}
          <p class="legal">
            <button type="button" class="author" onclick={() => openUrl(AUTHOR.url)}>{AUTHOR.text}</button><br />
            {t('settings.license.notice')}
          </p>
          <div class="links">
            <button class="btn sm" onclick={() => openUrl(SOURCE_URL)}><Icon name="external" size={14} /> {t('settings.license.source')}</button>
            <button class="btn sm" onclick={() => (license = true)}><Icon name="book" size={14} /> {t('settings.license.view')}</button>
            {#if isDesktopApp}
              <button class="btn sm" onclick={() => call('open_path', { path: ui.info.dataDir })}><Icon name="folder" size={14} /> {t('settings.dataDir')}</button>
              <button class="btn sm" onclick={() => call('open_path', { path: ui.info.logDir })}><Icon name="logs" size={14} /> {t('settings.logsDir')}</button>
            {/if}
          </div>
          <p class="legal">{@html th('settings.legal')}</p>
        </div>
      </section>
      {/if}
    </div>
  </div>
{/if}

<style>
  :global(.select.lang) { min-width: 220px; }
  .wrap { display: flex; height: 100%; max-width: 1140px; margin: 0 auto; }
  .toc { width: 240px; flex-shrink: 0; overflow-y: auto; padding: 26px 0 20px; padding-inline: 30px 10px; scrollbar-width: none; }
  h1 { margin: 0; font-family: var(--font-display); font-size: 26px; font-weight: 700; }
  .saved { display: flex; align-items: center; gap: 6px; margin: 6px 0 18px; font-size: 12px; color: var(--muted); }
  .toc nav { display: flex; flex-direction: column; gap: 2px; }
  .toc nav button {
    display: flex; align-items: center; gap: 10px;
    min-height: 36px; padding: 5px 12px;
    border: none; border-radius: 9px;
    background: transparent; color: var(--text-2);
    cursor: pointer; text-align: start; font-weight: 550;
    transition: background 0.2s, color 0.2s;
  }
  .toc nav button:hover { background: var(--panel-2); color: var(--text); }
  .toc nav button.sel { background: rgba(var(--accent-rgb), 0.14); color: var(--text); }
  .toc nav button.sel :global(svg) { color: var(--accent-2); }
  .toc nav button.here { color: var(--text); font-weight: 650; }
  .toc nav button.here :global(svg) { color: var(--accent-2); }
  .subs { display: flex; flex-direction: column; gap: 1px; margin: 2px 0 8px; margin-inline: 19px 0; padding-inline-start: 8px; border-inline-start: 1px solid var(--border-2); }
  .toc nav .subs button { min-height: 32px; padding: 5px 9px; font-size: 13px; }
  .toc nav .new { width: 7px; height: 7px; margin-inline-start: auto; border-radius: 50%; background: var(--accent-2); }
  .content { flex: 1; min-width: 0; overflow-y: auto; padding: 26px 0 60px; padding-inline: 20px 30px; }
  section { margin-bottom: 26px; }
  h2 { display: flex; align-items: center; gap: 10px; font-size: 15px; font-weight: 650; margin: 0 0 12px; color: var(--text); }
  h2 :global(svg) { color: var(--accent-2); }
  h2.title { margin: 2px 0 16px; font-family: var(--font-display); font-size: 20px; font-weight: 700; }
  .jump { display: flex; align-items: center; gap: 10px; padding: 0; border: none; background: none; color: inherit; font: inherit; text-align: start; cursor: pointer; }
  .jump small { font-size: 12px; font-weight: 500; color: var(--muted); }
  .jump :global(svg:last-child) { color: var(--muted); }
  .jump:hover small, .jump:hover :global(svg:last-child) { color: var(--text-2); }
  .group { overflow: hidden; }
  .path { width: 280px; height: 32px; font-size: 12.5px; }
  .small { width: 90px; height: 32px; text-align: end; }
  .unit { font-size: 12.5px; color: var(--muted); width: 32px; }
  .patterns { padding: 14px 18px 16px; border-top: 1px solid var(--border); transition: opacity 0.2s; }
  .patterns.disabled { opacity: 0.5; pointer-events: none; }
  .p-head { display: flex; justify-content: space-between; gap: 14px; }
  .p-title { font-weight: 560; }
  .p-desc { font-size: 12.5px; color: var(--muted); margin-top: 2px; }
  code { font-family: var(--mono); font-size: 12px; }
  .chips { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 12px; align-items: center; }
  .pchip { display: inline-flex; align-items: center; gap: 4px; height: 28px; padding: 0; padding-inline: 10px 4px; border-radius: 8px; background: var(--panel-3); border: 1px solid var(--border-2); }
  .pchip button { display: grid; place-items: center; width: 20px; height: 20px; border: none; border-radius: 5px; background: none; color: var(--muted); cursor: pointer; }
  .pchip button:hover { background: rgba(248, 113, 113, 0.18); color: var(--err); }
  .p-add .input { height: 28px; width: 160px; font-size: 12.5px; }
  .seg { display: flex; padding: 3px; gap: 3px; border-radius: 10px; background: var(--panel-2); border: 1px solid var(--border); }
  .seg button {
    display: inline-flex; align-items: center; gap: 6px;
    height: 28px; padding: 0 12px; border: none; border-radius: 7px;
    background: transparent; color: var(--text-2); font-size: 12.5px; font-weight: 600; cursor: pointer;
    transition: background 0.15s, color 0.15s;
  }
  .seg button:hover:not(:disabled) { color: var(--text); }
  .seg button.sel { background: rgba(var(--accent-rgb), 0.2); color: var(--text); box-shadow: inset 0 0 0 1px rgba(var(--accent-rgb), 0.45); }
  .seg button:disabled { opacity: 0.4; cursor: not-allowed; }
  .note { display: flex; align-items: center; gap: 8px; padding: 0 0 12px; padding-inline: 64px 18px; margin-top: -4px; font-size: 12.5px; color: var(--muted); }
  .note.err { color: var(--err); }
  .sab { padding: 14px 0 16px; padding-inline: 46px 18px; font-size: 12.5px; color: var(--text-2); display: flex; flex-direction: column; gap: 8px; align-items: flex-start; }
  .sab p { margin: 0; color: var(--muted); line-height: 1.5; }
  .sab > .btn { max-width: 100%; height: auto; min-height: 30px; padding-block: 5px; white-space: normal; text-align: start; }
  .sab ol { margin: 0; padding-inline-start: 18px; display: flex; flex-direction: column; gap: 6px; line-height: 1.5; }
  .sab-grid { display: grid; grid-template-columns: auto 1fr; gap: 4px 12px; align-items: center; margin-top: 6px; }
  .sab-grid > span:nth-child(odd) { color: var(--muted); font-size: 12px; }
  .sab-grid code { font-family: var(--mono); font-size: 12px; padding: 2px 7px; border-radius: 6px; background: var(--panel-3); justify-self: start; overflow-wrap: anywhere; }
  .sab-warn { display: flex; align-items: center; gap: 8px; color: var(--warn); flex-wrap: wrap; }
  .sab-hint { display: flex; align-items: center; gap: 6px; color: var(--muted); font-size: 12px; }
  .urls { display: flex; flex-direction: column; align-items: flex-end; gap: 4px; min-width: 0; }
  .url { display: inline-flex; align-items: center; gap: 4px; max-width: 100%; }
  .url code { padding: 4px 8px; border-radius: 7px; background: var(--panel-3); border: 1px solid var(--border-2); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; user-select: all; }
  .key { width: 230px; height: 32px; font-family: var(--mono); font-size: 12px; }
  .icon { width: 32px; padding: 0; justify-content: center; }
  .swatches { display: flex; gap: 10px; }
  .swatch {
    width: 30px; height: 30px; border-radius: 50%;
    border: 2px solid transparent;
    background: linear-gradient(135deg, var(--a), var(--b));
    cursor: pointer; display: grid; place-items: center; color: #fff;
    transition: transform 0.2s var(--ease), box-shadow 0.2s;
  }
  .swatch:hover { transform: scale(1.12); }
  .swatch.sel { box-shadow: 0 0 0 2px var(--bg), 0 0 0 4px var(--a); }
  .about { padding: 20px; }
  .brand { display: flex; align-items: center; gap: 16px; }
  .logo-big { width: 56px; height: 56px; border-radius: 16px; display: grid; place-items: center; background: var(--grad-diag); color: #fff; box-shadow: 0 10px 30px -10px rgba(var(--accent-rgb), 0.9); }
  .app-name { font-family: var(--font-display); font-size: 22px; font-weight: 750; }
  .links { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 16px; }
  .data-path { display: flex; align-items: center; gap: 6px; margin: 12px 0 0; font-size: 12.5px; overflow-wrap: anywhere; }
  .pw { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; padding: 12px 18px; border-top: 1px solid var(--border); }
  .pw-title { width: 100%; font-size: 13.5px; font-weight: 600; }
  .pw .input { flex: 1 1 180px; min-width: 0; }
  .upd-progress { display: flex; align-items: center; gap: 12px; padding: 0 0 14px; padding-inline: 64px 18px; margin-top: -4px; font-size: 12px; color: var(--muted); font-variant-numeric: tabular-nums; }
  .upd-progress span { flex-shrink: 0; }
  .spin-wrap { display: inline-flex; }
  .legal { font-size: 12px; color: var(--muted); line-height: 1.6; margin: 16px 0 0; }
  .author { border: none; background: none; padding: 0; font: inherit; font-size: 13px; font-weight: 600; color: var(--text); cursor: pointer; }
  .author:hover { color: var(--accent-2); }

  .find {
    display: flex; align-items: center; gap: 8px;
    height: 36px; margin: 0 0 14px; padding: 0 12px;
    border-radius: 10px; border: 1px solid var(--border); background: var(--panel);
    color: var(--muted);
    transition: border-color 0.15s;
  }
  .find:focus-within { border-color: rgba(var(--accent-rgb), 0.5); }
  .find input { flex: 1; min-width: 0; border: none; outline: none; background: none; color: var(--text); font: inherit; font-size: 13px; }
  .empty { display: flex; flex-direction: column; align-items: center; gap: 10px; padding: 50px 20px; color: var(--muted); text-align: center; }
  /* Buscando: solo las filas que coinciden y las secciones que tienen alguna (o cuyo título coincide). */
  .searching :global(section.hit .srow.miss) { display: flex; }
  .searching :global(section:not(.hit):not(:has(.srow:not(.miss)))) { display: none; }
  .searching :global(section:not(.hit) .patterns),
  .searching :global(section:not(.hit) .note),
  .searching :global(section:not(.hit) .upd-progress) { display: none; }
  .embedded .content { padding: 0; overflow: visible; }
  .embedded section { margin-bottom: 18px; }

  .single .content { padding-top: 6px; overflow: visible; }
  .single section:last-child { margin-bottom: 0; }
  @media (max-width: 720px) {
    .wrap { flex-direction: column; }
    .toc { width: auto; padding: 16px 14px 0; }
    .find { margin-bottom: 10px; }
    .toc nav { flex-flow: row wrap; gap: 6px; padding-bottom: 10px; }
    .subs { flex-flow: row wrap; gap: 6px; order: 1; width: 100%; margin: 4px 0 0; padding: 0; border: none; }
    .toc nav button { flex-shrink: 0; height: 34px; padding: 0 12px; border-radius: 999px; background: var(--panel); border: 1px solid var(--border); white-space: nowrap; }
    .toc nav button.sel { border-color: rgba(var(--accent-rgb), 0.4); }
    h1 { font-size: 23px; }
    .saved { margin: 4px 0 12px; }
    .content { padding: 8px 14px 40px; }
    section { margin-bottom: 24px; }
    :global(.select.lang) { min-width: 0; width: 100%; }
    .path { width: 100%; }
    .note { padding: 0 14px 12px; }
    .sab { padding: 12px 14px 14px; }
    .urls { align-items: stretch; width: 100%; }
    .url code { flex: 1; }
    .key { flex: 1; width: auto; min-width: 0; }
    .upd-progress { padding: 0 14px 14px; flex-direction: column; align-items: stretch; gap: 6px; }
    .patterns { padding: 14px; }
    .p-head { flex-direction: column; }
  }
</style>
