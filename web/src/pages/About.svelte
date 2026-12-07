<script lang="ts">
  import { api, type System } from '../lib/api';
  import { duration, time } from '../lib/format';
  import { session } from '../lib/session.svelte';
  import { ui } from '../lib/ui.svelte';
  import { restart } from '../lib/restart.svelte';
  import { sys } from '../lib/system.svelte';
  import { live } from '../lib/live.svelte';
  import { err } from '../lib/forms';
  import AboutDialog from '../components/AboutDialog.svelte';

  let aboutOpen = $state(false);

  let s = $state<System | null>(null);
  $effect(() => {
    const load = () => api.system().then((x) => (s = x)).catch(() => {});
    load();
    const t = setInterval(load, 15_000);
    return () => clearInterval(t);
  });
  const hex = (n: number) => '0x' + n.toString(16).padStart(2, '0');
  /** Display text to digit cells: a '.' lights the previous digit's point instead of taking a cell. */
  function cells(text: string, n: number): { c: string; dp: boolean }[] {
    const out: { c: string; dp: boolean }[] = [];
    for (const ch of text) {
      if (ch === '.' && out.length && !out[out.length - 1].dp) out[out.length - 1].dp = true;
      else if (out.length < n) out.push({ c: ch, dp: false });
    }
    while (out.length < n) out.push({ c: ' ', dp: false });
    return out;
  }

  // The stream's copy is live; /system's is the fallback until the stream has sent one.
  let ctl = $derived(live.controller ?? s?.controller ?? null);
  let testing = $state(false);
  async function testBeeper() {
    testing = true;
    try {
      await api.beeper('test');
      ui.toast('Beeping for half a second');
    } catch (x) { err(x); } finally { setTimeout(() => (testing = false), 1000); }
  }
  const beeperText = (c: NonNullable<typeof ctl>) => {
    const b = c.beeper;
    if (b.error) return `Not working: ${b.error}`;
    if (b.on) return 'Sounding';
    if (b.alarms.some((a) => !a.silenced)) return 'Quiet: turned off in the settings';
    if (b.alarms.length) return 'Silenced until the alarms clear';
    return 'Quiet';
  };

  async function doRestart() {
    if (!(await ui.confirm(`Restart ${s?.hostname ?? 'the PDU'}?`, {
      detail: 'Its controller restarts: the web UI, MQTT and SSH are away for about 40 seconds. The outlets keep their state.'
        + (sys.trialLeft !== null ? ' The network settings on trial are undone.' : ''), confirm: 'Restart',
    }))) return;
    restart.run();
  }
</script>

