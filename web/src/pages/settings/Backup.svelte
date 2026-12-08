<script lang="ts">
  // Backup and restore (POST /backup, POST /backup/restore): a file to keep, and a restore that shows what
  // it would change first.
  import { api, ApiError, type BackupPart, type RestorePreview } from '../../lib/api';
  import { err } from '../../lib/forms';
  import { time } from '../../lib/format';
  import { session } from '../../lib/session.svelte';
  import { ui } from '../../lib/ui.svelte';

  // ---- Backup
  let pass = $state('');
  let pass2 = $state('');
  let making = $state(false);
  let passProblem = $derived(
    pass && pass.length < 8 ? 'At least 8 characters' : pass && pass2 && pass !== pass2 ? 'The two don’t match' : '',
  );

  async function download(e: SubmitEvent) {
    e.preventDefault();
    if (passProblem || (pass && pass !== pass2)) return;
    making = true;
    try {
      const f = await api.backup(pass || undefined);
      const url = URL.createObjectURL(new Blob([f.text], { type: 'application/json' }));
      const a = Object.assign(document.createElement('a'), { href: url, download: f.name });
      document.body.append(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 10_000);
      ui.toast(pass ? 'Backup downloaded, with the accounts' : 'Backup downloaded');
      pass = pass2 = '';
    } catch (x) { err(x); } finally { making = false; }
  }

  // ---- Restore
  const label: Record<BackupPart, [string, string]> = {
    settings: ['Settings', 'Outlets, groups, power-on order and delays, sensors, alarms, Home Assistant (MQTT), syslog and email'],
    network: ['Network settings', 'Address, hostname, DNS, NTP. Tried after the next restart and kept only if you confirm them. Off by default: two PDUs on one address would clash'],
    ssh: ['SSH and console', 'SSH: whether it’s on, and the keys that may log in; the serial console’s setting (its password with the passphrase)'],
    accounts: ['Accounts', 'Users with their passwords and two-step sign-in, and API tokens. Everyone is signed out, you too'],
    certificate: ['HTTPS certificate', 'The certificate and its key'],
    passwords: ['Passwords', 'For the MQTT broker and the email server'],
  };
  let file = $state<{ name: string; json: unknown; sealed: boolean } | null>(null);
  let rpass = $state('');
  let preview = $state<RestorePreview | null>(null);
  let parts = $state<BackupPart[]>([]);
  let busy = $state(false);
  let problem = $state('');

  async function pick(e: Event) {
    const f = (e.currentTarget as HTMLInputElement).files?.[0];
    preview = null; problem = ''; rpass = ''; file = null;
    if (!f) return;
    if (f.size > 512 * 1024) { problem = 'That file is too large to be a NeoPDU backup.'; return; }
    try {
      const json = JSON.parse(await f.text());
      file = { name: f.name, json, sealed: !!json?.secrets };
      if (!file.sealed) await look();
    } catch { problem = 'That file isn’t JSON: not a NeoPDU backup.'; }
  }

  /** Ask what the file holds and would change (with these parts, or the default ones). */
  async function look(chosen?: BackupPart[]) {
    if (!file) return;
    busy = true; problem = '';
    try {
      preview = await api.restore({ backup: file.json, passphrase: rpass || undefined, parts: chosen, apply: false });
      parts = preview.parts;
    } catch (x) {
      problem = x instanceof ApiError ? x.message : 'The PDU didn’t answer';
      preview = null;
    } finally { busy = false; }
  }

  function toggle(p: BackupPart, on: boolean) {
    const next = on ? [...parts, p] : parts.filter((x) => x !== p);
    look(next);
  }

  async function restore() {
    if (!file || !preview) return;
    const out = parts.includes('accounts');
    if (!(await ui.confirm('Restore from this backup?', {
      detail: `${preview.changes.length} ${preview.changes.length === 1 ? 'change' : 'changes'}. No outlet is switched.`
        + (out ? ' Everyone is signed out: sign in again with an account from the backup.' : ''),
      confirm: 'Restore', danger: out,
    }))) return;
    busy = true;
    try {
      const r = await api.restore({ backup: file.json, passphrase: rpass || undefined, parts, apply: true });
      ui.toast('Restored');
      file = null; preview = null; rpass = '';
      if (r.signed_out) { session.me = null; await session.check(); }
    } catch (x) {
      problem = x instanceof ApiError ? x.message : 'The PDU didn’t answer';
    } finally { busy = false; }
  }
</script>

