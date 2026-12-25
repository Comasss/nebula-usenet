<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // Un ajuste que es una carpeta: escrita a mano o elegida. `needed`: no se puede quedar sin ella, y vacía vuelve
  // la que había.
  import { t } from '../lib/i18n.svelte.js';
  import { pickFolder } from '../lib/platform.js';
  import { ui, saveSettings } from '../lib/state.svelte.js';

  let { name, needed = false, placeholder = undefined } = $props();

  function change(e) {
    const old = ui.settings[name];
    let v = e.target.value.trim();
    if (!v && needed) v = old;
    e.target.value = v;
    if (v !== old) saveSettings({ [name]: v });
  }

  async function pick() {
    const dir = await pickFolder({ defaultPath: ui.settings[name] || undefined });
    if (dir) saveSettings({ [name]: dir });
  }
</script>

<input class="input path" value={ui.settings[name]} {placeholder} onchange={change} />
<button class="btn sm" onclick={pick}>{t('common.browse')}</button>

<style>
  .path { width: 280px; height: 32px; font-size: 12.5px; }
  @media (max-width: 720px) {
    .path { width: 100%; }
  }
</style>