<div class="stack">
  <div class="page-head">
    <h1>System</h1>
    <button class="about-btn" onclick={() => (aboutOpen = true)}>
      <img src="/favicon.svg" alt="" width="20" height="20" />About NeoPDU
    </button>
  </div>
  <AboutDialog bind:open={aboutOpen} />
  {#if s}
    <div class="card">
      <dl class="kv">
        <dt>Name</dt><dd>{s.hostname ?? '—'}</dd>
        <dt>Model</dt><dd>{s.model === '8x1' ? 'Raritan Dominion PX DPCR8A-16 (8 outlets)' : s.model}</dd>
        <dt>Firmware</dt><dd>NeoPDU {s.firmware}</dd>
        <dt>Running for</dt><dd>{duration(s.uptime_s)}</dd>
        <dt>Clock</dt><dd>{time(s.time)}</dd>
      </dl>
    </div>
    {#if s.display}
      <div class="card">
        <div class="row spread">
          <div>
            <h2>Front display</h2>
            <p class="muted" style="margin:4px 0 0">What the PDU's own display shows now.</p>
          </div>
          <div class="seg" aria-label={`Front display: ${s.display.channel} ${s.display.value}`}>
            {#each [cells(s.display.channel, 2), cells(s.display.value, 3)] as group, i}
              <span class="seg-group" class:gap={i === 1}>
                {#each group as d}<span class="seg-digit">{d.c}<span class="seg-dp" class:lit={d.dp}></span></span>{/each}
              </span>
            {/each}
          </div>
        </div>
      </div>
    {/if}
    {#if ctl}
      <div class="card">
        <div class="row spread">
          <div>
            <h2>Beeper and temperature</h2>
            <p class="muted" style="margin:4px 0 0">The beeper sounds while a relay board has no supply or the controller's temperature is at or beyond a limit (Settings, General).</p>
          </div>
          {#if session.operates}<button onclick={testBeeper} disabled={testing}>Test beeper</button>{/if}
        </div>
        <dl class="kv" style="margin-top:12px">
          <dt>Controller temperature</dt><dd>{ctl.temperature_c === null ? "Can't be read" : `${ctl.temperature_c.toFixed(1)} °C`}</dd>
          <dt>Beeper</dt><dd>{beeperText(ctl)}</dd>
          <dt>Alarms</dt>
          <dd>
            {#each ctl.beeper.alarms as a}<div>{a.message}{a.silenced ? ' (silenced)' : ''}</div>{:else}None{/each}
          </dd>
        </dl>
      </div>
    {/if}
    <div class="card">
      <h2 style="margin-bottom:6px">Relay boards</h2>
      <p class="lead">They switch and meter the outlets (0x20: outlets 1-5, 0x21: 6-8), on the internal RS-485 bus.</p>
      <table>
        <thead><tr><th>Address</th><th>Status</th><th>Hardware</th><th>Firmware</th><th>Errors</th></tr></thead>
        <tbody>
          {#each s.psocs as p}
            <tr>
              <td class="mono">{hex(p.addr)}</td>
              <td><span class="pill" class:on={p.ok} class:crit={!p.ok}>{p.ok ? 'OK' : 'No reply'}</span></td>
              <td class="mono">{hex(p.hw_version)}</td>
              <td class="mono">{hex(p.fw_version)}</td>
              <td class="num">{p.errors}</td>
            </tr>
          {/each}
        </tbody>
      </table>
      <p class="muted small-text" style="margin:12px 0 0">
        {s.polls.toLocaleString()} polls; {s.bus.exchanges.toLocaleString()} exchanges, {s.bus.no_reply} without a reply;
        {s.bus.writes} writes, {s.bus.writes_unacked} unconfirmed (each write is checked by reading it back).
      </p>
    </div>
    {#if session.admin}
      <div class="card">
        <div class="row spread">
          <div>
            <h2>Restart</h2>
            <p class="muted" style="margin:4px 0 0">The controller only: about 40 seconds without the web UI, MQTT and SSH. The outlets keep their state.</p>
          </div>
          <button onclick={doRestart}>Restart…</button>
        </div>
      </div>
    {/if}
  {:else}
    <div class="card muted">Loading…</div>
  {/if}
</div>

<style>
  .about-btn { display: inline-flex; align-items: center; gap: 8px; }
  .about-btn img { border-radius: 5px; }
  .seg {
    display: inline-flex; align-items: center; padding: 8px 14px; border-radius: 6px;
    background: #140707; box-shadow: inset 0 0 0 1px #2a1010;
  }
  .seg-group { display: inline-flex; }
  .seg-group.gap { margin-left: 18px; }
  .seg-digit {
    position: relative; width: 0.72em; text-align: center; color: #ff3b2f;
    font: 600 28px/1 ui-monospace, SFMono-Regular, Menlo, monospace; text-shadow: 0 0 6px rgba(255, 59, 47, 0.55);
  }
  .seg-dp {
    position: absolute; right: -0.1em; bottom: 0.1em; width: 0.15em; height: 0.15em; border-radius: 50%;
    background: #3a1512;
  }
  .seg-dp.lit { background: #ff3b2f; box-shadow: 0 0 6px rgba(255, 59, 47, 0.55); }
</style>