<div class="stack">
  <form class="card" onsubmit={download}>
    <h2>Download a backup</h2>
    <p class="lead">
      Every setting in one file, to keep somewhere safe or to set up another NeoPDU the same way: outlets, groups, sensors,
      alarms, Home Assistant, network and SSH. History, energy totals and which outlets are on aren’t in it.
    </p>
    <p class="lead">
      With a passphrase, the file also holds the accounts (users, their passwords and two-step sign-in, API tokens), the HTTPS
      certificate with its key and the MQTT and email passwords, encrypted with it. Nothing can open them without the passphrase: keep it
      with the file’s location, not in it.
    </p>
    <div class="form-grid two">
      <div class="field">
        <label for="bp">Passphrase (optional)</label>
        <input id="bp" type="password" autocomplete="new-password" bind:value={pass} placeholder="Settings only" />
      </div>
      <div class="field">
        <label for="bp2">The passphrase again</label>
        <input id="bp2" type="password" autocomplete="new-password" bind:value={pass2} disabled={!pass} />
        {#if passProblem}<div class="help error-text">{passProblem}</div>{/if}
      </div>
    </div>
    <div class="actions">
      <button class="primary" disabled={making || !!passProblem || (!!pass && pass !== pass2)}>
        {making ? (pass ? 'Encrypting…' : 'Making…') : pass ? 'Download, with the accounts' : 'Download the settings'}
      </button>
    </div>
  </form>

  <div class="card">
    <h2>Restore</h2>
    <p class="lead">
      From a NeoPDU backup. You choose what’s restored and see every change before anything is applied. No outlet is switched.
    </p>
    <div class="field"><label for="rf">Backup file</label><input id="rf" type="file" accept=".json,application/json" onchange={pick} /></div>
    {#if file?.sealed}
      <form class="form-grid two" style="margin-top:12px" onsubmit={(e) => { e.preventDefault(); look(); }}>
        <div class="field">
          <label for="rp">Its passphrase</label>
          <input id="rp" type="password" autocomplete="off" bind:value={rpass} placeholder="Leave empty for the settings only" />
          <div class="help">The accounts, certificate and passwords in this file are encrypted.</div>
        </div>
        <div class="field" style="align-self:end"><button disabled={busy}>{busy ? 'Opening…' : 'Open'}</button></div>
      </form>
    {/if}
    {#if problem}<p class="error" role="alert">{problem}</p>{/if}
  </div>

  {#if preview && file}
    {@const p = preview}
    <div class="card">
      <h2 style="margin-bottom:4px">Backup of {p.backup.hostname}</h2>
      <p class="muted sub">Made {time(p.backup.created)} by NeoPDU {p.backup.firmware}{p.backup.sealed ? ' · with encrypted accounts' : ''}</p>
      <fieldset>
        <legend>Restore</legend>
        {#each Object.keys(label) as k (k)}
          {@const part = k as BackupPart}
          {@const has = p.available.includes(part)}
          <label class="check part" class:off={!has}>
            <input type="checkbox" checked={parts.includes(part)} disabled={!has || busy} onchange={(e) => toggle(part, e.currentTarget.checked)} />
            <span><strong>{label[part][0]}</strong>{#if label[part][1]}<span class="muted">{' '}· {label[part][1]}</span>{/if}
              {#if !has}<span class="muted">{' '}· {p.backup.sealed && !rpass ? 'needs the passphrase' : 'not in this file'}</span>{/if}</span>
          </label>
        {/each}
      </fieldset>
      {#each p.warnings as w}<p class="warn-text" style="margin:8px 0 0">{w}</p>{/each}
      <h3 style="margin:16px 0 6px">{p.changes.length ? `${p.changes.length} ${p.changes.length === 1 ? 'change' : 'changes'}` : 'Nothing to change: this PDU already matches'}</h3>
      {#if p.changes.length}<ul class="changes">{#each p.changes as c}<li class="mono">{c}</li>{/each}</ul>{/if}
      <div class="actions">
        <button class="primary" class:danger={parts.includes('accounts')} disabled={busy || !parts.length || !p.changes.length} onclick={restore}>Restore</button>
        <button class="ghost" onclick={() => { preview = null; file = null; }}>Cancel</button>
      </div>
    </div>
  {/if}
</div>

<style>
  .sub { margin: 0 0 12px; font-size: 0.88rem; }
  .part { display: flex; gap: 8px; align-items: flex-start; margin: 8px 0; line-height: 1.4; }
  .part input { margin-top: 3px; }
  .part.off { opacity: 0.6; }
  .changes { margin: 0 0 16px; padding-left: 20px; max-height: 360px; overflow: auto; font-size: 0.84rem; }
  .changes li { margin: 3px 0; overflow-wrap: anywhere; }
  input[type='file'] { padding: 6px; }
  .error-text { color: var(--crit); }
  .warn-text { color: var(--warn); }
</style>
