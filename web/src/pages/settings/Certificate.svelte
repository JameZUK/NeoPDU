<script lang="ts">
  import { api, type CertInfo, type Tls } from '../../lib/api';
  import { err } from '../../lib/forms';
  import { time } from '../../lib/format';
  import { ui } from '../../lib/ui.svelte';

  let t = $state<Tls | null>(null);
  let cert = $state('');
  let key = $state('');
  let busy = $state(false);
  let warnings = $state<string[]>([]);

  const load = () => api.tls().then((x) => (t = x)).catch(err);
  $effect(() => { load(); });

  const daysLeft = (c: CertInfo) => Math.floor((c.not_after - Date.now() / 1000) / 86400);

  /** A dropped or chosen file goes into `which` (both parts may come in one file: split them). */
  async function fromFile(e: Event, which: 'cert' | 'key') {
    const f = (e.target as HTMLInputElement).files?.[0];
    if (!f) return;
    const text = await f.text();
    const keyPart = text.match(/-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----\s*/);
    const certPart = text.match(/-----BEGIN CERTIFICATE-----[\s\S]*-----END CERTIFICATE-----\s*/);
    if (keyPart) key = keyPart[0];
    if (certPart) cert = certPart[0];
    if (!keyPart && !certPart) ui.toast(`${f.name}: no PEM ${which === 'cert' ? 'certificate' : 'key'} in it`, 'error');
    (e.target as HTMLInputElement).value = '';
  }

  async function install(e: SubmitEvent) {
    e.preventDefault();
    busy = true;
    try {
      const r = await api.putTls(cert, key);
      warnings = r.warnings;
      cert = key = '';
      ui.toast('Certificate installed: new connections use it');
      await load();
    } catch (x) { err(x); } finally { busy = false; }
  }

  async function previous() {
    if (!t?.previous) return;
    if (!(await ui.confirm('Go back to the previous certificate?', {
      detail: `${t.previous.subject}, until ${time(t.previous.not_after)}. The one in use now becomes the previous one.`, confirm: 'Go back',
    }))) return;
    try { t = await api.tlsPrevious(); warnings = []; ui.toast('Previous certificate restored'); } catch (x) { err(x); }
  }

  async function selfSigned() {
    if (!(await ui.confirm('Make a new self-signed certificate?', {
      detail: `For ${t?.hostname}. Browsers will warn about it until you accept it again, and passkeys can't be used with it. The one in use now becomes the previous one.`,
      confirm: 'Make one', danger: true,
    }))) return;
    try { t = await api.tlsSelfSigned(); warnings = []; ui.toast('New self-signed certificate in use'); } catch (x) { err(x); }
  }

  const origin = location.origin;
</script>

