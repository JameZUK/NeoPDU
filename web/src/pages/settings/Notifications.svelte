<script lang="ts">
  // Syslog and email (GET/PATCH /settings/syslog and /settings/email, and their tests).
  import { api, EVENT_KINDS, type Email, type NotifyStatus, type Syslog } from '../../lib/api';
  import { err, same } from '../../lib/forms';
  import { ago } from '../../lib/format';
  import { ui } from '../../lib/ui.svelte';

  const kindText: Record<string, string> = {
    alarm: 'Alarms (outlet current, the controller)',
    auth: 'Sign-ins',
    bus: 'The relay-board bus',
    config: 'Settings changes',
    cycle: 'Outlet cycles',
    error: 'Errors',
    mqtt: 'MQTT connection',
    psoc: 'Relay boards',
    sensor: 'External sensors found, lost, back',
    switch: 'Outlets switched',
    system: 'Restarts and start-up',
  };

  // ---- Syslog
  // The port: empty for the transport's usual one (0 in the API).
  type SF = Omit<Syslog, 'status' | 'port'> & { port: number | null };
  let sl = $state<Syslog | null>(null);
  let sf = $state<SF | null>(null);
  let sbase = $state<SF | null>(null);
  let sbusy = $state(false);
  let sdirty = $derived(!!sf && !!sbase && !same(sf, sbase));
  function takeS(x: Syslog) {
    sl = x;
    const { status: _s, ...rest } = x;
    sf = { ...structuredClone(rest), port: rest.port || null };
    sbase = structuredClone($state.snapshot(sf));
  }

  // ---- Email
  type EF = Omit<Email, 'status' | 'password_set' | 'to' | 'port'> & { to: string; port: number | null };
  let em = $state<Email | null>(null);
  let ef = $state<EF | null>(null);
  let ebase = $state<EF | null>(null);
  let epw = $state('');
  let ebusy = $state(false);
  let edirty = $derived((!!ef && !!ebase && !same(ef, ebase)) || epw !== '');
  function takeE(x: Email) {
    em = x;
    const { status: _s, password_set: _p, to, ...rest } = x;
    ef = { ...structuredClone(rest), to: to.join(', '), port: rest.port || null };
    ebase = structuredClone($state.snapshot(ef));
  }
  const addresses = (s: string) => s.split(/[\s,;]+/).map((x) => x.trim()).filter(Boolean);

  $effect(() => {
    api.syslog().then(takeS).catch(err);
    api.email().then(takeE).catch(err);
  });
  async function refresh() {
    try {
      const [a, b] = await Promise.all([api.syslog(), api.email()]);
      if (sl) sl.status = a.status;
      if (em) em.status = b.status;
    } catch { /* next time */ }
  }
  $effect(() => { const t = setInterval(refresh, 5000); return () => clearInterval(t); });

  const syslogBody = (f: SF) => ({ ...f, port: Number(f.port) || 0, facility: Number(f.facility) });
  const emailBody = (f: EF) => ({ ...f, port: Number(f.port) || 0, to: addresses(f.to) });

  async function saveS(e: SubmitEvent) {
    e.preventDefault();
    if (!sf) return;
    sbusy = true;
    try { takeS(await api.patchSyslog(syslogBody(sf))); ui.toast('Saved'); setTimeout(refresh, 2000); }
    catch (x) { err(x); } finally { sbusy = false; }
  }
  async function testS() {
    if (!sf) return;
    sbusy = true;
    try {
      await api.testSyslog(syslogBody(sf));
      ui.toast(sf.transport === 'udp' ? 'Sent (UDP has no reply: check the server)' : 'Sent');
    } catch (x) { err(x); } finally { sbusy = false; }
  }
  async function saveE(e: SubmitEvent) {
    e.preventDefault();
    if (!ef) return;
    ebusy = true;
    try {
      takeE(await api.patchEmail({ ...emailBody(ef), ...(epw ? { password: epw } : {}) }));
      epw = '';
      ui.toast('Saved');
    } catch (x) { err(x); } finally { ebusy = false; }
  }
  async function testE() {
    if (!ef) return;
    ebusy = true;
    try {
      await api.testEmail({ ...emailBody(ef), ...(epw ? { password: epw } : {}) });
      ui.toast(`Test email sent to ${addresses(ef.to).join(', ')}`);
    } catch (x) { err(x); } finally { ebusy = false; }
  }
  async function clearPw() {
    if (!(await ui.confirm('Remove the stored email server password?', { confirm: 'Remove', danger: true }))) return;
    try { takeE(await api.patchEmail({ password: null })); ui.toast('Password removed'); } catch (x) { err(x); }
  }

  function toggleKind(f: { kinds: string[] }, k: string, on: boolean) {
    const all = f.kinds.length === 0 ? [...EVENT_KINDS] : f.kinds;
    const next = on ? [...all, k] : all.filter((x) => x !== k);
    f.kinds = next.length === EVENT_KINDS.length ? [] : EVENT_KINDS.filter((x) => next.includes(x));
  }

  const tone = (s?: NotifyStatus) => (s?.state === 'ok' ? 'on' : s?.state === 'error' ? 'crit' : s?.state === 'waiting' ? 'warn' : '');
  function statusText(s?: NotifyStatus) {
    if (!s) return '';
    const sent = s.last_sent ? `last sent ${ago(s.last_sent)}` : 'nothing sent yet';
    switch (s.state) {
      case 'disabled': return 'Off';
      case 'error': return `Error: ${s.error ?? 'unknown'}`;
      default: return `${s.state === 'ok' ? 'Working' : 'Waiting'}, ${sent}${s.queued ? `, ${s.queued} waiting` : ''}`;
    }
  }
