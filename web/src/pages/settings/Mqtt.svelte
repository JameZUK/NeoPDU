<script lang="ts">
  import { api, type Mqtt } from '../../lib/api';
  import { err, same, parseOutlets } from '../../lib/forms';
  import { outletList } from '../../lib/format';
  import { ui } from '../../lib/ui.svelte';

  type F = Omit<Mqtt, 'password_set' | 'status' | 'switch_outlets'> & { outlets: string };
  let m = $state<Mqtt | null>(null);
  let form = $state<F | null>(null);
  let base = $state<F | null>(null);
  let password = $state('');
  let busy = $state(false);
  let dirty = $derived((!!form && !!base && !same(form, base)) || password !== '');

  function take(x: Mqtt) {
    m = x;
    const { password_set: _p, status: _s, switch_outlets, ...rest } = x;
    form = { ...rest, outlets: switch_outlets === null ? '' : outletList(switch_outlets) };
    base = { ...form };
  }
  $effect(() => { api.mqtt().then(take).catch(err); });

  async function refreshStatus() {
    try { const x = await api.mqtt(); if (m) m.status = x.status; } catch { /* next time */ }
  }
  $effect(() => { const t = setInterval(refreshStatus, 5000); return () => clearInterval(t); });

  async function save(e: SubmitEvent) {
    e.preventDefault();
    if (!form) return;
    busy = true;
    try {
      const { outlets, ...rest } = form;
      take(await api.patchMqtt({
        ...rest, port: Number(rest.port), interval_s: Number(rest.interval_s), switch_outlets: parseOutlets(outlets),
        ...(password ? { password } : {}),
      }));
      password = '';
      ui.toast('Saved: reconnecting');
      setTimeout(refreshStatus, 2500);
    } catch (x) { err(x); } finally { busy = false; }
  }
  async function clearPassword() {
    if (!(await ui.confirm('Remove the stored broker password?', { confirm: 'Remove', danger: true }))) return;
    try { take(await api.patchMqtt({ password: null })); ui.toast('Password removed'); } catch (x) { err(x); }
  }
  // TLS's usual port in place of the plain one, and back (another port stays as it is).
  function tlsChanged() {
    if (!form) return;
    if (form.tls && Number(form.port) === 1883) form.port = 8883;
    else if (!form.tls && Number(form.port) === 8883) form.port = 1883;
  }
  let status = $derived(m?.status ?? '');
  let tone = $derived(status.startsWith('connected') ? 'on' : status.startsWith('error') ? 'crit' : status === 'disabled' ? '' : 'warn');
</script>

