<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // Un ajuste que es un número, entre `min` y `max`. Si se deja vacío o no es un número, vuelve el que había.
  import { ui, saveSettings } from '../lib/state.svelte.js';

  let { name, min, max, unit = '' } = $props();

  function change(e) {
    const text = String(e.target.value).trim().replace(',', '.');
    const old = ui.settings[name];
    let v = Math.round(Number(text));
    if (!text || isNaN(v)) v = old;
    v = Math.max(min, Math.min(max, v));
    e.target.value = v;
    if (v !== old) saveSettings({ [name]: v });
  }
</script>

<input class="input small" type="number" {min} {max} value={ui.settings[name]} onchange={change} />
{#if unit}<span class="unit">{unit}</span>{/if}

<style>
  .small { width: 90px; height: 32px; text-align: end; }
  .unit { font-size: 12.5px; color: var(--muted); width: 32px; }
</style>
