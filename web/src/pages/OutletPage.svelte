<script lang="ts">
  import { api, ApiError, type LogEntry, type OutletConfig, type OutletStats, type Startup } from '../lib/api';
  import { live } from '../lib/live.svelte';
  import { session } from '../lib/session.svelte';
  import { ui } from '../lib/ui.svelte';
  import { identifyOutlet, IDENTIFY_S, switchOutlet } from '../lib/actions';
  import { amps, watts, volts, energy, pf, split, ago, clock, day } from '../lib/format';
  import { nav } from '../lib/router.svelte';
  import Chart from '../components/Chart.svelte';
  import CriticalMark from '../components/CriticalMark.svelte';
  import RangeStats from '../components/RangeStats.svelte';
  import TrendCard from '../components/TrendCard.svelte';

  let { n }: { n: number } = $props();
  let o = $derived(live.outlets.find((x) => x.n === n));
  let can = $derived(session.canSwitch(n));
  let events = $state<LogEntry[]>([]);
  let cfg = $state<OutletConfig | null>(null);
  type Form = { name: string; startup: string; cycle: string; warn: string; crit: string; critical: boolean };
  let form = $state<Form>({ name: '', startup: 'default', cycle: '', warn: '', crit: '', critical: false });
  // A critical outlet always comes on at power-up.
  $effect(() => { if (form.critical && form.startup === 'off') form.startup = 'on'; });
  let loaded = $state<Form | null>(null);
  let dirty = $derived(loaded !== null && JSON.stringify(form) !== JSON.stringify(loaded));
  let saving = $state(false);
  /** Advanced settings: open when the page loads if the outlet is critical; then as the user leaves it. */
  let advanced = $state(false);
  const ranges = [
    { label: '1 h', res: '1m' as const, hours: 1 }, { label: '24 h', res: '1m' as const, hours: 24 },
    { label: '7 d', res: '15m' as const, hours: 168 }, { label: '30 d', res: '15m' as const, hours: 720 },
  ];
  let range = $state(1);
  let field = $state<'power' | 'current'>('power');
  let hist = $state<number[][]>([]);
  let stats = $state<OutletStats | null>(null);
  $effect(() => {
    const r = ranges[range];
    const load = () => {
      api.history(n, r.res, r.hours).then((h) => (hist = h.points)).catch(() => {});
      api.outletStats(n, r.hours).then((s) => (stats = s)).catch(() => {});
    };
    load();
    // 15-minute ranges only change every 15 minutes.
    const t = setInterval(load, r.res === '15m' ? 900_000 : 60_000);
    return () => clearInterval(t);
  });

  const toForm = (c: OutletConfig): Form => ({
    name: c.name, startup: c.startup ?? 'default', cycle: c.cycle_delay_s?.toString() ?? '',
    warn: c.current_warn_a?.toString() ?? '', crit: c.current_crit_a?.toString() ?? '', critical: c.critical,
  });
  $effect(() => {
    void n;
    api.events(0, n).then((all) => (events = all.reverse())).catch(() => {});
    if (session.admin) {
      api.settings().then((c) => {
        cfg = c.outlets[n - 1] ?? null;
        if (cfg) { form = toForm(cfg); loaded = toForm(cfg); advanced = cfg.critical; }
      }).catch(() => {});
    }
  });
  $effect(() => live.onLog((e) => { if (e.outlet === n) events = [e, ...events]; }));

  const num = (s: string) => (String(s).trim() === '' ? null : Number(s));
  async function save(e: SubmitEvent) {
    e.preventDefault();
    saving = true;
    try {
      cfg = await api.patchOutlet(n, {
        name: form.name, startup: form.startup === 'default' ? null : (form.startup as Startup),
        cycle_delay_s: num(form.cycle), current_warn_a: num(form.warn), current_crit_a: num(form.crit),
        critical: form.critical,
      });
      form = toForm(cfg); loaded = toForm(cfg);
      ui.toast('Saved');
    } catch (err) {
      ui.toast(err instanceof ApiError ? err.message : 'Save failed', 'error');
    } finally {
      saving = false;
    }
  }
</script>