{#if t}
  {@const c = t.current}
  <div class="stack">
    <div class="card">
      <div class="row spread" style="align-items:flex-start">
        <div>
          <h2>In use</h2>
          <p class="lead" style="margin-top:4px">What the PDU shows browsers and API clients. A new one is used for new connections at once, with no restart.</p>
        </div>
        <span class="pill" class:on={!c.self_signed && daysLeft(c) >= 30} class:warn={c.self_signed || daysLeft(c) < 30}>
          {c.self_signed ? 'Self-signed' : daysLeft(c) < 0 ? 'Expired' : `${daysLeft(c)} days left`}
        </span>
      </div>
      {#if !t.served}
        <div class="banner info" style="margin-bottom:14px"><div class="msg">This pxd serves plain HTTP (development): the certificate is kept but not used.</div></div>
      {/if}
      {#if t.notes.length}
        <div class="banner warn" style="margin-bottom:14px"><div class="msg"><strong>About this certificate</strong>{t.notes.map((n) => n[0].toUpperCase() + n.slice(1)).join('. ')}.</div></div>
      {/if}
      <dl class="kv">
        <dt>For</dt><dd class="mono">{c.names.join(', ') || c.subject}</dd>
        <dt>Issued by</dt><dd>{c.self_signed ? 'itself (self-signed)' : c.issuer}</dd>
        <dt>Valid</dt><dd>{time(c.not_before)} to {time(c.not_after)}</dd>
        <dt>Key</dt><dd>{c.key}{c.chain > 1 ? `, with ${c.chain - 1} intermediate${c.chain > 2 ? 's' : ''}` : ''}</dd>
        <dt>SHA-256</dt><dd class="mono small-text fp">{c.sha256}</dd>
      </dl>
      <div class="actions" style="margin-top:14px">
        {#if t.previous}<button onclick={previous}>Back to the previous one ({t.previous.self_signed ? 'self-signed' : t.previous.names[0] ?? t.previous.subject})</button>{/if}
        <button class="ghost" onclick={selfSigned}>New self-signed certificate</button>
      </div>
    </div>

    <form class="card" onsubmit={install}>
      <h2>Install a certificate</h2>
      <p class="lead">
        PEM: the certificate with its intermediates (a <span class="mono">fullchain.pem</span>), and its private key, unencrypted.
        ECDSA P-256 is best on this CPU; P-384 and RSA 2048-4096 work too. The key must match the certificate, and it must not have expired.
      </p>
      {#if warnings.length}
        <div class="banner warn" style="margin-bottom:14px"><div class="msg"><strong>Installed, but</strong>{warnings.map((n) => n[0].toUpperCase() + n.slice(1)).join('. ')}.</div></div>
      {/if}
      <div class="form-grid two">
        <div class="field">
          <label for="tc">Certificate chain</label>
          <textarea id="tc" class="mono" rows="7" bind:value={cert} placeholder="-----BEGIN CERTIFICATE-----" spellcheck="false" required></textarea>
          <div class="help"><label class="file">Choose a file<input type="file" accept=".pem,.crt,.cer,.txt" onchange={(e) => fromFile(e, 'cert')} /></label></div>
        </div>
        <div class="field">
          <label for="tk">Private key</label>
          <textarea id="tk" class="mono" rows="7" bind:value={key} placeholder="-----BEGIN PRIVATE KEY-----" spellcheck="false" autocomplete="off" required></textarea>
          <div class="help"><label class="file">Choose a file<input type="file" accept=".pem,.key,.txt" onchange={(e) => fromFile(e, 'key')} /></label> It's stored readable only by root, and never shown again.</div>
        </div>
      </div>
      <div class="actions"><button class="primary" disabled={busy || !cert.trim() || !key.trim()}>Install</button></div>
    </form>

    <div class="card">
      <h2>Renewing it automatically</h2>
      <p class="lead">
        Make an API token with the access "Install HTTPS certificates only" (Settings, API tokens), and have your ACME client
        (certbot, acme.sh, lego…) run this after each renewal, with the key and chain in one PEM body:
      </p>
      <pre class="mono small-text code">cat privkey.pem fullchain.pem | curl -fsS -X PUT --data-binary @- \
  -H "Authorization: Bearer $PXD_TOKEN" {origin}/api/v1/settings/tls</pre>
      <p class="muted small-text">The token can do nothing else: not read the outlets, not switch them, not change any setting. The answer lists the new certificate and any warnings; a refused one (wrong key, expired) leaves the current one in use.</p>
    </div>
  </div>
{:else}
  <div class="card muted">Loading…</div>
{/if}

<style>
  .fp { overflow-wrap: anywhere; }
  textarea {
    font: inherit; font-family: var(--mono); font-size: 0.8rem; color: var(--text); background: var(--panel-2);
    border: 1px solid var(--line-2); border-radius: 9px; padding: 8px 11px; width: 100%; resize: vertical;
  }
  textarea:focus { outline: 2px solid var(--accent); outline-offset: 1px; }
  .file { color: var(--accent); cursor: pointer; margin-right: 6px; }
  .file input { display: none; }
  .code { background: var(--panel-2); border: 1px solid var(--line); border-radius: 9px; padding: 10px 12px; overflow-x: auto; white-space: pre; margin: 0 0 10px; }
</style>
