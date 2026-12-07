<script lang="ts">
  import { api, type LogEntry } from '../lib/api';
  import { live } from '../lib/live.svelte';
  import { clock, day } from '../lib/format';
  import { nav } from '../lib/router.svelte';

  let events = $state<LogEntry[]>([]);
  let loaded = $state(false);
  let kind = $state('all');
  let q = $state('');

  $effect(() => {
    api.events().then((all) => { events = all.reverse(); loaded = true; }).catch(() => (loaded = true));
    return live.onLog((e) => (events = [e, ...events]));
  });

  let kinds = $derived(['all', ...[...new Set(events.map((e) => e.kind))].sort()]);
  let shown = $derived(
    events.filter((e) => (kind === 'all' || e.kind === kind) && (!q || `${e.msg} ${e.by ?? ''}`.toLowerCase().includes(q.toLowerCase()))).slice(0, 500),
  );
  // Consecutive events of the same day under one heading.
  let days = $derived.by(() => {
    const out: { day: string; items: LogEntry[] }[] = [];
    for (const e of shown) {
      const d = day(e.t);
      if (out[out.length - 1]?.day !== d) out.push({ day: d, items: [] });
      out[out.length - 1].items.push(e);
    }
    return out;
  });
  const tone = (k: string) => (k === 'error' ? 'crit' : k === 'alarm' ? 'warn' : k === 'switch' ? 'on' : '');
</script>

<div class="stack">
  <div class="page-head">
    <div>
      <h1>Events</h1>
      <div class="sub">The last 1,000, kept across restarts.</div>
    </div>
    <div class="row" style="gap:8px">
      <select bind:value={kind} aria-label="Kind" style="width:auto">
        {#each kinds as k}<option value={k}>{k === 'all' ? 'All kinds' : k}</option>{/each}
      </select>
      <input type="search" placeholder="Search" aria-label="Search" bind:value={q} style="width:220px" />
    </div>
  </div>
  <div class="card list">
    {#if days.length}
      {#each days as d}
        <div class="day">{d.day}</div>
        {#each d.items as e}
          <div class="ev">
            <span class="t muted num">{clock(e.t)}</span>
            <span class="k"><span class="pill {tone(e.kind)}">{e.kind}</span></span>
            <span class="m">{e.msg}{#if e.outlet}<a class="o" href="/outlets/{e.outlet}" onclick={nav}>outlet {e.outlet}</a>{/if}</span>
            <span class="b muted">{e.by ?? ''}</span>
          </div>
        {/each}
      {/each}
    {:else if loaded}
      <div class="empty">{events.length ? 'Nothing matches.' : 'No events yet.'}</div>
    {/if}
  </div>
</div>

<style>
  .list { padding: 4px 0; }
  .day { position: sticky; top: 58px; background: var(--panel); font-size: 0.75rem; font-weight: 650; text-transform: uppercase; letter-spacing: 0.06em; color: var(--muted); padding: 12px 20px 6px; border-bottom: 1px solid var(--line); }
  .ev { display: grid; grid-template-columns: 76px 84px 1fr auto; gap: 12px; align-items: baseline; padding: 8px 20px; border-bottom: 1px solid var(--line); }
  .ev:last-child { border-bottom: none; }
  .t { font-size: 0.88rem; }
  .o { margin-left: 8px; font-size: 0.85rem; }
  .b { font-size: 0.88rem; }
  @media (max-width: 640px) {
    .ev { grid-template-columns: 64px 1fr; padding: 8px 14px; }
    .k { display: none; }
    .b { grid-column: 2; }
    .day { padding: 12px 14px 6px; }
  }
</style>
