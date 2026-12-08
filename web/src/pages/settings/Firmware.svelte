<script lang="ts">
  // Firmware (GET /firmware and friends): the versions, an update run on trial from RAM, then kept (written to
  // the flash) or undone. pxd restarts for a new version (a system update's: the PDU, into its kernel): the page
  // waits for it and reloads with its web UI.
  import { api, ApiError, type Build, type Firmware } from '../../lib/api';
  import { err } from '../../lib/forms';
  import { time, mmss } from '../../lib/format';
  import { sys } from '../../lib/system.svelte';
  import { ui } from '../../lib/ui.svelte';

  let fw = $state<Firmware | null>(null);
  let loadError = $state('');
  let busy = $state(false);
  let problem = $state('');
  let warnings = $state<string[]>([]);
  let trust = $state(false);
  let left = $state<number | null>(null);
  /** Waiting for pxd to come back after a restart (the build it was running before; system: the PDU restarts). */
  let waiting = $state<{ from: string; since: number; system: boolean } | null>(null);
  let input = $state<HTMLInputElement | null>(null);

  const label = (b: Build | null | undefined) => (b ? `${b.version}${b.commit ? ` (${b.commit})` : ''}` : 'unknown');
  const built = (b: Build) => (b.built ? `dated ${time(b.built)}` : 'date unknown') + (b.modified ? ' · a test build (changes not committed)' : '');
  const key = (b: Build) => `${b.version}/${b.commit}/${b.built}/${b.modified}`;
  const from = { trial: 'RAM, on trial', update: 'the update kept in the flash', system_image: 'the system image' };

  async function load() {
    try {
      fw = await api.firmware();
      left = fw.trial?.left_s ?? null;
      sys.firmwareLeft = left; // the banner on other pages
      loadError = '';
    } catch (x) {
      loadError = x instanceof ApiError ? x.message : 'The PDU didn’t answer';
    }
  }

  $effect(() => {
    load();
    const tick = setInterval(() => {
      if (left !== null) left = Math.max(0, left - 1);
    }, 1000);
    // While something happens in the background: writing to the flash, a trial counting down.
    const poll = setInterval(() => {
      if (!waiting && (fw?.phase === 'keeping' || fw?.trial)) load();
    }, 3000);
    return () => { clearInterval(tick); clearInterval(poll); };
  });

  /** pxd is restarting: wait for it to answer with another version (or the same one from elsewhere), then reload
   * the page so the web UI that came with it is the one shown. */
  async function awaitRestart(before: Firmware, system = false) {
    waiting = { from: key(before.running) + before.running_from, since: Date.now(), system };
    await new Promise((r) => setTimeout(r, 3000));
    while (waiting) {
      try {
        const now = await api.firmware();
        if (key(now.running) + now.running_from !== waiting.from && now.phase !== 'restarting') {
          location.reload();
          return;
        }
      } catch { /* restarting */ }
      if (Date.now() - waiting.since > (waiting.system ? 240_000 : 120_000)) {
        waiting = null;
        problem = 'NeoPDU hasn’t come back. If it doesn’t answer soon, restart the PDU: the version before comes back.';
        await load();
        return;
      }
      await new Promise((r) => setTimeout(r, 2000));
    }
  }

  async function pick(e: Event) {
    const f = (e.currentTarget as HTMLInputElement).files?.[0];
    problem = ''; warnings = []; trust = false;
    if (!f) return;
    if (f.size > 7 * 1024 * 1024) { problem = 'That file is too large to be a NeoPDU update.'; return; }
    busy = true;
    try {
      const r = await api.uploadFirmware(f);
      warnings = r.warnings ?? [];
      fw = r;
    } catch (x) {
      problem = x instanceof ApiError ? `Refused: ${x.message}.` : 'The PDU didn’t answer';
    } finally {
      busy = false;
      if (input) input.value = '';
    }
  }

  async function drop() {
    try { fw = await api.discardFirmware(); warnings = []; } catch (x) { err(x); }
  }

  async function install() {
    if (!fw?.staged) return;
    const s = fw.staged;
    const system = !!s.kernel;
    if (!(await ui.confirm(`Run NeoPDU ${label(s.build)} on trial${system ? ', with its kernel' : ''}?`, {
      detail: system
        ? 'The PDU restarts into its kernel, from RAM: the web UI and API are away for about a minute, and no outlet is switched. '
          + 'Keep it within 10 minutes, or the PDU restarts into the version before by itself.'
        : 'NeoPDU restarts into it: the web UI and API are away for about 15 seconds, and no outlet is switched. '
          + 'Keep it within 10 minutes, or the version before comes back by itself.',
      confirm: 'Install and restart',
    }))) return;
    busy = true; problem = '';
    try {
      const before = fw;
      await api.installFirmware(!s.signed);
      warnings = [];
      await awaitRestart(before, system);
    } catch (x) {
      problem = x instanceof ApiError ? x.message : 'The PDU didn’t answer';
    } finally { busy = false; }
  }

  async function keep() {
    busy = true; problem = '';
    try {
      fw = await api.keepFirmware();
      ui.toast('Writing it to the flash');
    } catch (x) {
      problem = x instanceof ApiError ? x.message : 'The PDU didn’t answer';
    } finally { busy = false; }
  }

  async function revert() {
    if (!fw) return;
    const trial = fw.running_from === 'trial';
    const running = fw.running_from === 'update';
    const system = !!fw.trial?.system;
    if (!(await ui.confirm(trial ? 'Undo this version now?' : 'Remove the update from the flash?', {
      detail: trial
        ? (system
          ? 'The PDU restarts into the version before, its kernel too (about a minute). No outlet is switched.'
          : `NeoPDU restarts into the version before (${label(fw.update?.build ?? fw.system_image)}). No outlet is switched.`)
        : `Back to the system image’s version, ${label(fw.system_image)}.` + (running ? ' NeoPDU restarts into it; no outlet is switched.' : ''),
      confirm: trial ? 'Undo' : 'Remove', danger: !trial,
    }))) return;
    busy = true; problem = '';
    try {
      const before = fw;
      const r = await api.revertFirmware();
      if (r.restarting) await awaitRestart(before, system);
      else { fw = r; ui.toast('Update removed'); sys.refresh(); }
    } catch (x) {
      problem = x instanceof ApiError ? x.message : 'The PDU didn’t answer';
    } finally { busy = false; }
  }
