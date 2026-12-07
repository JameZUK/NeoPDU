<script lang="ts">
  import { api, ApiError, type Me, type Method } from '../lib/api';
  import { session } from '../lib/session.svelte';
  import Wordmark from '../components/Wordmark.svelte';
  import { ui } from '../lib/ui.svelte';
  import { passkeysHere, usePasskey, webauthnError } from '../lib/webauthn';

  let username = $state(session.setupNeeded ? 'admin' : '');
  let password = $state('');
  let confirm = $state('');
  let error = $state('');
  let busy = $state(false);
  /** After a right password, when a second step is due. */
  let second = $state<{ ticket: string; methods: Method[] } | null>(null);
  let code = $state('');
  let useRecovery = $state(false);
  const canPasskey = passkeysHere();
  // Whether to offer a passkey sign-in (asked again here: it may have changed since the page loaded).
  $effect(() => {
    if (!session.setupNeeded) api.setupNeeded().then((s) => (session.passkeyLogin = s.passkey_login)).catch(() => {});
  });

  const message = (x: unknown) => (x instanceof ApiError ? x.message : 'Cannot reach the PDU.');

  function done(me: Me) {
    if (me.recovery_left != null) {
      ui.toast(me.recovery_left === 0
        ? 'You used your last recovery code: make new ones in My account.'
        : `You used a recovery code: ${me.recovery_left} left. You can make new ones in My account.`, me.recovery_left < 3 ? 'error' : 'info');
    }
    session.me = me;
    session.setupNeeded = false;
  }

  /** The second step has expired (5 minutes, or too many tries): back to the password. */
  function expired(x: unknown) {
    if (x instanceof ApiError && x.status === 410) {
      second = null; code = ''; password = '';
      error = 'That took too long, or too many tries: sign in again.';
      return true;
    }
    return false;
  }

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    error = '';
    if (session.setupNeeded && password !== confirm) { error = 'The passwords differ.'; return; }
    busy = true;
    try {
      if (session.setupNeeded) { done(await api.setup(username, password)); return; }
      const r = await api.login(username, password);
      if ('second_step' in r) {
        second = r.second_step;
        useRecovery = !r.second_step.methods.includes('totp') && !r.second_step.methods.includes('passkey');
        // Only a passkey: go straight to it.
        if (r.second_step.methods.includes('passkey') && !r.second_step.methods.includes('totp') && canPasskey) passkey();
      } else done(r);
    } catch (x) {
      error = message(x);
    } finally {
      busy = false;
    }
  }

  async function sendCode(e: SubmitEvent) {
    e.preventDefault();
    if (!second) return;
    error = '';
    busy = true;
    try { done(await api.loginCode(second.ticket, code)); }
    catch (x) { if (!expired(x)) { error = x instanceof ApiError && x.status === 401 ? (useRecovery ? 'That recovery code isn\'t right, or it was used.' : 'That code isn\'t right.') : message(x); code = ''; } }
    finally { busy = false; }
  }

  /** A passkey: the second step (with a ticket), or the whole sign-in. */
  async function passkey() {
    error = '';
    busy = true;
    try {
      const t = second?.ticket;
      const o = await api.passkeyOptions(t);
      done(await api.passkeyLogin(await usePasskey(o), t));
    } catch (x) {
      if (!expired(x)) error = x instanceof ApiError ? (x.status === 401 ? 'That passkey wasn\'t accepted.' : x.message) : webauthnError(x);
    } finally { busy = false; }
  }

  function back() { second = null; code = ''; password = ''; error = ''; }
</script>

