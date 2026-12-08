<script lang="ts">
  // An outlet as a compact tile: name and switch on one line, its power and a 24-hour sparkline on the next.
  // The sparklines share one scale (`max`), so a busy outlet looks busier than a quiet one.
  import type { Outlet } from '../lib/api';
  import { amps, watts, pf, span, split } from '../lib/format';
  import { pduNow } from '../lib/clock';
  import { session } from '../lib/session.svelte';
  import { switchOutlet } from '../lib/actions';
  import { router } from '../lib/router.svelte';
  import Switch from './Switch.svelte';
  import Sparkline from './Sparkline.svelte';
  import CriticalMark from './CriticalMark.svelte';
  import OutletMenu from './OutletMenu.svelte';

  let { o, hist = [], from, to, max }: { o: Outlet; hist?: number[][]; from: number; to: number; max?: number } = $props();
  let can = $derived(session.canSwitch(o.n));
  let w = $derived(split(watts(o.power_w)));
  const open = () => router.go(`/outlets/${o.n}`);
</script>

<div class="card tile" class:is-on={o.on} class:warn={o.alarm === 'warning'} class:crit={o.alarm === 'critical'}
  role="link" tabindex="0" aria-label="Outlet {o.n}: {o.name}, {o.on ? 'on' : 'off'}" onclick={open} onkeydown={(e) => e.key === 'Enter' && open()}>
  <div class="top">
    <span class="badge">{o.n}</span>
    <span class="name" title={o.name}>{#if o.critical}<CriticalMark />{' '}{/if}{o.name}</span>
    <OutletMenu {o} />
    <Switch on={o.on} disabled={!can || !!o.pending || (o.critical && o.on)} label="Outlet {o.n} power{o.critical ? ' (critical: only cycled)' : ''}" onchange={(on) => switchOutlet(o, on ? 'on' : 'off')} />
  </div>
  <div class="body">
    {#if o.pending}
      <span class="pill warn">{o.pending}…</span>
    {:else if o.on}
      <span class="power num" title="Power factor {pf(o.power_factor)}">{w[0]}<small>{w[1]}</small><span class="amps">{amps(o.current_a)}</span></span>
    {:else}
      <span class="offtext muted">Off{#if o.last_change}{' · '}{span(pduNow() - o.last_change)}{/if}</span>
    {/if}
    <div class="spark"><Sparkline points={hist} {from} {to} {max} height={26} color={o.on ? 'var(--on)' : 'var(--off)'} /></div>
  </div>
  {#if o.alarm !== 'none' || o.identify_until !== null}
    <div class="flags">
      {#if o.alarm !== 'none'}<span class="pill" class:warn={o.alarm === 'warning'} class:crit={o.alarm === 'critical'}>{o.alarm}</span>{/if}
      {#if o.identify_until !== null}<span class="pill blink" title="Its LED is blinking">identify</span>{/if}
    </div>
  {/if}
</div>

<style>
  .tile { cursor: pointer; padding: 10px 12px 10px 14px; display: flex; flex-direction: column; gap: 6px; position: relative; transition: border-color 0.15s; }
  .tile:hover { border-color: var(--line-2); }
  .tile.is-on { box-shadow: inset 3px 0 0 var(--on), var(--shadow); }
  .tile.warn { border-color: var(--warn); }
  .tile.crit { border-color: var(--crit); }
  .top { display: flex; align-items: center; gap: 8px; min-width: 0; }
  .badge { min-width: 24px; height: 24px; padding: 0 5px; border-radius: 7px; background: var(--panel-2); border: 1px solid var(--line); display: grid; place-items: center; font-weight: 650; font-size: 0.8rem; color: var(--muted); flex: none; }
  .name { flex: 1; min-width: 0; font-weight: 600; font-size: 0.95rem; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .tile:not(.is-on) .name { color: var(--muted); }
  .body { display: grid; grid-template-columns: auto 1fr; align-items: end; gap: 12px; min-height: 28px; }
  .power { font-size: 1.25rem; font-weight: 660; letter-spacing: -0.01em; white-space: nowrap; line-height: 1.1; }
  .power small { font-size: 0.62em; color: var(--muted); margin-left: 2px; font-weight: 600; }
  .amps { font-size: 0.62em; color: var(--muted); font-weight: 500; margin-left: 8px; }
  .offtext { font-size: 0.86rem; white-space: nowrap; }
  .spark { min-width: 0; }
  .tile:not(.is-on) .spark { opacity: 0.7; }
  .flags { display: flex; gap: 6px; }
  .pill.blink { animation: blink 1s steps(2, start) infinite; }
  @keyframes blink { to { opacity: 0.35; } }
  @media (prefers-reduced-motion: reduce) { .pill.blink { animation: none; } }
</style>