{#if m && form}
  <form class="card" onsubmit={save}>
    <div class="row spread" style="align-items:flex-start">
      <div>
        <h2>MQTT and Home Assistant</h2>
        <p class="lead" style="margin-top:4px">
          The PDU publishes its outlets and meters to an MQTT broker, with Home Assistant discovery: with the MQTT integration
          set up for the same broker, the PDU appears in Home Assistant as a device with a switch, a Cycle button and power, current,
          voltage, power-factor and energy sensors for each outlet, and a switch, Cycle button and power and current sensors for each
          outlet group.
        </p>
      </div>
      <span class="status"><span class="dot {tone}"></span>{status.replace(/^./, (c) => c.toUpperCase())}</span>
    </div>

    <label class="check"><input type="checkbox" bind:checked={form.enabled} /> Publish to MQTT</label>

    <fieldset>
      <legend>Broker</legend>
      <div class="form-grid two">
        <div class="field"><label for="mh">Host</label><input id="mh" placeholder="homeassistant.local" bind:value={form.host} spellcheck="false" /></div>
        <div class="field"><label for="mp">Port</label><input id="mp" type="number" min="1" max="65535" bind:value={form.port} /></div>
        <div class="field span2">
          <label class="check"><input type="checkbox" bind:checked={form.tls} onchange={tlsChanged} /> TLS (MQTT over TLS, usually port 8883)</label>
          {#if !form.tls}<div class="help">Without TLS, the password and every reading cross the network unencrypted.</div>{/if}
        </div>
        {#if form.tls}
          <div class="field span2">
            <label for="mca">Trust (optional)</label>
            <textarea id="mca" rows="3" spellcheck="false" placeholder="-----BEGIN CERTIFICATE-----  (blank: the public certificate authorities)" bind:value={form.ca}></textarea>
            <div class="help">For a broker with its own or a self-signed certificate (Home Assistant's Mosquitto add-on, say): paste that certificate, or its CA's. Only it is trusted then. The host must be a name or address the certificate carries.</div>
          </div>
        {/if}
        <div class="field"><label for="mu">Username</label><input id="mu" autocomplete="off" bind:value={form.username} spellcheck="false" /></div>
        <div class="field">
          <label for="mpw">Password</label>
          <input id="mpw" type="password" autocomplete="new-password" placeholder={m.password_set ? 'stored: leave blank to keep' : 'none'} bind:value={password} />
          {#if m.password_set}<div class="help"><button type="button" class="small ghost" style="padding:2px 6px;margin-left:-6px" onclick={clearPassword}>Remove the stored password</button></div>{/if}
        </div>
      </div>
    </fieldset>

    <fieldset>
      <legend>This PDU in MQTT</legend>
      <div class="form-grid two">
        <div class="field">
          <label for="mn">Node id</label>
          <input id="mn" bind:value={form.node_id} spellcheck="false" />
          <div class="help">In the topics, and the Home Assistant device "PDU {form.node_id}". Changing it removes the old device from Home Assistant.</div>
        </div>
        <div class="field"><label for="mb">Base topic</label><input id="mb" bind:value={form.base_topic} spellcheck="false" /></div>
        <div class="field"><label for="md">Discovery prefix</label><input id="md" bind:value={form.discovery_prefix} spellcheck="false" /><div class="help">Home Assistant's default is "homeassistant".</div></div>
        <div class="field"><label for="mi">Meter updates every (s)</label><input id="mi" type="number" min="1" max="3600" bind:value={form.interval_s} /><div class="help">Switching is published at once.</div></div>
      </div>
      <p class="muted small-text" style="margin-top:-4px">
        Topics: <span class="mono">{form.base_topic}/{form.node_id}/outlet/&lt;n&gt;/state</span> and <span class="mono">…/set</span>,
        <span class="mono">{form.base_topic}/{form.node_id}/group/&lt;id&gt;/state</span> and <span class="mono">…/set</span>
        (<span class="mono">ON</span>, <span class="mono">OFF</span> or <span class="mono">CYCLE</span>, not retained),
        <span class="mono">{form.base_topic}/{form.node_id}/status</span>
      </p>
    </fieldset>

    <fieldset>
      <legend>Switching</legend>
      <label class="check"><input type="checkbox" bind:checked={form.allow_switching} /> Allow switching outlets from MQTT and Home Assistant</label>
      {#if form.allow_switching}
        <div class="field" style="max-width:340px">
          <label for="mo">Only these outlets</label>
          <input id="mo" placeholder="all" bind:value={form.outlets} />
          <div class="help">Like 4-8 or 1, 3. Blank for all. The others show as read-only sensors, and so does a group with any of them in it.</div>
        </div>
      {:else}
        <p class="muted small-text">Outlets show in Home Assistant as read-only sensors.</p>
      {/if}
    </fieldset>

    <div class="actions">
      <button class="primary" disabled={busy || !dirty}>Save</button>
      {#if dirty}<button type="button" class="ghost" onclick={() => { if (base) form = { ...base }; password = ''; }}>Discard changes</button>{/if}
    </div>
  </form>
{:else}
  <div class="card muted">Loading…</div>
{/if}

<style>
  .span2 { grid-column: 1 / -1; }
  textarea { width: 100%; font-family: var(--mono, monospace); font-size: 0.8rem; }
  .status { display: inline-flex; gap: 8px; align-items: center; font-size: 0.85rem; color: var(--muted); padding: 4px 10px; border: 1px solid var(--line); border-radius: 999px; white-space: nowrap; max-width: 100%; overflow: hidden; text-overflow: ellipsis; }
</style>