<div class="center">
  {#if second}
    <form class="card" onsubmit={sendCode}>
      <div class="brand">
        <img src="/favicon.svg" alt="" width="36" height="36" />
        <div><h1>Two-step sign-in</h1><div class="muted">Signing in as {username}</div></div>
      </div>
      {#if second.methods.includes('passkey')}
        {#if canPasskey}
          <button type="button" class="primary" style="width:100%" disabled={busy} onclick={passkey}>Use a passkey</button>
        {:else}
          <p class="muted small-text">Your passkey works only with the PDU opened by its name over HTTPS.</p>
        {/if}
        {#if second.methods.includes('totp') || second.methods.includes('recovery')}<div class="or"><span>or</span></div>{/if}
      {/if}
      {#if second.methods.includes('totp') || second.methods.includes('recovery')}
        <div class="field">
          {#if useRecovery}
            <label for="code">Recovery code</label>
            <input id="code" autocomplete="off" spellcheck="false" placeholder="abcde-fghij" bind:value={code} required />
            <div class="help">Each one works once.</div>
          {:else}
            <label for="code">Code from your authenticator app</label>
            <!-- svelte-ignore a11y_autofocus -->
            <input id="code" inputmode="numeric" autocomplete="one-time-code" pattern="[0-9 ]*" maxlength="7" placeholder="123456" bind:value={code} required autofocus={!second.methods.includes('passkey')} />
          {/if}
        </div>
        {#if error}<p class="error">{error}</p>{/if}
        <button class={second.methods.includes('passkey') && canPasskey ? '' : 'primary'} style="width:100%" disabled={busy || !code.trim()}>Continue</button>
      {:else if error}<p class="error">{error}</p>{/if}
      <div class="row spread links">
        <button type="button" class="link" onclick={back}>Back</button>
        {#if second.methods.includes('recovery') && (second.methods.includes('totp') || second.methods.includes('passkey'))}
          <button type="button" class="link" onclick={() => { useRecovery = !useRecovery; code = ''; error = ''; }}>
            {useRecovery ? (second.methods.includes('totp') ? 'Use the app\'s code' : 'Back') : 'Use a recovery code'}
          </button>
        {/if}
      </div>
    </form>
  {:else}
    <form class="card" onsubmit={submit}>
      <div class="brand">
        <img src="/favicon.svg" alt="" width="36" height="36" />
        <div>
          <h1>{session.setupNeeded ? 'Welcome' : 'Sign in'}</h1>
          <div class="muted">{#if session.setupNeeded}Create the first administrator.{:else}<Wordmark /> power distribution unit{/if}</div>
        </div>
      </div>
      <div class="field">
        <label for="u">Username</label>
        <input id="u" autocomplete={session.setupNeeded ? 'username' : 'username webauthn'} bind:value={username} required />
      </div>
      <div class="field">
        <label for="p">Password</label>
        <input id="p" type="password" autocomplete={session.setupNeeded ? 'new-password' : 'current-password'} bind:value={password} required minlength={session.setupNeeded ? 8 : 1} />
      </div>
      {#if session.setupNeeded}
        <div class="field">
          <label for="c">Repeat password</label>
          <input id="c" type="password" autocomplete="new-password" bind:value={confirm} required />
        </div>
      {/if}
      {#if error}<p class="error">{error}</p>{/if}
      <button class="primary" style="width:100%" disabled={busy}>{session.setupNeeded ? 'Create and sign in' : 'Sign in'}</button>
      {#if !session.setupNeeded && session.passkeyLogin && canPasskey}
        <div class="or"><span>or</span></div>
        <button type="button" style="width:100%" disabled={busy} onclick={passkey}>Sign in with a passkey</button>
      {/if}
    </form>
  {/if}
</div>

<style>
  .center { min-height: 100vh; display: grid; place-items: center; padding: 16px; }
  form { width: min(380px, 100%); }
  .brand { display: flex; gap: 12px; align-items: center; margin-bottom: 20px; }
  .or { display: flex; align-items: center; gap: 10px; color: var(--muted); font-size: 0.85rem; margin: 14px 0; }
  .or::before, .or::after { content: ''; flex: 1; border-top: 1px solid var(--line); }
  .links { margin-top: 14px; }
  .link { background: none; border: none; padding: 0; color: var(--accent); font-size: 0.9rem; cursor: pointer; }
</style>
