<script lang="ts">
  import { api } from '../../lib/api';
  import { err } from '../../lib/forms';
  import { ui } from '../../lib/ui.svelte';

  let imp = $state<{ config: string; system: string; fromFlash: boolean; changes: string[] | null; warnings: string[] }>(
    { config: '', system: '', fromFlash: false, changes: null, warnings: [] });
  async function readFile(e: Event, which: 'config' | 'system') {
    const f = (e.currentTarget as HTMLInputElement).files?.[0];
    if (f) { imp[which] = await f.text(); imp.changes = null; imp.fromFlash = false; }
  }
  const req = (apply: boolean) =>
    imp.fromFlash ? { from_flash: true, apply } : { config: imp.config, system: imp.system || undefined, apply };
  async function preview(fromFlash: boolean) {
    imp.fromFlash = fromFlash;
    try {
      const r = await api.importStock(req(false));
      imp.changes = r.changes; imp.warnings = r.warnings;
    } catch (x) { err(x); }
  }
  async function apply() {
    if (!(await ui.confirm('Apply the imported settings?', { detail: `${imp.changes?.length ?? 0} changes. No outlet is switched.`, confirm: 'Apply' }))) return;
    try {
      await api.importStock(req(true));
      ui.toast('Imported');
      imp = { config: '', system: '', fromFlash: false, changes: null, warnings: [] };
    } catch (x) { err(x); }
  }
</script>

<div class="stack">
  <div class="card">
    <h2>Import the stock firmware's settings</h2>
    <p class="lead">
      Outlet names, startup states, cycle and power-on delays, the power-on order, outlet groups, current thresholds, the controller's temperature limits,
      the external sensors' names, locations and thresholds (each applied when its sensor is connected) and the site's altitude from
      Raritan's firmware (1.5.x) configuration file <span class="mono">!config</span>. Passwords and other secrets in it are never
      read, and nothing is switched. You see the changes before they're applied.
    </p>
    <div class="actions" style="margin-bottom:18px"><button onclick={() => preview(true)}>Preview from this unit's stock configuration</button></div>
    <div class="form-grid">
      <div class="field"><label for="ic">Or a <span class="mono">!config</span> file</label><input id="ic" type="file" onchange={(e) => readFile(e, 'config')} /></div>
      <div class="field"><label for="is"><span class="mono">!system</span> (optional: checks the model)</label><input id="is" type="file" onchange={(e) => readFile(e, 'system')} /></div>
    </div>
    <div class="actions"><button class="primary" disabled={!imp.config} onclick={() => preview(false)}>Preview the file</button></div>
  </div>
  {#if imp.changes}
    <div class="card">
      <h2 style="margin-bottom:8px">{imp.changes.length ? `${imp.changes.length} changes` : 'Nothing to change: the settings already match'}</h2>
      {#each imp.warnings as w}<p class="error" style="margin:4px 0">{w}</p>{/each}
      {#if imp.changes.length}
        <ul class="changes">{#each imp.changes as c}<li>{c}</li>{/each}</ul>
        <div class="actions"><button class="primary" onclick={apply}>Apply</button><button class="ghost" onclick={() => (imp.changes = null)}>Cancel</button></div>
      {/if}
    </div>
  {/if}
</div>

<style>
  .changes { margin: 0 0 16px; padding-left: 20px; }
  .changes li { margin: 3px 0; }
  input[type='file'] { padding: 6px; }
</style>
