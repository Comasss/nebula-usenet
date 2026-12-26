<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // Aviso dentro de una tarjeta de Configuración.
  import Icon from './Icon.svelte';

  let { icon = 'info', error = false, children } = $props();
</script>

<div class="note" class:err={error}><Icon name={icon} size={14} /> <span>{@render children()}</span></div>

<style>
  .note { display: flex; align-items: center; gap: 8px; padding: 0 0 12px; padding-inline: 64px 18px; margin-top: -4px; font-size: 12.5px; color: var(--muted); }
  .note.err { color: var(--err); }
  @media (max-width: 720px) {
    .note { padding: 0 14px 12px; }
  }
</style>
