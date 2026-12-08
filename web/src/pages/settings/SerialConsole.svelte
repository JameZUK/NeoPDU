<script lang="ts">
  import { api, type ConsoleMode, type SerialConsole } from '../../lib/api';
  import { err } from '../../lib/forms';
  import { ui } from '../../lib/ui.svelte';

  let c = $state<SerialConsole | null>(null);
  let busy = $state(false);
  /** Password chosen while none is set: the form below asks for one first. */
  let wantPassword = $state(false);
  let pw = $state({ next: '', again: '' });

  const load = () => api.serialConsole().then((x) => (c = x)).catch(err);
  $effect(() => {
    load();
    const poll = setInterval(load, 15_000);
    return () => clearInterval(poll);
  });

  const said: Record<ConsoleMode, string> = {
    off: 'Serial console off',
    password: 'Serial console on, with its password',
    open: 'Serial console open',
  };

  async function choose(mode: ConsoleMode) {
    if (!c || mode === c.mode) return;
    if (mode === 'password' && !c.password_set) { wantPassword = true; return; }
    if (mode === 'open' && !(await ui.confirm('Open the serial console?', {
      detail: 'Anyone who plugs a console cable into the front port gets a root shell, without a password.',
      confirm: 'Open it', danger: true,
    }))) return;
    busy = true;
    try { c = await api.setSerialConsole(mode); wantPassword = false; ui.toast(said[mode]); } catch (x) { err(x); } finally { busy = false; }
  }

  async function setPassword(e: SubmitEvent) {
    e.preventDefault();
    if (!c) return;
    if (pw.next !== pw.again) { ui.toast('The passwords differ', 'error'); return; }
    const mode: ConsoleMode = wantPassword ? 'password' : c.mode;
    busy = true;
    try {
      c = await api.setSerialConsole(mode, pw.next);
      pw = { next: '', again: '' };
      ui.toast(wantPassword ? said.password : 'Console password changed');
      wantPassword = false;
    } catch (x) { err(x); } finally { busy = false; }
  }

  async function forget() {
    if (!(await ui.confirm('Remove the console password?', {
      detail: 'If NeoPDU then fails to start, the console opens without a password.', confirm: 'Remove', danger: true,
    }))) return;
    try { c = await api.forgetConsolePassword(); ui.toast('Console password removed'); } catch (x) { err(x); }
  }

  let shown = $derived.by(() => {
    if (!c) return { tone: '', text: '' };
    if (c.way_back) return { tone: 'warn', text: c.password_set ? 'On: pxd kept failing' : 'Open: pxd kept failing' };
    if (c.mode === 'off') return { tone: '', text: 'Off' };
    if (c.mode === 'open') return { tone: 'warn', text: 'Open' };
    return { tone: 'on', text: 'On, with a password' };
  });
</script>

{#if c}
  <div class="card">
    <div class="row spread" style="align-items:flex-start">
      <div>
        <h2>Serial console</h2>
        <p class="lead" style="margin-top:4px">
          A root shell on the front panel's RJ-45 serial port (115200 baud, 8N1), for when the network can't reach the PDU.
          Whatever the setting, it's the way back when NeoPDU fails to start: it asks for the console password if one is set,
          and opens without one if none is.
        </p>
      </div>
      <span class="status"><span class="dot {shown.tone}"></span>{shown.text}</span>
    </div>

    {#if c.error}
      <div class="banner warn" style="margin-bottom:14px">
        <div class="msg"><strong>The setting can't be read</strong> {c.error}. The console treats that as a failed start. Choose a setting to replace it.</div>
      </div>
    {/if}
    {#if c.way_back}
      <div class="banner warn" style="margin-bottom:14px">
        <div class="msg">
          <strong>On as the way back</strong>
          pxd exited several times in a row, so the console is on whatever its setting{c.password_set ? ', asking its password' : ', without a password'}.
          It goes back to the setting once pxd has run steadily for two minutes.
        </div>
      </div>
    {/if}

    <div class="seg" role="radiogroup" aria-label="Serial console">
      {#each [['off', 'Off'], ['password', 'Password'], ['open', 'Open']] as [m, label]}
        {@const active = wantPassword ? m === 'password' : c.mode === m}
        <button type="button" role="radio" aria-checked={active} class:active disabled={busy} onclick={() => choose(m as ConsoleMode)}>{label}</button>
      {/each}
    </div>
    <p class="muted small-text" style="margin:12px 0 0">
      {#if wantPassword}
        Set the console password below to turn it on.
      {:else if c.mode === 'off'}
        Nothing but the kernel's messages, unless NeoPDU fails to start.
      {:else if c.mode === 'password'}
        Press Enter at the console, then give the console password. Three wrong ones in a row wait 30 s.
      {:else}
        Anyone who plugs in gets a root shell. Use it on a bench, not in a shared rack.
      {/if}
      Each shell opened and each wrong password goes into the event log.
    </p>

    <div class="divider"></div>
    <form onsubmit={setPassword}>
      <h3>Console password {#if c.password_set}<span class="muted small-text">· set</span>{/if}</h3>
      <p class="muted small-text" style="margin:4px 0 12px">
        {#if c.password_set}
          It stays when the setting changes, so it also guards the way back when the console is off.
        {:else}
          None set. Without one, the console opens without a password when NeoPDU fails to start.
        {/if}
      </p>
      <div class="field"><label for="cpn">{c.password_set ? 'New console password' : 'Console password'}</label><input id="cpn" type="password" autocomplete="new-password" minlength="8" maxlength="128" bind:value={pw.next} required /><div class="help">At least 8 characters. It's only for the console, not an account.</div></div>
      <div class="field"><label for="cpa">Again</label><input id="cpa" type="password" autocomplete="new-password" bind:value={pw.again} required /></div>
      <div class="actions">
        <button class="primary" disabled={busy || !pw.next}>{c.password_set ? 'Change password' : wantPassword ? 'Set password and turn on' : 'Set password'}</button>
        {#if wantPassword}<button type="button" class="ghost" onclick={() => (wantPassword = false)}>Cancel</button>{/if}
        {#if c.password_set}<button type="button" class="ghost danger" disabled={busy || c.mode === 'password'} title={c.mode === 'password' ? 'The console asks for it: choose Off or Open first' : ''} onclick={forget}>Remove password</button>{/if}
      </div>
    </form>
  </div>
{/if}

<style>
  .status { display: inline-flex; gap: 8px; align-items: center; font-size: 0.85rem; color: var(--muted); padding: 4px 10px; border: 1px solid var(--line); border-radius: 999px; white-space: nowrap; }
  .seg button { padding: 6px 18px; font-size: 0.9rem; }
  h3 { margin: 0; font-size: 1rem; }
</style>
