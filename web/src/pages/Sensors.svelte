<script lang="ts">
  // External 1-Wire sensors (stock's External Sensors page): readings live from the stream, settings from
  // GET /sensors, reloaded when the set of sensors or their names change.
  import { api, type SensorBus, type SensorView } from '../lib/api';
  import { live } from '../lib/live.svelte';
  import { session } from '../lib/session.svelte';
  import { err } from '../lib/forms';
  import { ui } from '../lib/ui.svelte';
  import { nav } from '../lib/router.svelte';
  import SensorCard from '../components/SensorCard.svelte';
  import SensorDialog from '../components/SensorDialog.svelte';

  let views = $state<SensorView[]>([]);
  let bus = $state<SensorBus | null>(null);
  let altitude = $state(0);
  let loaded = $state(false);
  let editing = $state<SensorView | null>(null);

  const load = () =>
    api.sensors()
      .then((r) => { views = r.sensors; bus = r.bus; altitude = r.altitude_m; loaded = true; })
      .catch((x) => { loaded = true; err(x); });
  // Which sensors there are, as the stream has them: a change reloads the settings.
  let shape = $derived(live.sensors.map((s) => `${s.id}:${s.number}:${s.name}`).join());
  $effect(() => { void shape; load(); });

  // The stream's readings over the settings.
  let shown = $derived(
    views
      .map((v) => {
        const l = live.sensors.find((s) => s.id === v.id);
        return l ? { ...v, ...l, contact: v.contact } : v;
      })
      .sort((a, b) => a.number - b.number),
  );
  let connected = $derived(shown.filter((s) => s.connected).length);
  let alarms = $derived(shown.filter((s) => s.status !== 'normal' && s.status !== 'unavailable').length);
  let critical = $derived(shown.some((s) => s.status === 'alarm' || s.status.endsWith('critical')));
  let pressure = $derived(shown.some((s) => s.kind === 'air_pressure'));

  async function forget(s: SensorView) {
    if (!(await ui.confirm(`Forget sensor ${s.number}, ${s.name}?`, {
      detail: 'Its name, location and thresholds go. Plugged in again, it comes back as a new sensor with the default settings.',
      confirm: 'Forget', danger: true,
    }))) return;
    try {
      await api.deleteSensor(s.id);
      ui.toast('Forgotten');
      load();
    } catch (x) { err(x); }
  }
</script>

<div class="stack">
  <div class="page-head">
    <div>
      <h1>Sensors</h1>
      <div class="sub">
        {#if shown.length}
          {shown.length} {shown.length === 1 ? 'sensor' : 'sensors'}, {connected} connected{#if alarms}{' · '}<span class="alarm" class:crit={critical}>{alarms} in alarm</span>{/if}
        {:else}
          External 1-Wire sensors on the SENSOR port
        {/if}
      </div>
    </div>
  </div>

  {#if bus && !bus.ok}
    <div class="banner warn">
      <div class="msg"><strong>The sensor bus can't be read</strong>{bus.error}</div>
    </div>
  {/if}
  {#if bus?.unsupported.length}
    <div class="banner info">
      <div class="msg">
        <strong>{bus.unsupported.length === 1 ? 'A device on the bus isn’t a sensor NeoPDU reads' : `${bus.unsupported.length} devices on the bus aren’t sensors NeoPDU reads`}</strong>
        <span class="mono">{bus.unsupported.join(', ')}</span>. As on stock, only temperature probes (DS18B20, DS18S20, DS1822),
        Raritan's DS2438-based sensors and DS2406 contacts are read.
      </div>
    </div>
  {/if}

  {#if shown.length}
    <div class="grid">
      {#each shown as s (s.id)}
        <SensorCard {s} admin={session.admin} onedit={() => (editing = views.find((v) => v.id === s.id) ?? null)} onforget={() => forget(s)} />
      {/each}
    </div>
    <p class="muted small-text foot">
      A sensor is added when it's first seen, and kept when unplugged until it's forgotten. The bus is searched every
      3 seconds; a sensor that doesn't answer three times is shown as not connected. Every change of status is in
      <a href="/events" onclick={nav}>Events</a>, and in Home Assistant if MQTT is on. As on stock, sensors don't sound the beeper.
      {#if pressure}Air pressure is corrected for an altitude of {altitude} m{#if session.admin}{' '}(<a href="/settings" onclick={nav}>Settings › General</a>){/if}.{/if}
    </p>
  {:else if loaded}
    <div class="card empty-state">
      <h2>No sensors yet</h2>
      <p class="muted">
        Plug Raritan's environmental sensors (temperature, humidity, air pressure, air flow, contact closure) or
        DS18B20 temperature probes into the SENSOR port. Each is found within a few seconds and listed here with
        stock's default name and thresholds, which you can change.
      </p>
      {#if bus?.ok}<p class="muted small-text">The bus is working: {bus.devices} {bus.devices === 1 ? 'device' : 'devices'} on it.</p>{/if}
    </div>
  {:else}
    <div class="card muted">Loading…</div>
  {/if}
</div>

<SensorDialog bind:sensor={editing} onsaved={load} />

<style>
  .alarm { color: var(--warn); font-weight: 600; }
  .alarm.crit { color: var(--crit); }
  .foot { margin-left: 2px; margin-right: 2px; margin-bottom: 0; max-width: 900px; line-height: 1.5; }
  .empty-state p { max-width: 640px; }
</style>
