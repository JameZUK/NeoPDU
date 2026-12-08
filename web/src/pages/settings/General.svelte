<script lang="ts">
  import { api, type Config, type ControllerSettings, type Startup } from '../../lib/api';
  import { err, same } from '../../lib/forms';
  import { ui } from '../../lib/ui.svelte';

  type F = { startup_default: Startup; sequence_delay_ms: number; cycle_delay_s: number; current_hysteresis_a: number };
  let form = $state<F | null>(null);
  let base = $state<F | null>(null);
  let busy = $state(false);
  let dirty = $derived(!!form && !!base && !same(form, base));
  let alarm = $state<ControllerSettings | null>(null);
  let alarmBase = $state<ControllerSettings | null>(null);
  let alarmBusy = $state(false);
  let alarmDirty = $derived(!!alarm && !!alarmBase && !same(alarm, alarmBase));
  let altitude = $state<number | null>(null);
  let altitudeBase = $state<number | null>(null);
  let altitudeBusy = $state(false);
  // Time and price: the PDU's timezone (its local days, for daily totals) and the electricity price.
  type Tp = { timezone: string; price: string; currency: string };
  let tp = $state<Tp | null>(null);
  let tpBase = $state<Tp | null>(null);
  let tpBusy = $state(false);
  let tpDirty = $derived(!!tp && !!tpBase && !same(tp, tpBase));
  let zones = $state<string[]>([]);
  const browserZone = (() => { try { return Intl.DateTimeFormat().resolvedOptions().timeZone; } catch { return ''; } })();
  $effect(() => { api.timezones().then((z) => (zones = z.timezones)).catch(() => {}); });
  const CURRENCIES = ['GBP', 'EUR', 'USD', 'CHF', 'SEK', 'NOK', 'DKK', 'PLN', 'CZK', 'CAD', 'AUD', 'NZD', 'JPY', 'INR', 'ZAR'];
  const take = (c: Config) => {
    const f = { startup_default: c.startup_default, sequence_delay_ms: c.sequence_delay_ms, cycle_delay_s: c.cycle_delay_s, current_hysteresis_a: c.current_hysteresis_a };
    form = f; base = { ...f };
    alarm = { ...c.controller }; alarmBase = { ...c.controller };
    altitude = c.altitude_m; altitudeBase = c.altitude_m;
    const t = { timezone: c.timezone, price: c.price_per_kwh?.toString() ?? '', currency: c.currency };
    tp = t; tpBase = { ...t };
  };
  async function saveTp(e: SubmitEvent) {
    e.preventDefault();
    if (!tp) return;
    tpBusy = true;
    try {
      const price = tp.price.trim() === '' ? null : Number(tp.price);
      take(await api.patchSettings({ timezone: tp.timezone, price_per_kwh: price, currency: tp.currency.trim().toUpperCase() }));
      ui.toast('Saved');
    } catch (x) { err(x); } finally { tpBusy = false; }
  }
  $effect(() => { api.settings().then(take).catch(err); });

  async function save(e: SubmitEvent) {
    e.preventDefault();
    if (!form) return;
    busy = true;
    try {
      take(await api.patchSettings({
        startup_default: form.startup_default, sequence_delay_ms: Number(form.sequence_delay_ms),
        cycle_delay_s: Number(form.cycle_delay_s), current_hysteresis_a: Number(form.current_hysteresis_a),
      }));
      ui.toast('Saved');
    } catch (x) { err(x); } finally { busy = false; }
  }

  async function saveAltitude(e: SubmitEvent) {
    e.preventDefault();
    if (altitude === null) return;
    altitudeBusy = true;
    try {
      take(await api.patchSettings({ altitude_m: Number(altitude) }));
      ui.toast('Saved');
    } catch (x) { err(x); } finally { altitudeBusy = false; }
  }

  async function saveAlarm(e: SubmitEvent) {
    e.preventDefault();
    if (!alarm) return;
    alarmBusy = true;
    try {
      take(await api.patchSettings({ controller: {
        beeper: alarm.beeper, temperature_low_c: Number(alarm.temperature_low_c), temperature_high_c: Number(alarm.temperature_high_c),
      } }));
      ui.toast('Saved');
    } catch (x) { err(x); } finally { alarmBusy = false; }
  }
</script>

