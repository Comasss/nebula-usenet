<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // Bloque de una tarjeta de Configuración que ocupa todo el ancho: un título, su explicación (`description`, o
  // `info` si lleva formato) y una lista que se edita. Con `onrestore`, un botón para volver a la de serie.
  import { t } from '../lib/i18n.svelte.js';
  import Icon from './Icon.svelte';

  let { title, description = '', info = null, disabled = false, onrestore = null, children } = $props();
</script>

<div class="patterns" class:disabled>
  <div class="p-head">
    <div>
      <div class="p-title">{title}</div>
      <div class="p-desc">{#if info}{@render info()}{:else}{description}{/if}</div>
    </div>
    {#if onrestore}
      <button class="btn ghost sm" onclick={onrestore}><Icon name="refresh" size={13} /> {t('settings.restore')}</button>
    {/if}
  </div>
  {@render children()}
</div>

<style>
  .patterns { padding: 14px 18px 16px; border-top: 1px solid var(--border); transition: opacity 0.2s; }
  .patterns.disabled { opacity: 0.5; pointer-events: none; }
  .p-head { display: flex; justify-content: space-between; gap: 14px; }
  .p-title { font-weight: 560; }
  .p-desc { font-size: 12.5px; color: var(--muted); margin-top: 2px; }
  @media (max-width: 720px) {
    .patterns { padding: 14px; }
    .p-head { flex-direction: column; }
  }
</style>
