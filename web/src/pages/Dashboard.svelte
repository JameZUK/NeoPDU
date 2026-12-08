<script lang="ts">
  import { live } from '../lib/live.svelte';
  import { amps, watts, volts, energy, pf, split, outletList } from '../lib/format';
  import { pduNow } from '../lib/clock';
  import OutletCard from '../components/OutletCard.svelte';
  import Chart from '../components/Chart.svelte';
  import { api, ApiError, type Group } from '../lib/api';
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

  // The inlet's last 24 h (1-minute points) and every outlet's (15-minute), refreshed in the background.
  let day = $state<number[][]>([]);
  let spark = $state<number[][][]>([]);
  let now = $state(pduNow());
  $effect(() => {
    const load = () => {
      now = pduNow();
      api.history('inlet', '1m', 24).then((h) => (day = h.points)).catch(() => {});
      api.historyOutlets(24).then((h) => (spark = h.outlets)).catch(() => {});
    };
    load();
    const t = setInterval(load, 5 * 60_000);
    return () => clearInterval(t);
  });

  let on = $derived(live.outlets.filter((o) => o.on).length);
  let peak = $derived(day.length ? Math.max(...day.map((p) => p[3])) : null);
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
      <div class="row spread" style="margin-bottom:10px">
        <h3>Power, last 24 hours</h3>
        {#if peak !== null}<span class="muted small-text">peak {watts(peak)}</span>{/if}
      </div>
      <Chart points={day} height={190} />
    </div>
  {/if}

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

  <div>
    <div class="section-title">Outlets</div>
    <div class="grid">
      {#each live.outlets as o (o.n)}
        <OutletCard {o} hist={spark[o.n - 1] ?? []} from={now - 86400} to={now} />
      {:else}
        <div class="card muted">{live.refused && live.connected ? 'No outlets: NeoPDU doesn’t know this PDU’s outlet map.' : 'Waiting for the first reading…'}</div>
      {/each}
    </div>
  </div>
</div>

<style>
  .section-title { margin-top: 8px; }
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