<div class="stack">
{#if form}
  <form class="card" onsubmit={save}>
    <h2>Outlet defaults</h2>
    <p class="lead">For every outlet that doesn't set its own (on the outlet's page).</p>
    <div class="form-grid two">
      <div class="field">
        <label for="sd">After a power loss</label>
        <select id="sd" bind:value={form.startup_default}>
          <option value={'last' as Startup}>Restore the last state</option><option value="on">Turn on</option><option value="off">Stay off</option>
        </select>
        <div class="help">When the PDU itself gets power back.</div>
      </div>
      <div class="field">
        <label for="cyc">Cycle off-time (s)</label>
        <input id="cyc" type="number" min="1" max="3600" bind:value={form.cycle_delay_s} />
        <div class="help">How long a power-cycle keeps the outlet off.</div>
      </div>
      <div class="field">
        <label for="seq">Delay between outlets (ms)</label>
        <input id="seq" type="number" min="0" max="255000" bind:value={form.sequence_delay_ms} />
        <div class="help">When several switch on together (groups, power-on), so inrush currents don't add up.</div>
      </div>
      <div class="field">
        <label for="hy">Current alarm hysteresis (A)</label>
        <input id="hy" type="number" step="0.01" min="0" max="5" bind:value={form.current_hysteresis_a} />
        <div class="help">An alarm clears this far below its threshold, so it doesn't flap.</div>
      </div>
    </div>
    <div class="actions">
      <button class="primary" disabled={busy || !dirty}>Save</button>
      {#if dirty}<button type="button" class="ghost" onclick={() => base && (form = { ...base })}>Discard changes</button>{/if}
    </div>
  </form>
{:else}
  <div class="card muted">Loading…</div>
{/if}

{#if alarm}
  <form class="card" onsubmit={saveAlarm}>
    <h2>Beeper and temperature</h2>
    <p class="lead">
      The beeper sounds while a relay board has no supply, or while the controller's temperature is at or beyond a limit
      (each alarm clears 1 °C back inside). An alarm can be silenced until it clears, on the System page or from Home Assistant.
    </p>
    <label class="check"><input type="checkbox" bind:checked={alarm.beeper} /> Sound the beeper for alarms</label>
    <div class="form-grid two" style="margin-top:12px">
      <div class="field">
        <label for="tlo">Low temperature limit (°C)</label>
        <input id="tlo" type="number" step="0.5" min="-40" max="125" bind:value={alarm.temperature_low_c} />
        <div class="help">The controller board's own sensor, a few degrees above the room. Stock: 20 °C.</div>
      </div>
      <div class="field">
        <label for="thi">High temperature limit (°C)</label>
        <input id="thi" type="number" step="0.5" min="-40" max="125" bind:value={alarm.temperature_high_c} />
        <div class="help">Stock: 65 °C.</div>
      </div>
    </div>
    <div class="actions">
      <button class="primary" disabled={alarmBusy || !alarmDirty}>Save</button>
      {#if alarmDirty}<button type="button" class="ghost" onclick={() => alarmBase && (alarm = { ...alarmBase })}>Discard changes</button>{/if}
    </div>
  </form>
{/if}
{#if tp}
  <form class="card" onsubmit={saveTp}>
    <h2>Time and energy price</h2>
    <p class="lead">For the statistics on the dashboard and each outlet's page, the API and Home Assistant.</p>
    <div class="form-grid two">
      <div class="field">
        <label for="tz">Timezone</label>
        <select id="tz" bind:value={tp.timezone}>
          {#if !zones.includes(tp.timezone)}<option value={tp.timezone}>{tp.timezone}</option>{/if}
          {#each zones as z}<option value={z}>{z.replace(/_/g, ' ')}</option>{/each}
        </select>
        <div class="help">
          Where the PDU's days start and end, for its daily totals (daylight saving included).
          {#if browserZone && browserZone !== tp.timezone && zones.includes(browserZone)}
            <button type="button" class="linkish" onclick={() => tp && (tp.timezone = browserZone)}>Use this browser's: {browserZone.replace(/_/g, ' ')}</button>
          {/if}
        </div>
      </div>
      <div></div>
      <div class="field">
        <label for="price">Price per kWh</label>
        <input id="price" type="number" min="0" max="100" step="any" placeholder="none" bind:value={tp.price} />
        <div class="help">Your tariff's unit rate, in that currency (0.245 for 24.5p). Blank: no costs shown.</div>
      </div>
      <div class="field">
        <label for="cur">Currency</label>
        <input id="cur" list="currencies" maxlength="3" placeholder="GBP" autocapitalize="characters" bind:value={tp.currency} />
        <datalist id="currencies">{#each CURRENCIES as c}<option value={c}></option>{/each}</datalist>
        <div class="help">Its three-letter code (ISO 4217). Blank: costs as plain numbers.</div>
      </div>
    </div>
    <div class="actions">
      <button class="primary" disabled={tpBusy || !tpDirty}>Save</button>
      {#if tpDirty}<button type="button" class="ghost" onclick={() => tpBase && (tp = { ...tpBase })}>Discard changes</button>{/if}
    </div>
  </form>
{/if}
{#if altitude !== null}
  <form class="card" onsubmit={saveAltitude}>
    <h2>Site</h2>
    <p class="lead">For external sensors (the Sensors page).</p>
    <div class="form-grid two">
      <div class="field">
        <label for="alt">Altitude (m)</label>
        <input id="alt" type="number" min="0" max="10000" step="1" bind:value={altitude} />
        <div class="help">Height above sea level. Air pressure sensors correct for it, as on stock. In feet, divide by 3.28.</div>
      </div>
    </div>
    <div class="actions">
      <button class="primary" disabled={altitudeBusy || Number(altitude) === altitudeBase}>Save</button>
    </div>
  </form>
{/if}
</div>

<style>
  .linkish { border: none; background: none; padding: 0; color: var(--accent); font-size: inherit; cursor: pointer; display: block; margin-top: 3px; }
  .linkish:hover { text-decoration: underline; }
</style>
