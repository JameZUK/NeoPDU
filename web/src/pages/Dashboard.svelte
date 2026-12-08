<script lang="ts">
  import { live } from '../lib/live.svelte';
  import { amps, watts, volts, energy, pf, split, outletList } from '../lib/format';
  import { pduNow } from '../lib/clock';
  import OutletTile from '../components/OutletTile.svelte';
  import OutletList from '../components/OutletList.svelte';
  import Chart, { type StackSeries } from '../components/Chart.svelte';
  import RangeStats from '../components/RangeStats.svelte';
  import TrendCard from '../components/TrendCard.svelte';
  import { api, ApiError, type Group, type Res, type Stats, type RangeStats as Range } from '../lib/api';
  import { session } from '../lib/session.svelte';
  import { ui } from '../lib/ui.svelte';
  import { nav } from '../lib/router.svelte';
  import { reading, statusText, tone } from '../lib/sensors';
  import { IDENTIFY_S } from '../lib/actions';

  let groups = $state<Group[]>([]);
  $effect(() => { api.groups().then((g) => (groups = g)).catch(() => {}); });
  const critical = (g: Group) => g.members.filter((m) => live.outlets.find((o) => o.n === m)?.critical);
  async function groupIdentify(g: Group) {
    try {
      await api.groupIdentify(g.id, IDENTIFY_S);
      ui.toast(`${g.name}: the LEDs of outlets ${outletList(g.members)} blink for ${IDENTIFY_S} s`);
    } catch (e) { ui.toast(e instanceof ApiError ? e.message : 'Request failed', 'error'); }
  }
  async function groupAction(g: Group, action: 'on' | 'off' | 'cycle') {
    const crit = critical(g);
    const note = !crit.length ? ''
      : action === 'off' ? ` Outlet${crit.length > 1 ? 's' : ''} ${outletList(crit)} stay${crit.length > 1 ? '' : 's'} on: critical.`
      : action === 'cycle' ? ` Outlet${crit.length > 1 ? 's' : ''} ${outletList(crit)} ${crit.length > 1 ? 'are' : 'is'} critical: off for the off-time too.` : '';
    if (action !== 'on' && !(await ui.confirm(action === 'off' ? `Turn off ${g.name}?` : `Power-cycle ${g.name}?`,
      { detail: `Outlets ${outletList(g.members)}.${note}`, confirm: action === 'off' ? 'Turn off' : 'Cycle', danger: true }))) return;
    try {
      const r = await api.groupAction(g.id, action);
      if (r.left_on?.length) ui.toast(`Outlet${r.left_on.length > 1 ? 's' : ''} ${outletList(r.left_on)} left on: critical`);
    } catch (e) { ui.toast(e instanceof ApiError ? e.message : 'Request failed', 'error'); }
  }

  // Choices kept in this browser.
  const saved = (k: string, d: string) => { try { return localStorage.getItem(k) ?? d; } catch { return d; } };
  const keep = (k: string, v: string) => { try { localStorage.setItem(k, v); } catch { /* private mode */ } };
  const RANGES: { label: string; hours: number; res: Res; stack: Res }[] = [
    { label: '1 h', hours: 1, res: '1m', stack: '1m' }, { label: '24 h', hours: 24, res: '1m', stack: '15m' },
    { label: '7 d', hours: 168, res: '15m', stack: '1h' }, { label: '30 d', hours: 720, res: '1h', stack: '1h' },
  ];
  let range = $state(Math.min(3, Math.max(0, Number(saved('dash-range', '1')) || 0)));
  let showOutlets = $state(saved('dash-outlets', '') === '1');
  let view = $state<'tiles' | 'list'>(saved('outlet-view', 'tiles') === 'list' ? 'list' : 'tiles');
  let hidden = $state<string[]>([]);
  $effect(() => keep('dash-range', String(range)));
  $effect(() => keep('dash-outlets', showOutlets ? '1' : ''));
  $effect(() => keep('outlet-view', view));

  // The inlet's history for the range; every outlet's for the stack (when shown) and the 24-hour sparklines;
  // the statistics. Refreshed in the background: per minute for minute data, else every 5 minutes.
  let inletHist = $state<number[][]>([]);
  let stackHist = $state<number[][][]>([]);
  let spark = $state<number[][][]>([]);
  let stats = $state<Stats | null>(null);
  let now = $state(pduNow());
  $effect(() => {
    const r = RANGES[range], withStack = showOutlets;
    const load = () => {
      now = pduNow();
      api.history('inlet', r.res, r.hours).then((h) => (inletHist = h.points)).catch(() => {});
      if (withStack) api.historyOutlets(r.hours, r.stack).then((h) => (stackHist = h.outlets)).catch(() => {});
      api.stats(r.hours).then((s) => (stats = s)).catch(() => {});
    };
    load();
    const t = setInterval(load, r.res === '1m' ? 60_000 : 5 * 60_000);
    return () => clearInterval(t);
  });
  $effect(() => {
    const load = () => api.historyOutlets(24, '15m').then((h) => (spark = h.outlets)).catch(() => {});
    load();
    const t = setInterval(load, 5 * 60_000);
    return () => clearInterval(t);
  });

  // The stack's series. Colours follow the outlet, not its rank: the seven busiest outlets (by the last
  // week's rate, so the choice doesn't jump with the range) get the series colours in outlet order; any
  // others are summed as "Other". Hiding one in the legend repaints nothing.
  const SLOTS = 7;
  let series = $derived.by(() => {
    const names = new Map(live.outlets.map((o) => [o.n, o.name]));
    const used = (n: number) => (stackHist[n - 1] ?? []).some((p) => p[1] >= 0.5);
    const rate = new Map((stats?.outlets ?? []).map((o) => [o.n, o.trend.month_kwh ?? o.range.energy_wh / 1000]));
    const active = live.outlets.map((o) => o.n).filter(used);
    const pickN = active.length > SLOTS + 1 ? SLOTS : active.length;
    const top = [...active].sort((a, b) => (rate.get(b) ?? 0) - (rate.get(a) ?? 0)).slice(0, pickN).sort((a, b) => a - b);
    const rest = active.filter((n) => !top.includes(n));
    const out: StackSeries[] = top.map((n, i) => ({
      key: `o${n}`, label: `${n} · ${names.get(n) ?? `Outlet ${n}`}`, color: `var(--series-${i + 1})`, points: stackHist[n - 1] ?? [],
    }));
    if (rest.length) {
      const sum = new Map<number, number>();
      for (const n of rest) for (const [t, v] of stackHist[n - 1] ?? []) sum.set(t, (sum.get(t) ?? 0) + v);
      out.push({ key: 'other', label: `Other (${rest.length})`, color: 'var(--series-other)', points: [...sum].sort((a, b) => a[0] - b[0]) });
    }
    return out;
  });
  let shown = $derived(showOutlets ? series.filter((s) => !hidden.includes(s.key)) : []);
  const flip = (k: string) => (hidden = hidden.includes(k) ? hidden.filter((x) => x !== k) : [...hidden, k]);

  let on = $derived(live.outlets.filter((o) => o.on).length);
  // One scale for every sparkline, so outlets compare by eye.
  let sparkMax = $derived(Math.max(0.5, ...spark.flatMap((s) => s.map((p) => p[1]))));
  let outletStats = $derived(Object.fromEntries((stats?.outlets ?? []).map((o) => [o.n, o.range])) as Record<number, Range>);
  const stat = (s: string) => split(s);
