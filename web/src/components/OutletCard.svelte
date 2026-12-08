<script lang="ts">
  import type { Outlet } from '../lib/api';
  import { amps, watts, pf, span, split } from '../lib/format';
  import { pduNow } from '../lib/clock';
  import { session } from '../lib/session.svelte';
  import { identifyOutlet, switchOutlet } from '../lib/actions';
  import { router } from '../lib/router.svelte';
  import Switch from './Switch.svelte';
  import Sparkline from './Sparkline.svelte';
  import CriticalMark from './CriticalMark.svelte';

  let { o, hist = [], from, to }: { o: Outlet; hist?: number[][]; from: number; to: number } = $props();
  let can = $derived(session.canSwitch(o.n));
  let w = $derived(split(watts(o.power_w)));
  let state = $derived(o.pending ?? (o.on ? 'On' : 'Off'));
  const open = () => router.go(`/outlets/${o.n}`);
</script>

<div class="card outlet" class:is-on={o.on} class:warn={o.alarm === 'warning'} class:crit={o.alarm === 'critical'}
  role="link" tabindex="0" aria-label="Outlet {o.n}: {o.name}" onclick={open} onkeydown={(e) => e.key === 'Enter' && open()}>
  <div class="top">
    <span class="badge">{o.n}</span>
    <div class="id">
      <h3 title={o.name}>{#if o.critical}<CriticalMark /> {/if}{o.name}</h3>
      <div class="state">
        <span class="dot" class:on={o.on && !o.pending} class:warn={!!o.pending || o.alarm === 'warning'} class:crit={o.alarm === 'critical'}></span>
        <span>{state}{#if o.last_change && !o.pending}<span class="muted"> · {span(pduNow() - o.last_change)}</span>{/if}</span>
        {#if o.alarm !== 'none'}<span class="pill" class:warn={o.alarm === 'warning'} class:crit={o.alarm === 'critical'}>{o.alarm}</span>{/if}
        {#if o.identify_until !== null}<span class="pill blink" title="Its LED is blinking">identify</span>{/if}
      </div>
    </div>
    <Switch on={o.on} disabled={!can || !!o.pending || (o.critical && o.on)} label="Outlet {o.n} power{o.critical ? ' (critical: only cycled)' : ''}" onchange={(on) => switchOutlet(o, on ? 'on' : 'off')} />
  </div>
  <div class="readings">
    <div class="power num">{w[0]}<small>{w[1]}</small></div>
    <div class="minor muted num">{amps(o.current_a)} · PF {pf(o.power_factor)}</div>
  </div>
  <Sparkline points={hist} {from} {to} color={o.on ? 'var(--on)' : 'var(--off)'} />
  <div class="foot">
    <span class="muted">Last 24 h</span>
    {#if can}
      <span class="acts">
        <button class="small ghost" title={o.identify_until !== null ? 'Stop blinking its LED' : 'Blink its LED, to find it in the rack'} onclick={(e) => { e.stopPropagation(); identifyOutlet(o); }}>{o.identify_until !== null ? 'Stop' : 'Identify'}</button>
        <button class="small ghost" disabled={!o.on || !!o.pending} onclick={(e) => { e.stopPropagation(); switchOutlet(o, 'cycle'); }}>Cycle</button>
      </span>
    {/if}
  </div>
</div>

<style>
  .outlet { cursor: pointer; padding: 16px 16px 10px; display: flex; flex-direction: column; transition: border-color 0.15s, box-shadow 0.15s; }
  .outlet:hover { border-color: var(--line-2); }
  .outlet.is-on { box-shadow: inset 0 3px 0 var(--on), var(--shadow); }
  .outlet.warn { border-color: var(--warn); }
  .outlet.crit { border-color: var(--crit); }
  .top { display: grid; grid-template-columns: auto 1fr auto; gap: 11px; align-items: start; }
  .badge { width: 30px; height: 30px; border-radius: 9px; background: var(--panel-2); border: 1px solid var(--line); display: grid; place-items: center; font-weight: 650; font-size: 0.9rem; color: var(--muted); }
  .id { min-width: 0; }
  .id h3 { display: -webkit-box; -webkit-line-clamp: 2; line-clamp: 2; -webkit-box-orient: vertical; overflow: hidden; min-height: 2.5em; overflow-wrap: anywhere; }
  .state { display: flex; align-items: center; gap: 7px; font-size: 0.84rem; margin-top: 3px; flex-wrap: wrap; }
  .readings { display: flex; align-items: baseline; justify-content: space-between; gap: 8px; margin: 14px 0 8px; flex-wrap: wrap; }
  .power { font-size: 1.45rem; font-weight: 660; letter-spacing: -0.01em; }
  .power small { font-size: 0.6em; color: var(--muted); margin-left: 3px; font-weight: 600; }
  .minor { font-size: 0.85rem; }
  .acts { display: inline-flex; gap: 4px; }
  .pill.blink { animation: blink 1s steps(2, start) infinite; }
  @keyframes blink { to { opacity: 0.35; } }
  @media (prefers-reduced-motion: reduce) { .pill.blink { animation: none; } }
  .foot { display: flex; justify-content: space-between; align-items: center; margin-top: 6px; min-height: 28px; font-size: 0.78rem; }
</style>
