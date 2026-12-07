<script lang="ts">
  import { api, ApiError, type Mfa, type PasskeyInfo } from '../../lib/api';
  import { err } from '../../lib/forms';
  import { ago, day } from '../../lib/format';
  import { sys } from '../../lib/system.svelte';
  import { ui } from '../../lib/ui.svelte';
  import { createPasskey, passkeysHere, webauthnError } from '../../lib/webauthn';

  let m = $state<Mfa | null>(null);
  /** Setting up an authenticator app: its key, waiting for a code. */
  let enrol = $state<{ secret: string; uri: string; code: string } | null>(null);
  /** New recovery codes, shown once. */
  let codes = $state<string[] | null>(null);
  let keyName = $state('');
  let busy = $state(false);

  const load = () => api.mfa().then((x) => (m = x)).catch(err);
  $effect(() => { load(); });

  let on = $derived(!!m && (m.status.totp !== null || m.status.passkeys.length > 0));
  /** The QR code (its library is loaded only for this). */
  let qr = $state('');
  const grouped = (s: string) => s.match(/.{1,4}/g)?.join(' ') ?? s;
  const wrongPw = (x: unknown) => x instanceof ApiError && x.status === 403;

  async function withPassword<T>(title: string, detail: string, f: (pw: string) => Promise<T>, danger = false): Promise<T | null> {
    for (;;) {
      const pw = await ui.askPassword(title, { detail, confirm: danger ? 'Remove' : 'Continue', danger });
      if (pw === null) return null;
      try { return await f(pw); }
      catch (x) { if (wrongPw(x)) { ui.toast('Password wrong', 'error'); continue; } throw x; }
    }
  }

  async function startApp() {
    try {
      const r = await withPassword('Set up an authenticator app', 'Your password first: this changes how you sign in.', api.totpBegin);
      if (r) {
        const { renderSVG } = await import('uqr');
        qr = renderSVG(r.uri, { pixelSize: 5, whiteColor: '#ffffff', blackColor: '#000000' });
        enrol = { ...r, code: '' };
      }
    } catch (x) { err(x); }
  }

  async function confirmApp(e: SubmitEvent) {
    e.preventDefault();
    if (!enrol) return;
    busy = true;
    try {
      const r = await api.totpConfirm(enrol.code);
      enrol = null;
      if (r.recovery_codes) codes = r.recovery_codes;
      ui.toast('Authenticator app added: it is asked for at each sign-in');
      await load();
    } catch (x) { err(x); } finally { busy = false; }
  }

  async function removeApp() {
    const last = m?.status.passkeys.length === 0;
    try {
      const r = await withPassword('Remove the authenticator app?', last
        ? 'It is your only second step: your password alone will sign you in, and your recovery codes stop working.'
        : 'Its codes stop working. Your passkeys still sign you in.', api.totpRemove, true);
      if (r !== null) { ui.toast('Authenticator app removed'); await load(); }
    } catch (x) { err(x); }
  }

  async function addPasskey(e: SubmitEvent) {
    e.preventDefault();
    try {
      const o = await withPassword('Add a passkey', 'Your password first. Then your browser asks which device or password manager keeps the passkey.', api.passkeyCreateOptions);
      if (!o) return;
      busy = true;
      let made;
      try { made = await createPasskey(o); } catch (x) { ui.toast(webauthnError(x), 'error'); return; }
      const r = await api.passkeyAdd(keyName.trim() || 'Passkey', made);
      keyName = '';
      if (r.recovery_codes) codes = r.recovery_codes;
      ui.toast(`Passkey "${r.passkey.name}" added`);
      await load();
    } catch (x) { err(x); } finally { busy = false; }
  }

  async function removePasskey(p: PasskeyInfo) {
    const last = m?.status.totp === null && m?.status.passkeys.length === 1;
    try {
      const r = await withPassword(`Remove the passkey "${p.name}"?`, last
        ? 'It is your only second step: your password alone will sign you in, and your recovery codes stop working.'
        : 'It can no longer sign you in. Remove it from the device or password manager too.', (pw) => api.passkeyRemove(p.id, pw), true);
      if (r !== null) { ui.toast('Passkey removed'); await load(); }
    } catch (x) { err(x); }
  }

  async function newCodes() {
    try {
      const r = await withPassword('Make new recovery codes?', 'The ones you have now stop working.', api.newRecoveryCodes);
      if (r?.recovery_codes) { codes = r.recovery_codes; await load(); }
    } catch (x) { err(x); }
  }

  const codesText = () => `Recovery codes for ${sys.hostname ?? 'the PDU'} (each works once)\n\n${codes!.join('\n')}\n`;
  async function copyCodes() {
    try { await navigator.clipboard.writeText(codesText()); ui.toast('Copied'); } catch { ui.toast('The browser would not copy: select them instead', 'error'); }
  }
  function downloadCodes() {
    const a = document.createElement('a');
    a.href = URL.createObjectURL(new Blob([codesText()], { type: 'text/plain' }));
    a.download = `${sys.hostname ?? 'pdu'}-recovery-codes.txt`;
    a.click();
    URL.revokeObjectURL(a.href);
  }
</script>

