<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // Pasar los ajustes a otro dispositivo, o traerlos.
  import { t } from '../../lib/i18n.svelte.js';
  import { isAndroid } from '../../lib/platform.js';
  import { ui } from '../../lib/state.svelte.js';
  import { scanCode, showPaste, showReceive, showSend } from '../../lib/transfer.svelte.js';
  import Icon from '../../components/Icon.svelte';
  import SettingRow from '../../components/SettingRow.svelte';
</script>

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
