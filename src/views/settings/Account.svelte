<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // La cuenta web de nebula-server y la clave de administración.
  import { t } from '../../lib/i18n.svelte.js';
  import { authPost, invoke } from '../../lib/transport.js';
  import { set } from '../../lib/settingsForm.js';
  import { ui, ask, toast } from '../../lib/state.svelte.js';
  import Icon from '../../components/Icon.svelte';
  import SettingRow from '../../components/SettingRow.svelte';
  import SettingSecret from '../../components/SettingSecret.svelte';

  const s = $derived(ui.settings);
  let account = $state({ user: '', current: '', next: '', again: '' });
  let showPw = $state(false);
  let adminKey = $state('');

  invoke('auth_admin_key')
    .then((k) => (adminKey = k))
    .catch(() => {});
  fetch('api/v1/auth', { credentials: 'same-origin' })
    .then((r) => r.json())
    .then((v) => (account.user = v.user ?? ''))
    .catch(() => {});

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
</script>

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
  <SettingSecret value={adminKey} onrenew={renewAdminKey} />
</SettingRow>
<SettingRow label={t('settings.confirmDelete')} checked={s.confirmDelete} onchange={set('confirmDelete')} />

<style>
  .pw { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; padding: 12px 18px; border-top: 1px solid var(--border); }
  .pw-title { width: 100%; font-size: 13.5px; font-weight: 600; }
  .pw .input { flex: 1 1 180px; min-width: 0; }
  .icon { width: 32px; padding: 0; justify-content: center; }
</style>
