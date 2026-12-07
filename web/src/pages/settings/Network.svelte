<script lang="ts">
  import { api, type Network, type NetSettings } from '../../lib/api';
  import { err, same } from '../../lib/forms';
  import { ui } from '../../lib/ui.svelte';
  import { restart } from '../../lib/restart.svelte';
  import { sys } from '../../lib/system.svelte';
  import { mmss, span } from '../../lib/format';

  type F = { hostname: string; dhcp: boolean; address: string; gateway: string; dns: string; ntp: string };
  const toF = (s: NetSettings): F => ({ ...s, dns: s.dns.join(', '), ntp: s.ntp.join(', ') });
  const list = (s: string) => s.split(/[\s,]+/).filter(Boolean);
  const fromF = (f: F): NetSettings => ({
    hostname: f.hostname.trim(), dhcp: f.dhcp, address: f.address.trim(), gateway: f.gateway.trim(), dns: list(f.dns), ntp: list(f.ntp),
  });

  let net = $state<Network | null>(null);
  let form = $state<F | null>(null);
  let base = $state<F | null>(null);
  let left = $state<number | null>(null);
  let busy = $state(false);
  let dirty = $derived(!!form && !!base && !same(form, base));

  function take(n: Network, resetForm: boolean) {
    net = n;
    left = n.trial_left_s;
    sys.trialLeft = n.trial_left_s;
    if (resetForm || !dirty) {
      const s = n.next ?? n.trying ?? n.saved;
      form = toF(s);
      base = toF(s);
    }
  }
  async function load(resetForm = true) {
    try { take(await api.network(), resetForm); } catch (e) { err(e); }
  }
  $effect(() => {
    load();
    const tick = setInterval(() => { if (left !== null) left = Math.max(0, left - 1); }, 1000);
    const poll = setInterval(() => load(false), 15_000);
    return () => { clearInterval(tick); clearInterval(poll); };
  });

  /** Where the unit will answer after a restart with `s`, if not here. */
  function urlFor(s: NetSettings | null): string | null {
    if (!s || s.dhcp) return null;
    const ip = s.address.split('/')[0];
    return ip === location.hostname ? null : `https://${ip}/`;
  }

  async function save(e: SubmitEvent) {
    e.preventDefault();
    if (!form) return;
    busy = true;
    try {
      const n = await api.putNetwork(fromF(form));
      take(n, true);
      ui.toast(n.next ? 'Saved: tried at the next restart' : 'No change from the settings in use');
    } catch (x) { err(x); } finally { busy = false; }
  }
  async function discard() {
    try { take(await api.discardNetwork(), true); ui.toast('Discarded'); } catch (x) { err(x); }
  }
  async function restartNow() {
    const url = urlFor(net?.next ?? null);
    if (!(await ui.confirm(`Restart ${sys.hostname ?? 'the PDU'} with the new network settings?`, {
      detail: `The web UI, MQTT and SSH are away for about 40 seconds; the outlets keep their state. Then you have ${Math.round((net?.trial_s ?? 600) / 60)} minutes to keep the settings${url ? ` at ${url}` : ''}, or it restarts with the current ones.`,
      confirm: 'Restart',
    }))) return;
    restart.run({ newUrl: url });
  }
  async function keep() {
    try {
      take(await api.keepNetwork(), true);
      sys.trialLeft = null;
      ui.toast('Network settings kept');
    } catch (x) { err(x); load(); }
  }
  async function undo() {
    if (!(await ui.confirm('Undo the new network settings?', {
      detail: 'The PDU restarts with the previous settings (about 40 seconds; the outlets keep their state).', confirm: 'Undo and restart', danger: true,
    }))) return;
    restart.run({ undo: true, newUrl: urlFor(net?.saved ?? null) });
  }
  async function dismiss() {
    try { take(await api.dismissRejected(), false); } catch (x) { err(x); }
  }

  const linkText = (l: Network['status']['link']) =>
    !l.up ? 'Down' : ['Up', l.speed_mbps ? `${l.speed_mbps} Mb/s` : '', l.duplex ? `${l.duplex} duplex` : ''].filter(Boolean).join(', ');
  const sourceText = { dhcp: 'DHCP', static: 'static', fallback: 'fallback: no DHCP lease yet' } as const;
</script>

