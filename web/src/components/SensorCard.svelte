<script lang="ts">
  // One external sensor: its reading and status, where its value sits against its thresholds, and (for admins)
  // its settings and forgetting it.
  import type { SensorView } from '../lib/api';
  import { ago } from '../lib/format';
  import { bar, contactLabel, fahrenheit, kindLabel, normalRange, reading, statusText, tone } from '../lib/sensors';

  let { s, admin = false, onedit, onforget }: {
    s: SensorView; admin?: boolean; onedit?: () => void; onforget?: () => void;
  } = $props();

  let r = $derived(reading(s));
  let t = $derived(tone(s.status));
  let b = $derived(s.thresholds ? bar(s.thresholds, s.value) : null);
  let what = $derived(
    (s.kind === 'contact' ? `${contactLabel[s.contact?.type ?? 'contact']}, channel ${s.channel}` : kindLabel[s.kind])
      + (s.chip ? ` · ${s.chip}` : ''),
  );
  let place = $derived([s.location.x, s.location.y, s.location.z].filter((x) => x.trim()).join(' · '));
</script>

<div class="card sensor" class:warn={t === 'warn'} class:crit={t === 'crit'} class:gone={!s.connected}>
  <div class="top">
    <span class="badge" title="Sensor number (stock's sensor ID)">{s.number}</span>
    <div class="id">
      <h3 title={s.name}>{s.name}</h3>
      <div class="what muted">{what}</div>
    </div>
    <span class="pill {t}">{statusText(s)}</span>
  </div>

  <div class="reading num">
    <span class="value" class:muted={s.status === 'unavailable'}>{r[0]}{#if r[1]}<small>{r[1]}</small>{/if}</span>
    {#if s.kind === 'temperature' && s.value !== null}<span class="muted minor">{fahrenheit(s.value)}</span>{/if}
    {#if s.kind === 'contact' && s.contact}<span class="muted minor">normally {s.contact.normal}</span>{/if}
  </div>

  {#if b && b.zones.length}
    <div class="bar" aria-hidden="true">
      <div class="track">
        {#each b.zones as [from, to, z]}<span class="zone {z}" style:left="{from * 100}%" style:width="{(to - from) * 100}%"></span>{/each}
      </div>
      {#if b.at !== null && s.status !== 'unavailable'}<span class="mark" style:left="{b.at * 100}%"></span>{/if}
    </div>
    {#if s.thresholds}
      {@const n = normalRange(s.kind, s.thresholds, s.unit)}
      <div class="range muted">{n ?? 'No thresholds: no alarms'}</div>
    {/if}
  {/if}

  <div class="foot">
    <span class="muted meta" title="{s.device}{s.chip ? ` (${s.chip})` : ''}">
      {[place, s.serial, !s.connected && s.last_seen ? `last seen ${ago(s.last_seen)}` : ''].filter(Boolean).join(' · ')}
    </span>
    {#if admin}
      <span class="acts">
        {#if !s.connected}<button class="small ghost danger" onclick={onforget}>Forget</button>{/if}
        <button class="small ghost" onclick={onedit}>Edit</button>
      </span>
    {/if}
  </div>
</div>

<style>
  .sensor { padding: 16px 16px 10px; display: flex; flex-direction: column; gap: 10px; }
  .sensor.warn { border-color: var(--warn); }
  .sensor.crit { border-color: var(--crit); }
  .sensor.gone { border-style: dashed; }
  .top { display: grid; grid-template-columns: auto 1fr auto; gap: 11px; align-items: start; }
  .badge { width: 30px; height: 30px; border-radius: 9px; background: var(--panel-2); border: 1px solid var(--line); display: grid; place-items: center; font-weight: 650; font-size: 0.9rem; color: var(--muted); }
  .id { min-width: 0; }
  .id h3 { overflow-wrap: anywhere; }
  .what { font-size: 0.84rem; margin-top: 2px; }
  .reading { display: flex; align-items: baseline; justify-content: space-between; gap: 8px; flex-wrap: wrap; }
  .value { font-size: 1.6rem; font-weight: 660; letter-spacing: -0.01em; }
  .value small { font-size: 0.55em; color: var(--muted); margin-left: 4px; font-weight: 600; }
  .minor { font-size: 0.85rem; }
  .bar { position: relative; height: 8px; margin: 2px 0; }
  .track { position: absolute; inset: 0; border-radius: 4px; overflow: hidden; background: var(--panel-2); }
  .zone { position: absolute; top: 0; bottom: 0; }
  .zone.on { background: color-mix(in srgb, var(--on) 30%, transparent); }
  .zone.warn { background: color-mix(in srgb, var(--warn) 35%, transparent); }
  .zone.crit { background: color-mix(in srgb, var(--crit) 35%, transparent); }
  .mark { position: absolute; top: -3px; bottom: -3px; width: 4px; margin-left: -2px; border-radius: 2px; background: var(--text); box-shadow: 0 0 0 2px var(--panel); }
  .range { font-size: 0.8rem; margin-top: -4px; }
  .foot { display: flex; justify-content: space-between; align-items: center; gap: 8px; margin-top: auto; min-height: 28px; font-size: 0.78rem; }
  .meta { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .acts { display: flex; gap: 4px; flex: none; }
</style>
