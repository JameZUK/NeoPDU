<script lang="ts">
  // The outlets as rows with aligned columns. With more than ten outlets and room for it, two banks side by
  // side (1-10 | 11-20: on a 20-outlet unit, its two relay boards).
  import type { Outlet, RangeStats } from '../lib/api';
  import { amps, watts, pf, span } from '../lib/format';
  import { pduNow } from '../lib/clock';
  import { session } from '../lib/session.svelte';
  import { switchOutlet } from '../lib/actions';
  import { router } from '../lib/router.svelte';
  import Switch from './Switch.svelte';
  import Sparkline from './Sparkline.svelte';
  import CriticalMark from './CriticalMark.svelte';
  import OutletMenu from './OutletMenu.svelte';

  let { outlets, spark, from, to, max, stats = {}, rangeLabel = '24 h' }: {
    outlets: Outlet[]; spark: number[][][]; from: number; to: number; max?: number;
    /** The dashboard range's statistics per outlet number (average and share). */
    stats?: Record<number, RangeStats>; rangeLabel?: string;
  } = $props();
  let w = $state(0);
  let banks = $derived.by(() => {
    if (outlets.length <= 10 || w < 980) return [outlets];
    const half = Math.ceil(outlets.length / 2);
    return [outlets.slice(0, half), outlets.slice(half)];
  });
  let wide = $derived(banks.length === 1 && w >= 760);
  const open = (o: Outlet) => router.go(`/outlets/${o.n}`);
  const share = (n: number) => stats[n]?.share ?? null;
</script>

<div class="banks" class:two={banks.length > 1} bind:clientWidth={w}>
  {#each banks as bank, b (b)}
    <div class="card list" class:wide role="table" aria-label="Outlets {bank[0]?.n}–{bank[bank.length - 1]?.n}">
      <div class="row head" role="row">
        <span role="columnheader">#</span><span role="columnheader">Outlet</span><span role="columnheader" aria-label="Switch"></span>
        <span role="columnheader" class="r">Power</span><span role="columnheader" class="r">Current</span>
        {#if wide}<span role="columnheader" class="r">PF</span><span role="columnheader" class="r" title="Average over the chart's range">Avg {rangeLabel}</span><span role="columnheader" class="r" title="Its share of the PDU's energy over the chart's range">Share</span>{/if}
        <span role="columnheader" class="spark">24 h</span><span role="columnheader" aria-label="More"></span>
      </div>
      {#each bank as o (o.n)}
        {@const can = session.canSwitch(o.n)}
        <div class="row" class:is-on={o.on} class:warn={o.alarm === 'warning'} class:crit={o.alarm === 'critical'} role="row" tabindex="0"
          aria-label="Outlet {o.n}: {o.name}, {o.on ? 'on' : 'off'}" onclick={() => open(o)} onkeydown={(e) => e.key === 'Enter' && open(o)}>
          <span class="n num" role="cell">{o.n}</span>
          <span class="name" role="cell" title={o.name}>
            <span class="label">{#if o.critical}<CriticalMark />{' '}{/if}{o.name}</span>
            {#if o.pending}<span class="pill warn">{o.pending}…</span>{/if}
            {#if o.alarm !== 'none'}<span class="pill" class:warn={o.alarm === 'warning'} class:crit={o.alarm === 'critical'}>{o.alarm}</span>{/if}
            {#if o.identify_until !== null}<span class="pill blink" title="Its LED is blinking">identify</span>{/if}
          </span>
          <span role="cell"><Switch on={o.on} disabled={!can || !!o.pending || (o.critical && o.on)} label="Outlet {o.n} power{o.critical ? ' (critical: only cycled)' : ''}" onchange={(on) => switchOutlet(o, on ? 'on' : 'off')} /></span>
          {#if o.on}
            <span class="r num strong" role="cell">{watts(o.power_w)}</span>
            <span class="r num muted" role="cell">{amps(o.current_a)}</span>
          {:else}
            <span class="r muted off" role="cell" title={o.last_change ? `Off for ${span(pduNow() - o.last_change)}` : 'Off'}>off{#if o.last_change}{' · '}{span(pduNow() - o.last_change)}{/if}</span>
            <span class="r muted" role="cell">–</span>
          {/if}
          {#if wide}
            <span class="r num muted" role="cell">{o.on ? pf(o.power_factor) : '–'}</span>
            <span class="r num" role="cell">{stats[o.n]?.avg_w != null ? watts(stats[o.n].avg_w!) : '–'}</span>
            <span class="r share" role="cell">
              {#if share(o.n) !== null}
                <span class="bar"><i style="width:{Math.min(100, share(o.n)! * 100)}%"></i></span><span class="num">{Math.round(share(o.n)! * 100)} %</span>
              {:else}<span class="muted">–</span>{/if}
            </span>
          {/if}
          <span class="spark" role="cell"><Sparkline points={spark[o.n - 1] ?? []} {from} {to} {max} height={22} color={o.on ? 'var(--on)' : 'var(--off)'} /></span>
          <span role="cell"><OutletMenu {o} /></span>
        </div>
      {/each}
    </div>
  {/each}
</div>

<style>
  .banks { display: grid; gap: 14px; }
  .banks.two { grid-template-columns: 1fr 1fr; }
  .list { padding: 4px 0; overflow: visible; }
  .row { display: grid; grid-template-columns: 30px minmax(90px, 1fr) 50px 64px 60px minmax(70px, 120px) 30px; gap: 10px; align-items: center;
    padding: 6px 12px 6px 14px; border-bottom: 1px solid var(--line); min-height: 42px; }
  .wide .row { grid-template-columns: 30px minmax(120px, 1fr) 50px 70px 64px 44px 78px 92px minmax(90px, 150px) 30px; }
  .row:last-child { border-bottom: none; }
  .row:not(.head) { cursor: pointer; }
  .row:not(.head):hover { background: var(--panel-2); }
  .row.is-on { box-shadow: inset 3px 0 0 var(--on); }
  .row.warn { box-shadow: inset 3px 0 0 var(--warn); }
  .row.crit { box-shadow: inset 3px 0 0 var(--crit); }
  .head { min-height: 30px; white-space: nowrap; font-size: 0.72rem; text-transform: uppercase; letter-spacing: 0.04em; color: var(--muted); font-weight: 600; }
  .r { text-align: right; white-space: nowrap; }
  .n { color: var(--muted); font-weight: 650; font-size: 0.85rem; }
  .name { display: flex; align-items: center; gap: 6px; min-width: 0; }
  .label { font-weight: 600; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .row:not(.is-on) .label { color: var(--muted); }
  .strong { font-weight: 650; }
  .off { font-size: 0.82rem; }
  .share { display: inline-flex; align-items: center; justify-content: flex-end; gap: 7px; }
  .bar { width: 40px; height: 5px; border-radius: 3px; background: var(--panel-2); border: 1px solid var(--line); overflow: hidden; }
  .bar i { display: block; height: 100%; background: var(--accent); }
  .spark { min-width: 0; }
  .row:not(.is-on) .spark { opacity: 0.7; }
  .pill { font-size: 0.7rem; }
  .pill.blink { animation: blink 1s steps(2, start) infinite; }
  @keyframes blink { to { opacity: 0.35; } }
  @media (prefers-reduced-motion: reduce) { .pill.blink { animation: none; } }
  @media (max-width: 520px) {
    .row { grid-template-columns: 26px minmax(80px, 1fr) 50px 58px 30px; }
    .row > :nth-child(5), .row > .spark { display: none; }
  }
</style>