{#if net && form}
  <div class="stack">
    {#if net.trying}
      <div class="banner warn">
        <div class="msg">
          <strong>These network settings are on trial</strong>
          Keep them, or the PDU goes back to the previous settings in <span class="num">{mmss(left ?? 0)}</span>, or at any restart before then.
        </div>
        <div class="row" style="gap:8px">
          <button class="primary" onclick={keep}>Keep these settings</button>
          <button onclick={undo}>Undo now</button>
        </div>
      </div>
    {:else if net.next}
      <div class="banner info">
        <div class="msg">
          <strong>Saved, not in use yet</strong>
          The PDU tries the new settings at its next restart. You then have {Math.round(net.trial_s / 60)} minutes to keep them{#if urlFor(net.next)}, at <span class="mono">{urlFor(net.next)}</span>{/if}; otherwise it goes back to the current ones.
        </div>
        <div class="row" style="gap:8px">
          <button class="primary" onclick={restartNow}>Restart now</button>
          <button onclick={discard}>Discard</button>
        </div>
      </div>
    {/if}
    {#if net.rejected && !net.trying}
      <div class="banner crit">
        <div class="msg">
          <strong>New settings weren't kept</strong>
          The settings on trial ({net.rejected.hostname}, {net.rejected.dhcp ? 'DHCP' : net.rejected.address}) weren't kept before the time ran out or the PDU restarted, so it went back to the previous ones.
        </div>
        <div class="row" style="gap:8px">
          {#if !net.next}<button onclick={() => net?.rejected && (form = toF(net.rejected))}>Edit them again</button>{/if}
          <button class="ghost" onclick={dismiss}>Dismiss</button>
        </div>
      </div>
    {/if}

    <div class="card">
      <h2 style="margin-bottom:14px">In use now</h2>
      <dl class="kv">
        <dt>Hostname</dt><dd>{net.status.hostname ?? '—'}</dd>
        <dt>Address</dt>
        <dd>
          <span class="mono">{net.status.address ?? '—'}</span>
          {#if net.status.source}<span class="pill" class:warn={net.status.source === 'fallback'} style="margin-left:6px">{sourceText[net.status.source]}</span>{/if}
        </dd>
        {#if net.status.source === 'dhcp'}
          <dt>DHCP lease</dt><dd>from <span class="mono">{net.status.server ?? '?'}</span>{#if net.status.lease_s !== null}, {span(net.status.lease_s)} left (renewed at half time){/if}</dd>
        {/if}
        <dt>Gateway</dt><dd class="mono">{net.status.gateway || '—'}</dd>
        <dt>DNS servers</dt><dd class="mono">{net.status.dns.join(', ') || '—'}</dd>
        <dt>Time servers</dt>
        <dd><span class="mono">{net.status.ntp.join(', ') || '—'}</span>{#if net.status.ntp.length}<span class="pill" class:on={net.status.ntp_synced} style="margin-left:6px">{net.status.ntp_synced ? 'in sync' : 'not in sync yet'}</span>{/if}</dd>
        <dt>Ethernet</dt>
        <dd>
          {linkText(net.status.link)}
          {#if net.status.mac}<span class="muted mono" style="margin-left:8px">{net.status.mac}</span>{/if}
        </dd>
      </dl>
    </div>

    <form class="card" onsubmit={save}>
      <h2>Settings</h2>
      <p class="lead">
        Changes take effect at the next restart, on trial: unless you keep them within {Math.round(net.trial_s / 60)} minutes, the PDU
        goes back to the settings it had. Restarting it (or a power cycle) during the trial goes back at once, so a mistake here
        can't lock you out.
      </p>
      <fieldset disabled={!!net.trying}>
        <div class="form-grid two">
          <div class="field">
            <label for="nh">Hostname</label>
            <input id="nh" bind:value={form.hostname} required maxlength="63" pattern={'[A-Za-z0-9]([A-Za-z0-9\\-]*[A-Za-z0-9])?'} autocomplete="off" spellcheck="false" />
            <div class="help">Letters, digits and hyphens. Sent to the DHCP server.</div>
          </div>
          <div class="field">
            <span class="label">Address from</span>
            <div class="seg" role="radiogroup" aria-label="Address from">
              <button type="button" role="radio" aria-checked={form.dhcp} class:active={form.dhcp} onclick={() => form && (form.dhcp = true)}>DHCP</button>
              <button type="button" role="radio" aria-checked={!form.dhcp} class:active={!form.dhcp} onclick={() => form && (form.dhcp = false)}>Static</button>
            </div>
            <div class="help">{form.dhcp ? 'The DHCP server assigns the address (yours reserves one for this unit).' : 'The address below, always.'}</div>
          </div>
          <div class="field">
            <label for="na">{form.dhcp ? 'Fallback address' : 'Address'}</label>
            <input id="na" class="mono" bind:value={form.address} required placeholder="192.0.2.23/24" spellcheck="false" />
            <div class="help">{form.dhcp ? 'Used from boot until DHCP answers, and whenever it doesn’t. ' : ''}With the prefix length, like /24.</div>
          </div>
          <div class="field">
            <label for="ng">Gateway</label>
            <input id="ng" class="mono" bind:value={form.gateway} placeholder="none" spellcheck="false" />
            {#if form.dhcp}<div class="help">With the fallback address; DHCP names its own.</div>{/if}
          </div>
          <div class="field">
            <label for="nd">DNS servers</label>
            <input id="nd" class="mono" bind:value={form.dns} placeholder="none" spellcheck="false" />
            <div class="help">Up to 3, separated by commas.{form.dhcp ? ' DHCP’s take over when it names some.' : ''}</div>
          </div>
          <div class="field">
            <label for="nn">Time servers (NTP)</label>
            <input id="nn" class="mono" bind:value={form.ntp} placeholder="none" spellcheck="false" />
            <div class="help">Addresses or host names, up to 3. {form.dhcp ? 'Used unless DHCP names some.' : ''}</div>
          </div>
        </div>
      </fieldset>
      <div class="actions">
        <button class="primary" disabled={busy || !dirty || !!net.trying}>Save</button>
        {#if dirty}<button type="button" class="ghost" onclick={() => base && (form = { ...base })}>Discard changes</button>{/if}
        {#if net.trying}<span class="hint">Keep or undo the settings on trial before changing them again.</span>{/if}
      </div>
    </form>
  </div>
{:else}
  <div class="card muted">Loading…</div>
{/if}

<style>
  .label { display: block; font-size: 0.84rem; font-weight: 550; color: var(--muted); margin-bottom: 5px; }
  .seg button { padding: 6px 18px; font-size: 0.9rem; }
  fieldset:disabled { opacity: 0.6; }
</style>
