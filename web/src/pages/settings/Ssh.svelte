<script lang="ts">
  import { api, type Ssh, type SshKey } from '../../lib/api';
  import { err } from '../../lib/forms';
  import { duration } from '../../lib/format';
  import { ui } from '../../lib/ui.svelte';
  import SerialConsole from './SerialConsole.svelte';

  let s = $state<Ssh | null>(null);
  let left = $state<number | null>(null);
  let key = $state('');
  let busy = $state(false);

  function take(x: Ssh) { s = x; left = x.until_left_s; }
  const load = () => api.ssh().then(take).catch(err);
  $effect(() => {
    load();
    const tick = setInterval(() => {
      if (left === null) return;
      left = Math.max(0, left - 1);
      if (left === 0) load();
    }, 1000);
    const poll = setInterval(load, 10_000);
    return () => { clearInterval(tick); clearInterval(poll); };
  });

  /** The server follows the setting within about two seconds: look again then. */
  const settle = () => setTimeout(load, 2500);

  async function set(enabled: boolean, minutes?: number) {
    if (!s) return;
    if (!enabled && s.sessions > 0 && !(await ui.confirm('Turn SSH off?', {
      detail: `This also ends ${s.sessions === 1 ? 'the open session' : `the ${s.sessions} open sessions`}.`, confirm: 'Turn off', danger: true,
    }))) return;
    busy = true;
    try {
      take(await api.setSsh(enabled, minutes));
      ui.toast(enabled ? (minutes ? `SSH on for ${duration(minutes * 60)}` : 'SSH on') : 'SSH off');
      settle();
    } catch (x) { err(x); } finally { busy = false; }
  }

  async function add(e: SubmitEvent) {
    e.preventDefault();
    busy = true;
    try {
      take(await api.addSshKey(key.trim()));
      key = '';
      ui.toast('Key added');
    } catch (x) { err(x); } finally { busy = false; }
  }

  async function remove(k: SshKey) {
    const last = s?.keys.length === 1;
    if (!(await ui.confirm(`Remove the key "${k.comment || k.kind}"?`, {
      detail: last ? 'It is the only key: nobody can log in over SSH without one.' : 'Whoever holds it can no longer log in over SSH. Open sessions carry on.',
      confirm: 'Remove', danger: true,
    }))) return;
    try { take(await api.removeSshKey(k.id)); ui.toast('Key removed'); } catch (x) { err(x); }
  }

  let shown = $derived.by(() => {
    if (!s) return { tone: '', text: '' };
    const want = s.on || s.rescue;
    if (want !== s.running) return { tone: 'warn', text: want ? 'Starting…' : 'Stopping…' };
    if (s.rescue && !s.on) return { tone: 'warn', text: 'On: pxd kept failing' };
    if (!s.on) return { tone: '', text: 'Off' };
    if (left !== null) return { tone: 'on', text: `On for ${duration(left)} more` };
    return { tone: 'on', text: 'On' };
  });
</script>

{#if s}
  <div class="stack">
    <div class="card">
      <div class="row spread" style="align-items:flex-start">
        <div>
          <h2>SSH server</h2>
          <p class="lead" style="margin-top:4px">
            A root shell on the PDU for maintenance and debugging, on port {s.port}. Keys only: there is no password login.
            You don't need it for anything the web UI does, so it can stay off and be turned on when it's wanted.
          </p>
        </div>
        <span class="status"><span class="dot {shown.tone}"></span>{shown.text}{#if s.running && s.sessions} · {s.sessions} open session{s.sessions === 1 ? '' : 's'}{/if}</span>
      </div>

      {#if s.rescue}
        <div class="banner warn" style="margin-bottom:14px">
          <div class="msg">
            <strong>On because pxd kept failing</strong>
            pxd exited several times in a row, so SSH runs whatever its setting, as a way in. It goes back to the setting once pxd has run steadily for two minutes.
          </div>
        </div>
      {/if}

      <div class="row" style="gap:14px">
        <div class="seg" role="radiogroup" aria-label="SSH server">
          <button type="button" role="radio" aria-checked={!s.enabled && left === null} class:active={!s.enabled && left === null} disabled={busy} onclick={() => set(false)}>Off</button>
          <button type="button" role="radio" aria-checked={s.enabled} class:active={s.enabled} disabled={busy} onclick={() => set(true)}>On</button>
        </div>
        {#if !s.enabled}
          {#if left === null}
            <button disabled={busy} onclick={() => set(true, 60)}>Turn on for an hour</button>
          {:else}
            <button disabled={busy} onclick={() => set(true, 60)}>Another hour from now</button>
            <button class="ghost" disabled={busy} onclick={() => set(false)}>Turn off now</button>
          {/if}
        {/if}
      </div>
      <p class="muted small-text" style="margin:12px 0 0">
        {#if s.enabled}
          On at every start.
        {:else if left !== null}
          Then off again, as set; a restart of the PDU turns it off too.
        {:else}
          Off at every start. "For an hour" turns it off again by itself, or at the next restart.
        {/if}
      </p>
    </div>

    <div class="card">
      <h2>Authorized keys</h2>
      <p class="lead">Whoever holds the private half of one of these keys can log in as root.</p>
      {#if !s.keys_saved && s.keys.length}
        <div class="banner info" style="margin-bottom:14px">
          <div class="msg">These keys are built into the firmware image. Adding or removing one saves the list on the PDU, and that list is used from then on.</div>
        </div>
      {/if}
      {#if s.keys.length}
        <table>
          <thead><tr><th>Key</th><th>Fingerprint</th><th></th></tr></thead>
          <tbody>
            {#each s.keys as k}
              <tr>
                <td><strong>{k.comment || '(no comment)'}</strong><div class="muted small-text">{k.kind}</div></td>
                <td class="mono small-text fp">{k.fingerprint || '—'}</td>
                <td class="actions-cell"><button class="small ghost danger" onclick={() => remove(k)}>Remove</button></td>
              </tr>
            {/each}
          </tbody>
        </table>
      {:else}
        <div class="empty">No keys yet: nobody can log in over SSH. Add yours below, then turn SSH on.</div>
      {/if}

      <div class="divider"></div>
      <form onsubmit={add}>
        <div class="field">
          <label for="sk">Add a key</label>
          <textarea id="sk" class="mono" rows="3" bind:value={key} placeholder="ssh-ed25519 AAAA… you@laptop" spellcheck="false" autocomplete="off" required></textarea>
          <div class="help">The public key: one line from a <span class="mono">.pub</span> file, such as <span class="mono">~/.ssh/id_ed25519.pub</span>. Ed25519, ECDSA, or RSA of 2048 bits or more.</div>
        </div>
        <div class="actions"><button class="primary" disabled={busy || !key.trim()}>Add key</button></div>
      </form>
    </div>

    <SerialConsole />
  </div>
{:else}
  <div class="card muted">Loading…</div>
{/if}

<style>
  .status { display: inline-flex; gap: 8px; align-items: center; font-size: 0.85rem; color: var(--muted); padding: 4px 10px; border: 1px solid var(--line); border-radius: 999px; white-space: nowrap; }
  .seg button { padding: 6px 18px; font-size: 0.9rem; }
  .fp { overflow-wrap: anywhere; }
  textarea {
    font: inherit; font-family: var(--mono); font-size: 0.85rem; color: var(--text); background: var(--panel-2);
    border: 1px solid var(--line-2); border-radius: 9px; padding: 8px 11px; width: 100%; resize: vertical;
  }
  textarea:focus { outline: 2px solid var(--accent); outline-offset: 1px; }
</style>