</script>

{#snippet kinds(f: { kinds: string[] }, id: string)}
  <fieldset>
    <legend>Events sent</legend>
    <div class="kinds">
      {#each EVENT_KINDS as k (k)}
        <label class="check"><input type="checkbox" id="{id}-{k}" checked={f.kinds.length === 0 || f.kinds.includes(k)} onchange={(e) => toggleKind(f, k, e.currentTarget.checked)} />
          <span><span class="mono">{k}</span> <span class="muted">{kindText[k]}</span></span></label>
      {/each}
    </div>
  </fieldset>
{/snippet}

{#snippet trust(f: { ca: string }, id: string)}
  <div class="field">
    <label for={id}>Trust (optional)</label>
    <textarea id={id} rows="3" spellcheck="false" placeholder="-----BEGIN CERTIFICATE-----  (blank: the public certificate authorities)" bind:value={f.ca}></textarea>
    <div class="help">For a server with its own or a self-signed certificate: paste that certificate, or its CA's. Only it is trusted then.</div>
  </div>
{/snippet}

<div class="stack">
  {#if sl && sf}
    <form class="card" onsubmit={saveS}>
      <div class="row spread" style="align-items:flex-start">
        <div>
          <h2>Syslog</h2>
          <p class="lead" style="margin-top:4px">Each event, as it happens, to a syslog server (RFC 5424). If the server is away, up to 256 events wait for it.</p>
        </div>
        <span class="status"><span class="dot {tone(sl.status)}"></span>{statusText(sl.status)}</span>
      </div>
      <label class="check"><input type="checkbox" bind:checked={sf.enabled} /> Send events to a syslog server</label>
      <fieldset>
        <legend>Server</legend>
        <div class="form-grid three">
          <div class="field"><label for="sh">Host</label><input id="sh" placeholder="syslog.lan" bind:value={sf.host} spellcheck="false" /></div>
          <div class="field">
            <label for="st">Transport</label>
            <select id="st" bind:value={sf.transport}>
              <option value="udp">UDP</option><option value="tcp">TCP</option><option value="tls">TLS</option>
            </select>
          </div>
          <div class="field"><label for="sp">Port</label><input id="sp" type="number" min="0" max="65535" bind:value={sf.port} placeholder={sf.transport === 'tls' ? '6514' : '514'} /><div class="help">Empty: the usual one</div></div>
          <div class="field">
            <label for="sfac">Facility</label>
            <select id="sfac" bind:value={sf.facility}>
              {#each Array.from({ length: 8 }, (_, i) => 16 + i) as f}<option value={f}>local{f - 16}</option>{/each}
              <option value={1}>user</option><option value={3}>daemon</option>
            </select>
          </div>
        </div>
        {#if sf.transport === 'tls'}{@render trust(sf, 'sca')}{/if}
      </fieldset>
      {@render kinds(sf, 'sk')}
      <div class="actions">
        <button class="primary" disabled={sbusy || !sdirty}>Save</button>
        <button type="button" disabled={sbusy || !sf.host} onclick={testS}>Send a test</button>
        {#if sdirty}<button type="button" class="ghost" onclick={() => { if (sbase) sf = structuredClone($state.snapshot(sbase)); }}>Discard changes</button>{/if}
      </div>
    </form>
  {/if}

  {#if em && ef}
    <form class="card" onsubmit={saveE}>
      <div class="row spread" style="align-items:flex-start">
        <div>
          <h2>Email</h2>
          <p class="lead" style="margin-top:4px">
            Events by email. The first one waits 30 seconds for others, so a burst comes as one message; at most 20 messages an hour,
            later events wait for the next. A message that can’t be sent is tried again.
          </p>
        </div>
        <span class="status"><span class="dot {tone(em.status)}"></span>{statusText(em.status)}</span>
      </div>
      <label class="check"><input type="checkbox" bind:checked={ef.enabled} /> Send events by email</label>
      <fieldset>
        <legend>Mail server</legend>
        <div class="form-grid three">
          <div class="field"><label for="eh">Server</label><input id="eh" placeholder="smtp.example.org" bind:value={ef.server} spellcheck="false" /></div>
          <div class="field">
            <label for="es">Security</label>
            <select id="es" bind:value={ef.security}>
              <option value="starttls">STARTTLS</option><option value="tls">TLS</option><option value="none">None (a relay on the LAN)</option>
            </select>
          </div>
          <div class="field"><label for="ep">Port</label><input id="ep" type="number" min="0" max="65535" bind:value={ef.port} placeholder={ef.security === 'starttls' ? '587' : ef.security === 'tls' ? '465' : '25'} /><div class="help">Empty: the usual one</div></div>
        </div>
        {#if ef.security !== 'none'}
          <div class="form-grid two">
            <div class="field"><label for="eu">User name</label><input id="eu" autocomplete="off" placeholder="none" bind:value={ef.username} spellcheck="false" /></div>
            <div class="field">
              <label for="epw">Password</label>
              <input id="epw" type="password" autocomplete="new-password" placeholder={em.password_set ? 'stored: leave blank to keep' : 'none'} bind:value={epw} />
              {#if em.password_set}<div class="help"><button type="button" class="small ghost" style="padding:2px 6px;margin-left:-6px" onclick={clearPw}>Remove the stored password</button></div>{/if}
            </div>
          </div>
          {@render trust(ef, 'eca')}
        {:else}
          <p class="muted small-text">Without TLS there’s no sign-in: a password only goes over an encrypted connection.</p>
        {/if}
      </fieldset>
      <fieldset>
        <legend>Message</legend>
        <div class="form-grid two">
          <div class="field"><label for="ef">From</label><input id="ef" type="email" placeholder="pdu@example.org" bind:value={ef.from} spellcheck="false" /></div>
          <div class="field"><label for="et">To</label><input id="et" placeholder="me@example.org, ops@example.org" bind:value={ef.to} spellcheck="false" /><div class="help">Up to 10, separated by commas.</div></div>
        </div>
      </fieldset>
      {@render kinds(ef, 'ek')}
      <div class="actions">
        <button class="primary" disabled={ebusy || !edirty}>Save</button>
        <button type="button" disabled={ebusy || !ef.server || !ef.from || !ef.to} onclick={testE}>{ebusy ? 'Sending…' : 'Send a test'}</button>
        {#if edirty}<button type="button" class="ghost" onclick={() => { if (ebase) ef = structuredClone($state.snapshot(ebase)); epw = ''; }}>Discard changes</button>{/if}
      </div>
    </form>
  {/if}
  {#if !sl || !em}<div class="card muted">Loading…</div>{/if}
</div>

<style>
  .status { display: inline-flex; gap: 8px; align-items: center; font-size: 0.85rem; color: var(--muted); padding: 4px 10px; border: 1px solid var(--line); border-radius: 999px; max-width: 100%; overflow: hidden; text-overflow: ellipsis; }
  .kinds { display: grid; grid-template-columns: repeat(auto-fill, minmax(260px, 1fr)); gap: 2px 16px; }
  .kinds .check { display: flex; gap: 8px; align-items: flex-start; font-size: 0.9rem; }
  .kinds input { margin-top: 3px; }
  textarea { width: 100%; font-family: var(--mono, monospace); font-size: 0.8rem; }
  .form-grid.three { grid-template-columns: repeat(3, 1fr); }
  @media (max-width: 640px) { .form-grid.three { grid-template-columns: 1fr; } }
</style>
