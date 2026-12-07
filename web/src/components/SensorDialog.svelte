<script lang="ts">
  // A sensor's settings (PATCH /sensors/{id}): name, number, location, and its thresholds or contact settings.
  import { api, ApiError, type ContactType, type SensorView, type Thresholds } from '../lib/api';
  import { contactLabel, kindLabel } from '../lib/sensors';
  import { ui } from '../lib/ui.svelte';

  let { sensor = $bindable(null), onsaved }: { sensor?: SensorView | null; onsaved?: (s: SensorView) => void } = $props();
  let dlg: HTMLDialogElement | undefined = $state();
  let busy = $state(false);
  /** Shown in the dialog: a toast would be behind it. */
  let failed = $state('');

  type Th = Record<keyof Thresholds, string>;
  type F = { name: string; number: string; x: string; y: string; z: string; th: Th; type: ContactType; normal: 'open' | 'closed' };
  let f = $state<F | null>(null);
  const str = (v: number | null) => (v === null ? '' : String(v));

  $effect(() => {
    const s = sensor;
    if (s && dlg && !dlg.open) {
      const t = s.thresholds;
      f = {
        name: s.name, number: String(s.number), x: s.location.x, y: s.location.y, z: s.location.z,
        th: {
          lower_critical: str(t?.lower_critical ?? null), lower_warning: str(t?.lower_warning ?? null),
          upper_warning: str(t?.upper_warning ?? null), upper_critical: str(t?.upper_critical ?? null),
          hysteresis: str(t?.hysteresis ?? null),
        },
        type: s.contact?.type ?? 'contact', normal: s.contact?.normal ?? 'open',
      };
      failed = '';
      dlg.showModal();
    }
    if (!s && dlg?.open) dlg.close();
  });

  const num = (v: string) => (String(v).trim() === '' ? null : Number(v));
  const step: Record<string, string> = { temperature: '0.5', humidity: '1', air_pressure: '1', air_flow: '0.01' };

  async function save(e: SubmitEvent) {
    e.preventDefault();
    const s = sensor;
    if (!s || !f) return;
    busy = true;
    failed = '';
    try {
      const saved = await api.patchSensor(s.id, {
        name: f.name, number: Number(f.number), location: { x: f.x, y: f.y, z: f.z },
        ...(s.kind === 'contact'
          ? { contact: { type: f.type, normal: f.normal } }
          : { thresholds: {
              lower_critical: num(f.th.lower_critical), lower_warning: num(f.th.lower_warning),
              upper_warning: num(f.th.upper_warning), upper_critical: num(f.th.upper_critical),
              hysteresis: num(f.th.hysteresis) ?? 0,
            } }),
      });
      ui.toast('Saved');
      onsaved?.(saved);
      sensor = null;
    } catch (x) {
      failed = x instanceof ApiError ? x.message : 'The PDU didn’t answer';
    } finally { busy = false; }
  }
</script>

<dialog bind:this={dlg} class="sd" aria-labelledby="sd-title" onclose={() => (sensor = null)}>
  {#if sensor && f}
    {@const s = sensor}
    <form onsubmit={save}>
      <h2 id="sd-title">Sensor {s.number}</h2>
      <p class="muted sub">
        {s.kind === 'contact' ? `Contact, channel ${s.channel}` : kindLabel[s.kind]}{#if s.serial !== s.device}{' · '}serial {s.serial}{/if}
        {' · '}<span class="mono">{s.device}</span>{#if s.chip}{' '}({s.chip}){/if}
      </p>
      <div class="form-grid two">
        <div class="field"><label for="sd-name">Name</label><input id="sd-name" maxlength="32" required bind:value={f.name} /></div>
        <div class="field">
          <label for="sd-num">Number</label>
          <input id="sd-num" type="number" min="1" max="64" required bind:value={f.number} />
          <div class="help">Stock's sensor ID. A number another sensor has is swapped with it.</div>
        </div>
      </div>
      <fieldset>
        <legend>Location</legend>
        <div class="form-grid three">
          <div class="field"><label for="sd-x">X</label><input id="sd-x" maxlength="24" placeholder="e.g. Rack 3" bind:value={f.x} /></div>
          <div class="field"><label for="sd-y">Y</label><input id="sd-y" maxlength="24" placeholder="e.g. front" bind:value={f.y} /></div>
          <div class="field"><label for="sd-z">Z</label><input id="sd-z" maxlength="24" placeholder="e.g. U40" bind:value={f.z} /></div>
        </div>
      </fieldset>
      {#if s.kind === 'contact'}
        <div class="form-grid two">
          <div class="field">
            <label for="sd-type">What it is</label>
            <select id="sd-type" bind:value={f.type}>
              {#each Object.entries(contactLabel) as [k, label]}<option value={k}>{label}</option>{/each}
            </select>
          </div>
          <div class="field">
            <label for="sd-normal">Normal state</label>
            <select id="sd-normal" bind:value={f.normal}>
              <option value="open">Open (closed is an alarm)</option>
              <option value="closed">Closed (open is an alarm)</option>
            </select>
          </div>
        </div>
      {:else}
        <fieldset>
          <legend>Alarm thresholds ({s.unit})</legend>
          <div class="form-grid four">
            {#each [['lower_critical', 'Critical below'], ['lower_warning', 'Warning below'], ['upper_warning', 'Warning above'], ['upper_critical', 'Critical above']] as [k, label]}
              <div class="field">
                <label for="sd-{k}">{label}</label>
                <input id="sd-{k}" type="number" step={step[s.kind]} placeholder="off" bind:value={f.th[k as keyof Th]} />
              </div>
            {/each}
          </div>
          <div class="form-grid two" style="margin-top:10px">
            <div class="field">
              <label for="sd-hy">Hysteresis</label>
              <input id="sd-hy" type="number" step={step[s.kind]} min="0" required bind:value={f.th.hysteresis} />
              <div class="help">An alarm clears this far back inside its threshold, so it doesn't flap.</div>
            </div>
          </div>
        </fieldset>
      {/if}
      {#if failed}<p class="error" role="alert">{failed}</p>{/if}
      <div class="row" style="justify-content:flex-end;margin-top:18px">
        <button type="button" onclick={() => (sensor = null)}>Cancel</button>
        <button class="primary" disabled={busy}>Save</button>
      </div>
    </form>
  {/if}
</dialog>

<style>
  dialog.sd { border: 1px solid var(--line); border-radius: var(--radius); background: var(--panel); color: var(--text); padding: 22px; width: min(620px, 94vw); max-height: 92vh; overflow: auto; box-shadow: var(--shadow); }
  dialog.sd::backdrop { background: rgb(0 0 0 / 0.45); backdrop-filter: blur(2px); }
  .sub { margin: 4px 0 16px; font-size: 0.88rem; overflow-wrap: anywhere; }
  fieldset { margin-top: 14px; }
  .error { margin: 14px 0 0; }
  .form-grid.three { grid-template-columns: repeat(3, 1fr); }
  .form-grid.four { grid-template-columns: repeat(4, 1fr); }
  @media (max-width: 560px) {
    .form-grid.three, .form-grid.four { grid-template-columns: 1fr 1fr; }
  }
</style>