<div class="stack">
  <a href="/" onclick={nav} class="back muted">← Dashboard</a>
  {#if !o}
    <div class="card muted">Outlet {n}: waiting for data…</div>
  {:else}
    <div class="page-head">
      <div style="min-width:0">
        <h1>{o.name}</h1>
        <div class="row" style="gap:8px;margin-top:6px">
          <span class="muted">Outlet {o.n}</span>
          <span class="pill" class:on={o.on && !o.pending} class:warn={!!o.pending}>{o.pending ?? (o.on ? 'On' : 'Off')}</span>
          {#if o.alarm !== 'none'}<span class="pill" class:warn={o.alarm === 'warning'} class:crit={o.alarm === 'critical'}>{o.alarm}</span>{/if}
          {#if o.identify_until !== null}<span class="pill warn" title="Its LED is blinking">identify</span>{/if}
          {#if o.critical}<CriticalMark text />{/if}
          {#if o.last_change}<span class="muted small-text">switched {ago(o.last_change)}{o.last_change_by ? ` by ${o.last_change_by}` : ''}</span>{/if}
        </div>
      </div>
      {#if can}
        <div class="row" style="gap:8px">
          <button class="ghost" title={o.identify_until !== null ? 'Stop blinking its LED' : `Blink its LED for ${IDENTIFY_S} s, to find it in the rack. Switches nothing.`} onclick={() => identifyOutlet(o)}>{o.identify_until !== null ? 'Stop identifying' : 'Identify'}</button>
          {#if o.on}
            <button disabled={!!o.pending} onclick={() => switchOutlet(o, 'cycle')}>Cycle</button>
            {#if !o.critical}<button class="danger" disabled={!!o.pending} onclick={() => switchOutlet(o, 'off')}>Turn off</button>{/if}
          {:else}
            <button class="primary" disabled={!!o.pending} onclick={() => switchOutlet(o, 'on')}>Turn on</button>
          {/if}
        </div>
      {/if}
    </div>

    <div class="card">
      <div class="stats">
        {#each [['Power', watts(o.power_w)], ['Apparent', `${Math.round(o.apparent_va)} VA`], ['Current', amps(o.current_a)], ['Peak current', amps(o.max_current_a)], ['Voltage', volts(o.voltage_v)], ['Power factor', pf(o.power_factor)], ['Energy', energy(o.energy_wh)]] as [label, v]}
          {@const [x, u] = split(v)}
          <div class="stat"><div class="label">{label}</div><div class="value">{x}{#if u}<small>{u}</small>{/if}</div></div>
        {/each}
      </div>
      <div class="divider"></div>
      <div class="row spread" style="margin-bottom:12px">
        <div class="seg">
          <button class:active={field === 'power'} onclick={() => (field = 'power')}>Power</button>
          <button class:active={field === 'current'} onclick={() => (field = 'current')}>Current</button>
        </div>
        <div class="seg">
          {#each ranges as r, i}<button class:active={range === i} onclick={() => (range = i)}>{r.label}</button>{/each}
        </div>
      </div>
      <Chart points={hist} {field} />
      {#if stats}<RangeStats r={stats.range} price={stats.price} />{/if}
    </div>
    {#if stats}<TrendCard s={stats} timezone={stats.timezone} price={stats.price} which={n} />{/if}

    {#if session.admin && cfg}
      <form class="card" onsubmit={save}>
        <h2>Settings</h2>
        <p class="lead">Blank fields use the unit's defaults (Settings › General).</p>
        <div class="form-grid">
          <div class="field"><label for="name">Name</label><input id="name" maxlength="32" bind:value={form.name} required /></div>
          <div class="field">
            <label for="st">After a power loss</label>
            {#if form.critical}
              <select id="st" disabled><option>On (a critical outlet)</option></select>
            {:else}
              <select id="st" bind:value={form.startup}>
                <option value="default">Unit default</option><option value="last">Restore the last state</option><option value="on">On</option><option value="off">Off</option>
              </select>
            {/if}
          </div>
          <div class="field"><label for="cy">Cycle off-time (s)</label><input id="cy" type="number" min="1" max="3600" placeholder="unit default" bind:value={form.cycle} /></div>
        </div>
        <div class="form-grid">
          <div class="field"><label for="w">Warning above (A)</label><input id="w" type="number" step="0.01" min="0" placeholder="none" bind:value={form.warn} /></div>
          <div class="field"><label for="c">Critical above (A)</label><input id="c" type="number" step="0.01" min="0" placeholder="none" bind:value={form.crit} /></div>
        </div>
        <details class="advanced" bind:open={advanced}>
          <summary>Advanced</summary>
          <label class="check">
            <input type="checkbox" bind:checked={form.critical} />
            <span>
              <strong>Critical outlet</strong>: never switched off, only cycled (the PDU turns it back on by itself), and on after a power loss.
              For the outlet that keeps this PDU on the network, such as its network switch. An “off” for a group leaves it on.
            </span>
          </label>
        </details>
        <div class="actions">
          <button class="primary" disabled={saving || !dirty}>Save</button>
          {#if dirty}<button type="button" class="ghost" onclick={() => loaded && (form = { ...loaded })}>Discard changes</button>{/if}
        </div>
      </form>
    {/if}

    <div class="card">
      <h2 style="margin-bottom:8px">Events</h2>
      {#if events.length}
        <table>
          <tbody>
            {#each events.slice(0, 50) as e}
              <tr><td class="muted num when">{day(e.t)}, {clock(e.t)}</td><td>{e.msg}</td><td class="muted">{e.by ?? ''}</td></tr>
            {/each}
          </tbody>
        </table>
      {:else}
        <div class="muted">No events for this outlet yet.</div>
      {/if}
    </div>
  {/if}
</div>

<style>
  .back { display: inline-block; font-size: 0.9rem; }
  h1 { overflow-wrap: anywhere; }
  .when { white-space: nowrap; width: 1%; }
  .advanced { margin-top: 14px; }
  .advanced summary { cursor: pointer; color: var(--muted); font-size: 0.9rem; margin-bottom: 10px; }
</style>