</script>

<div class="stack">
  <div class="page-head">
    <div>
      <h1>Dashboard</h1>
      <div class="sub">{on} of {live.outlets.length} outlets on{live.inlet ? ` · drawing ${watts(live.inlet.power_w)}` : ''}</div>
    </div>
  </div>

  {#if live.inlet}
    <div class="card">
      <div class="stats">
        {#each [['Power', watts(live.inlet.power_w)], ['Current', amps(live.inlet.current_a)], ['Voltage', volts(live.inlet.voltage_v)], ['Frequency', `${live.inlet.frequency_hz} Hz`], ['Power factor', pf(live.inlet.power_factor)], ['Energy', energy(live.inlet.energy_wh)]] as [label, v]}
          {@const [num, u] = stat(v)}
          <div class="stat"><div class="label">{label}</div><div class="value">{num}{#if u}<small>{u}</small>{/if}</div></div>
        {/each}
      </div>
      <div class="divider"></div>
      <div class="chart-head">
        <h3>Power</h3>
        <div class="controls">
          <button class="small" class:pressed={showOutlets} aria-pressed={showOutlets} onclick={() => (showOutlets = !showOutlets)}
            title="Stack each outlet's power under the total">Outlets</button>
          <div class="seg" role="group" aria-label="Range">
            {#each RANGES as r, i}<button class:active={range === i} aria-pressed={range === i} onclick={() => (range = i)}>{r.label}</button>{/each}
          </div>
        </div>
      </div>
      <Chart points={inletHist} height={showOutlets ? 230 : 190} stack={shown} />
      {#if showOutlets}
        <div class="legend" aria-label="Outlets in the chart">
          <span class="key total"><i></i>Total (the inlet)</span>
          {#each series as s (s.key)}
            <button class="key" class:off={hidden.includes(s.key)} aria-pressed={!hidden.includes(s.key)} onclick={() => flip(s.key)}
              title={hidden.includes(s.key) ? 'Show it' : 'Hide it'}><i style="background:{s.color}"></i>{s.label}</button>
          {:else}
            <span class="muted small-text">No outlet drew power in this range.</span>
          {/each}
        </div>
      {/if}
      {#if stats}<RangeStats r={stats.inlet.range} price={stats.price} />{/if}
    </div>
  {/if}

  <div>
    <div class="section-title row spread">
      <span>Outlets</span>
      <div class="seg" role="group" aria-label="Outlet view">
        <button class:active={view === 'tiles'} aria-pressed={view === 'tiles'} onclick={() => (view = 'tiles')}>Tiles</button>
        <button class:active={view === 'list'} aria-pressed={view === 'list'} onclick={() => (view = 'list')}>List</button>
      </div>
    </div>
    {#if !live.outlets.length}
      <div class="card muted">{live.refused && live.connected ? 'No outlets: NeoPDU doesn’t know this PDU’s outlet map.' : 'Waiting for the first reading…'}</div>
    {:else if view === 'list'}
      <OutletList outlets={live.outlets} {spark} from={now - 86400} to={now} max={sparkMax} stats={outletStats} rangeLabel={RANGES[range].label} />
    {:else}
      <div class="tiles">
        {#each live.outlets as o (o.n)}
          <OutletTile {o} hist={spark[o.n - 1] ?? []} from={now - 86400} to={now} max={sparkMax} />
        {/each}
      </div>
    {/if}
  </div>

  {#if groups.length}
    <div>
      <div class="section-title">Groups</div>
      <div class="card groups">
        {#each groups as g (g.id)}
          {@const n = g.members.filter((m) => live.outlets.find((o) => o.n === m)?.on).length}
          {@const can = g.members.every((m) => session.canSwitch(m))}
          <div class="group">
            <div class="gname">
              <strong>{g.name}</strong>
              <span class="muted small-text">Outlets {outletList(g.members)}</span>
            </div>
            <span class="pill" class:on={n === g.members.length} class:warn={n > 0 && n < g.members.length}>{n} of {g.members.length} on</span>
            {#if can}
              <div class="gact">
                <button class="small" onclick={() => groupAction(g, 'on')}>All on</button>
                <button class="small danger" disabled={critical(g).length === g.members.length} title={critical(g).length === g.members.length ? 'Every member is critical: only cycled' : undefined} onclick={() => groupAction(g, 'off')}>All off</button>
                <button class="small" onclick={() => groupAction(g, 'cycle')}>Cycle</button>
                <button class="small ghost" title="Blink the members’ LEDs for {IDENTIFY_S} s, to find them in the rack" onclick={() => groupIdentify(g)}>Identify</button>
              </div>
            {/if}
          </div>
        {/each}
      </div>
    </div>
  {/if}

  {#if live.sensors.length}
    <div>
      <div class="section-title row spread"><span>Sensors</span><a href="/sensors" onclick={nav} class="small-text">All sensors →</a></div>
      <div class="card sensors">
        {#each live.sensors as s (s.id)}
          {@const [v, u] = reading(s)}
          {@const t = tone(s.status)}
          <a class="sensor" href="/sensors" onclick={nav} title="{s.name}: {statusText(s)}">
            <span class="dot {t}"></span>
            <span class="sname">{s.name}</span>
            <span class="sval num" class:muted={s.status === 'unavailable'} class:warn={t === 'warn'} class:crit={t === 'crit'}>{v}{#if u}<small>{u}</small>{/if}</span>
          </a>
        {/each}
      </div>
    </div>
  {/if}

  {#if stats}<TrendCard s={stats.inlet} timezone={stats.timezone} price={stats.price} />{/if}
</div>

<style>
  .section-title { margin-top: 8px; }
  .section-title .seg { text-transform: none; letter-spacing: 0; font-weight: 500; }
  .tiles { display: grid; grid-template-columns: repeat(auto-fill, minmax(250px, 1fr)); gap: 12px; }
  .chart-head { display: flex; justify-content: space-between; align-items: center; gap: 12px; margin-bottom: 10px; flex-wrap: wrap; }
  .controls { display: flex; gap: 8px; align-items: center; }
  .controls .pressed { background: var(--accent-soft); border-color: var(--accent); color: var(--text); }
  .legend { display: flex; flex-wrap: wrap; gap: 4px 6px; margin-top: 10px; }
  .key { display: inline-flex; align-items: center; gap: 6px; font-size: 0.8rem; padding: 2px 8px; border-radius: 7px; border: 1px solid transparent; background: transparent; color: var(--text); }
  button.key:hover { border-color: var(--line); }
  .key i { width: 10px; height: 10px; border-radius: 3px; flex: none; }
  .key.total i { height: 2px; border-radius: 1px; background: var(--text); }
  .key.off { color: var(--muted); text-decoration: line-through; }
  .key.off i { opacity: 0.25; }
  .groups { padding: 6px 18px; }
  .group { display: grid; grid-template-columns: 1fr auto auto; gap: 8px 16px; align-items: center; padding: 11px 0; border-bottom: 1px solid var(--line); }
  .group:last-child { border-bottom: none; }
  .gname { display: flex; gap: 10px; align-items: baseline; flex-wrap: wrap; min-width: 0; }
  .gact { display: flex; gap: 6px; }
  .section-title.row a { text-transform: none; letter-spacing: 0; font-weight: 500; }
  .sensors { display: grid; grid-template-columns: repeat(auto-fill, minmax(230px, 1fr)); gap: 0 22px; padding: 6px 18px; }
  .sensor { display: grid; grid-template-columns: auto 1fr auto; gap: 10px; align-items: center; padding: 10px 0; border-bottom: 1px solid var(--line); color: var(--text); text-decoration: none; min-width: 0; }
  .sensor:hover .sname { color: var(--accent); }
  .sname { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: 0.92rem; }
  .sval { font-weight: 650; white-space: nowrap; }
  .sval small { color: var(--muted); font-weight: 600; margin-left: 3px; font-size: 0.8em; }
  .sval.warn { color: var(--warn); }
  .sval.crit { color: var(--crit); }
  @media (max-width: 640px) {
    .group { grid-template-columns: 1fr auto; }
    .gact { grid-column: 1 / -1; }
  }
</style>