</script>

{#if waiting}
  <div class="card">
    <h2>Restarting…</h2>
    <p class="lead">
      {waiting.system ? 'The PDU is restarting, into another kernel too.' : 'NeoPDU is restarting into another version.'}
      This page reloads when it answers (about {waiting.system ? 'a minute' : '15 seconds'}). No outlet is switched.
    </p>
  </div>
{:else if loadError && !fw}
  <p class="error" role="alert">{loadError}</p>
{:else if fw}
  {@const f = fw}
  <div class="stack">
    {#if f.trial}
      <div class="card trialcard">
        <h2>NeoPDU {label(f.trial.build)} is on trial{f.trial.system ? ', with its kernel' : ''}</h2>
        {#if f.phase === 'keeping'}
          <p class="lead">
            {f.trial.system ? 'Writing its program, then its kernel, to the flash… (under a minute).' : 'Writing it to the flash… (about half a minute).'}
            Nothing restarts.
          </p>
        {:else}
          {#if f.trial.system}
            <p class="lead">
              Installed {time(f.trial.at)} by {f.trial.by}. It runs from RAM, its kernel too: keep it within <strong>{mmss(left ?? 0)}</strong> and it’s
              written to the flash, to start from then on. Otherwise, or after a power cut, the PDU restarts into the version before by itself, as it was.
            </p>
          {:else}
            <p class="lead">
              Installed {time(f.trial.at)} by {f.trial.by}. It runs from RAM: keep it within <strong>{mmss(left ?? 0)}</strong> and it’s written
              to the flash, to start from then on. Otherwise, or after a power cut, the version before comes back by itself, as it was.
            </p>
          {/if}
          <div class="actions">
            <button class="primary" disabled={busy} onclick={keep}>Keep it</button>
            <button class="ghost" disabled={busy} onclick={revert}>Undo now</button>
          </div>
        {/if}
      </div>
    {/if}
    {#if f.phase === 'failed' && f.error}<p class="error" role="alert">{f.error}</p>{/if}
    {#if f.undone}
      <div class="banner warn">
        <div class="msg"><strong>NeoPDU {label(f.undone.build)} was undone</strong>{time(f.undone.at)}: {f.undone.why ?? 'it wasn’t kept'}.</div>
      </div>
    {/if}

    <div class="card">
      <h2>Versions</h2>
      <dl class="kv">
        <dt>Running</dt>
        <dd>NeoPDU {label(f.running)} <span class="muted">· {built(f.running)} · from {from[f.running_from]}</span></dd>
        <dt>System image</dt>
        <dd>{#if f.system_image}NeoPDU {label(f.system_image)} <span class="muted">· {built(f.system_image)}</span>{:else}<span class="muted">unknown</span>{/if}</dd>
        <dt>Update in the flash</dt>
        <dd>
          {#if f.update}
            NeoPDU {label(f.update.build)}
            <span class="muted">{f.update.at ? `· kept ${time(f.update.at)}${f.update.by ? ` by ${f.update.by}` : ''}` : ''}{f.update.disabled ? ' · disabled (the system image’s version runs)' : ''}</span>
          {:else}
            <span class="muted">none: the system image’s version starts</span>
          {/if}
        </dd>
        {#if f.kernel || f.kernel_build}
          <dt>Kernel</dt>
          <dd>
            {f.kernel ? `Linux ${f.kernel}` : ''}{#if f.kernel_build}<span class="muted"> · built {f.kernel_build}</span>{/if}
            {#if f.system_kernel && f.system_kernel !== f.kernel_build}<div class="muted">On the flash: built {f.system_kernel}</div>{/if}
          </dd>
        {/if}
        {#if f.free_kib !== null}<dt>Free on the flash</dt><dd>{(f.free_kib / 1024).toFixed(1)} MB</dd>{/if}
        <dt>Signing keys</dt>
        <dd>{#if f.trusted_keys.length}<span class="mono small-text">{f.trusted_keys.join(', ')}</span>{:else}<span class="muted">none built in: every update is unsigned here</span>{/if}</dd>
      </dl>
      {#if f.update && f.running_from !== 'trial'}
        <div class="actions">
          <button class="danger" disabled={busy} onclick={revert}>Remove the update</button>
        </div>
      {/if}
    </div>

    <div class="card">
      <h2>Install an update</h2>
      <p class="lead">
        A NeoPDU update file (<span class="mono">.npu</span>) carries pxd and the web UI, and a system update
        (<span class="mono">…-system.npu</span>) the kernel too. It runs on trial first, from RAM: you keep it once you’ve seen it working,
        or the version before comes back by itself. Nothing is switched, and the settings stay as they are.
      </p>
      {#if !f.possible}
        <p class="muted">Not here: this pxd doesn’t run from NeoPDU’s own flash.</p>
      {:else if f.trial}
        <p class="muted">Keep or undo the version on trial first.</p>
      {:else}
        <div class="field">
          <label for="npu">Update file</label>
          <input id="npu" type="file" accept=".npu,application/octet-stream" bind:this={input} onchange={pick} disabled={busy} />
          {#if busy && !f.staged}<div class="help">Checking it…</div>{/if}
        </div>
      {/if}
      {#if problem}<p class="error" role="alert">{problem}</p>{/if}
    </div>

    {#if f.staged && !f.trial}
      {@const s = f.staged}
      <div class="card">
        <h2 style="margin-bottom:4px">NeoPDU {label(s.build)}</h2>
        <p class="muted sub">{built(s.build)} · {s.files} files, {(s.size / 1024 / 1024).toFixed(2)} MB · uploaded {time(s.uploaded)} by {s.by}</p>
        <dl class="kv">
          <dt>Contents</dt>
          <dd>{#if s.kernel}The kernel <span class="muted">(built {s.kernel})</span>, pxd and the web UI: a system update{:else}pxd and the web UI{/if}</dd>
          <dt>Signature</dt>
          <dd>{s.signed ? `signed by a trusted key (${s.signed})` : s.unknown_signer ? 'signed by a key this NeoPDU doesn’t trust' : 'not signed'}</dd>
        </dl>
        {#each warnings as w}<p class="warn-text" style="margin:8px 0 0">{w[0].toUpperCase() + w.slice(1)}.</p>{/each}
        {#if !s.signed}
          <label class="check" style="margin-top:12px">
            <input type="checkbox" bind:checked={trust} />
            <span>I built this update, or I trust where it came from</span>
          </label>
        {/if}
        <div class="actions">
          <button class="primary" disabled={busy || (!s.signed && !trust)} onclick={install}>Install and restart</button>
          <button class="ghost" disabled={busy} onclick={drop}>Drop it</button>
        </div>
      </div>
    {/if}
  </div>
{/if}

<style>
  .sub { margin: 0 0 12px; font-size: 0.88rem; }
  .trialcard { border-color: var(--warn); }
  .warn-text { color: var(--warn); }
  input[type='file'] { padding: 6px; }
</style>
