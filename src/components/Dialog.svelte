<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  import { t } from '../lib/i18n.svelte.js';
  import Modal from './Modal.svelte';
  import Switch from './Switch.svelte';
  import Icon from './Icon.svelte';
  import { ui, closeDialog } from '../lib/state.svelte.js';

  const dlg = $derived(ui.dialog);
  let showPw = $state(false);
  // Las que salen solas no se pueden contestar en el primer instante: el clic iba a otra cosa.
  let ready = $state(true);
  $effect(() => {
    showPw = false;
    if (!dlg?.guard) return void (ready = true);
    ready = false;
    const timer = setTimeout(() => (ready = true), dlg.guard);
    return () => clearTimeout(timer);
  });

  function ok() {
    if (!ready) return;
    closeDialog({ ok: true, checked: dlg.checked, value: dlg.value });
  }
  function cancel() {
    closeDialog({ ok: false, checked: false, value: '' });
  }
</script>

{#if dlg}
  {#key dlg.id}
  <div class="layer">
    <Modal title={dlg.title} icon={dlg.icon} iconKind={dlg.danger ? 'err' : 'accent'} width={460} onclose={cancel}>
      {#if dlg.message}<p class="msg">{dlg.message}</p>{/if}
      {#if dlg.input}
        <div class="field">
          {#if dlg.input.label}<label for="dlg-input">{dlg.input.label}</label>{/if}
          <div class="pw">
            <!-- svelte-ignore a11y_autofocus -->
            <input
              id="dlg-input"
              class="input"
              type={dlg.input.password && !showPw ? 'password' : 'text'}
              placeholder={dlg.input.placeholder ?? ''}
              bind:value={ui.dialog.value}
              autofocus
              onkeydown={(e) => e.key === 'Enter' && ok()} />
            {#if dlg.input.password}
              <button class="icon-btn eye" onclick={() => (showPw = !showPw)} aria-label={t('common.show')}><Icon name={showPw ? 'eye-off' : 'eye'} size={16} /></button>
            {/if}
          </div>
        </div>
      {/if}
      {#if dlg.checkbox}
        <div class="check" onclick={() => (ui.dialog.checked = !dlg.checked)} role="presentation">
          <Switch checked={dlg.checked} onchange={(v) => (ui.dialog.checked = v)} label={dlg.checkbox} />
          <span>{dlg.checkbox}</span>
        </div>
      {/if}
      {#snippet footer()}
        <button class="btn ghost" onclick={cancel}>{dlg.cancelLabel}</button>
        <button class="btn {dlg.danger ? 'danger' : 'primary'}" onclick={ok} disabled={!ready}>{dlg.confirmLabel}</button>
      {/snippet}
    </Modal>
  </div>
  {/key}
{/if}

<style>
  /* Una pregunta va por encima de lo que la hace: el asistente (200) o pasar los ajustes (250). */
  .layer { position: relative; z-index: 260; }
  .msg { margin: 0 0 4px; color: var(--text-2); line-height: 1.5; white-space: pre-line; }
  .field { margin-top: 12px; }
  .pw { position: relative; }
  .pw .input { padding-inline-end: 40px; }
  .eye { position: absolute; inset-inline-end: 3px; top: 3px; }
  .check { display: flex; align-items: center; gap: 12px; margin-top: 16px; cursor: pointer; color: var(--text-2); }
</style>