{#if m}
  <div class="card">
    <div class="row spread" style="align-items:flex-start">
      <div>
        <h2>Two-step sign-in</h2>
        <p class="lead" style="margin-top:4px">After your password, a second step: a code from an authenticator app, or a passkey. A stolen or guessed password is then no use on its own.</p>
      </div>
      <span class="pill" class:on>{on ? 'On' : 'Off'}</span>
    </div>

    {#if codes}
      <div class="banner warn codes-box">
        <div class="msg">
          <strong>Your recovery codes</strong>
          If you lose your authenticator app and passkeys, each of these signs you in once. Keep them somewhere safe, apart from your phone (a password manager, or printed). They aren't shown again.
          <ol class="codes mono">{#each codes as c}<li>{c}</li>{/each}</ol>
          <div class="row" style="gap:8px">
            <button class="small" onclick={copyCodes}>Copy</button>
            <button class="small" onclick={downloadCodes}>Download</button>
            <button class="small primary" onclick={() => (codes = null)}>I've saved them</button>
          </div>
        </div>
      </div>
    {/if}

    <h3>Authenticator app</h3>
    {#if m.status.totp !== null}
      <div class="row spread item">
        <div><strong>Set up</strong> <span class="muted small-text">since {day(m.status.totp)}</span></div>
        <button class="small ghost danger" onclick={removeApp}>Remove</button>
      </div>
    {:else if enrol}
      <form class="enrol" onsubmit={confirmApp}>
        <div class="qr" aria-label="QR code for the authenticator app">{@html qr}</div>
        <div>
          <ol class="steps">
            <li>In your authenticator app, add an account and scan this code.</li>
            <li>Or enter the key by hand (time-based, 6 digits, 30 s):<div class="mono secret">{grouped(enrol.secret)}</div></li>
            <li>Enter the code it shows, to check it works.</li>
          </ol>
          <div class="row" style="gap:8px;align-items:flex-end">
            <div class="field" style="margin:0">
              <label for="tc">Code</label>
              <!-- svelte-ignore a11y_autofocus -->
              <input id="tc" inputmode="numeric" autocomplete="one-time-code" maxlength="7" placeholder="123456" bind:value={enrol.code} required autofocus style="width:9em" />
            </div>
            <button class="primary" disabled={busy || !enrol.code.trim()}>Turn on</button>
            <button type="button" class="ghost" onclick={() => (enrol = null)}>Cancel</button>
          </div>
        </div>
      </form>
    {:else}
      <div class="row spread item">
        <span class="muted">Any app that makes time-based codes: Google or Microsoft Authenticator, Aegis, 2FAS, 1Password, Bitwarden, KeePassXC…</span>
        <button class="small" onclick={startApp}>Set up</button>
      </div>
    {/if}

    <h3>Passkeys</h3>
    {#each m.status.passkeys as p}
      <div class="row spread item">
        <div>
          <strong>{p.name}</strong>
          <div class="muted small-text">For {p.rp} · added {day(p.added)} · {p.used ? `last used ${ago(p.used)}` : 'not used yet'}</div>
        </div>
        <button class="small ghost danger" onclick={() => removePasskey(p)}>Remove</button>
      </div>
    {/each}
    {#if m.passkeys_why_not || !passkeysHere()}
      <p class="muted small-text">
        Passkeys can't be added from here: {m.passkeys_why_not ?? 'this browser has no passkey support on this page'}.
        They need the PDU opened by its name (like https://pdu.example.com) with a certificate your browser trusts (Settings, HTTPS certificate), and they work only at that name.
      </p>
    {:else}
      <form class="row item" style="gap:8px;align-items:flex-end" onsubmit={addPasskey}>
        <div class="field" style="margin:0;flex:1">
          <label for="pk">Name</label>
          <input id="pk" placeholder="Like: YubiKey, laptop, KeePassXC" maxlength="40" bind:value={keyName} />
        </div>
        <button disabled={busy}>Add a passkey</button>
      </form>
      <p class="muted small-text">
        Kept by this device (Windows Hello, Touch ID, an Android phone), a security key, or a password manager (KeePassXC, 1Password, Bitwarden).
        One that checks it's you (PIN or fingerprint) also signs you in without the password. Passkeys work only at {m.passkeys_here}.
      </p>
    {/if}

    {#if on}
      <h3>Recovery codes</h3>
      <div class="row spread item">
        <span class:warn-text={m.status.recovery_left < 3}>{m.status.recovery_left} of 10 left</span>
        <button class="small" onclick={newCodes}>Make new codes</button>
      </div>
    {/if}
  </div>
{/if}

<style>
  h3 { font-size: 0.95rem; margin: 20px 0 8px; }
  .item { padding: 8px 0; border-top: 1px solid var(--line); gap: 12px; }
  .enrol { display: flex; gap: 20px; flex-wrap: wrap; align-items: flex-start; padding: 8px 0; border-top: 1px solid var(--line); }
  .qr { background: #fff; padding: 10px; border-radius: 10px; line-height: 0; }
  .qr :global(svg) { width: 180px; height: 180px; }
  .steps { margin: 0 0 14px; padding-left: 20px; }
  .steps li { margin-bottom: 6px; }
  .secret { font-size: 0.95rem; letter-spacing: 0.04em; margin-top: 4px; user-select: all; }
  .codes-box { margin-bottom: 8px; }
  .codes { columns: 2; margin: 12px 0; padding-left: 24px; font-size: 1rem; user-select: all; }
  .warn-text { color: var(--warn); }
</style>
