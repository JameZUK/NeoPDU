<script lang="ts">
  import { nav } from '../lib/router.svelte';
  import { session } from '../lib/session.svelte';
  import { ui } from '../lib/ui.svelte';

  // What pxd says about its own API (GET /api/v1/docs: written beside the routes, and checked
  // against them by a test, so this page can't fall behind).
  interface Param { name: string; in: 'path' | 'query'; about: string; example: string }
  interface Ep {
    method: string; path: string; summary: string; about: string; access: string; access_words: string;
    /** JSON text, as written (key order kept). */
    params: Param[]; body: string | null; body_about: string; returns: string; example: string | null; warn: string; no_try: string;
  }
  interface Docs { base: string; auth: string; errors: string; groups: { name: string; about: string; endpoints: Ep[] }[] }
  interface Result { status: number; text: string; ms: number; body: string; json: boolean }
  interface Try { params: Record<string, string>; body: string; busy: boolean; result: Result | null; error: string }

  let docs = $state<Docs | null>(null);
  let failed = $state('');
  let q = $state('');
  let open = $state<Record<string, boolean>>({});
  let tries = $state<Record<string, Try>>({});

  const key = (e: Ep) => `${e.method} ${e.path}`;
  const anchor = (e: Ep) => (e.method + e.path).toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/-+$/, '');
  const groupAnchor = (g: string) => 'g-' + g.toLowerCase().replace(/[^a-z0-9]+/g, '-');
  const origin = location.origin;
  const pretty = (v: unknown) => JSON.stringify(v, null, 2);
  /** An example as written, laid out. */
  const layout = (s: string) => { try { return pretty(JSON.parse(s)); } catch { return s; } };

  $effect(() => {
    fetch('/api/v1/docs', { credentials: 'same-origin' })
      .then(async (r) => {
        if (!r.ok) throw new Error((await r.json().catch(() => ({}))).error ?? r.statusText);
        docs = await r.json();
        // A link to one call (#post-outlets-n-actions) opens it.
        const h = location.hash.slice(1);
        const e = docs!.groups.flatMap((g) => g.endpoints).find((e) => anchor(e) === h);
        if (e) { expand(e); setTimeout(() => document.getElementById(h)?.scrollIntoView({ block: 'start' }), 50); }
      })
      .catch((e) => (failed = e.message));
  });

  const accessLabel: Record<string, string> = {
    public: 'No sign-in', signed_in: 'Everyone', user: 'Your own', switch: 'Operators', operate: 'Operators', admin: 'Admins', admin_or_certificate: 'Admins, certificate tokens',
  };

  /** Why you (as signed in) can't make this call, if you can't. */
  function notAllowed(e: Ep): string {
    const r = session.me?.role;
    if (e.access === 'switch' && r !== 'admin' && r !== 'operator') return 'Viewers can\'t switch outlets.';
    if (e.access === 'operate' && r !== 'admin' && r !== 'operator') return 'Admins and operators only: you are a viewer.';
    if ((e.access === 'admin' || e.access === 'admin_or_certificate') && r !== 'admin') return 'Admins only: you are ' + (r === 'operator' ? 'an operator' : 'a viewer') + '.';
    return '';
  }

  function expand(e: Ep) {
    const k = key(e);
    open[k] = !open[k];
    if (open[k] && !tries[k]) {
      tries[k] = {
        params: Object.fromEntries(e.params.map((p) => [p.name, p.example])),
        body: e.body === null ? '' : layout(e.body),
        busy: false, result: null, error: '',
      };
    }
    if (open[k]) history.replaceState(null, '', '#' + anchor(e));
  }

  function url(e: Ep, t: Try, full = false) {
    let u = (full ? origin : '') + '/api/v1' + e.path.replace(/\{(\w+)\}/g, (_, n) => encodeURIComponent(t.params[n] ?? ''));
    const qs = e.params.filter((p) => p.in === 'query' && t.params[p.name]?.trim()).map((p) => `${p.name}=${encodeURIComponent(t.params[p.name].trim())}`);
    return qs.length ? `${u}?${qs.join('&')}` : u;
  }

  /** The same call as a shell command, with an API token. */
  function curl(e: Ep, t: Try) {
    const sq = (s: string) => `'${s.replace(/'/g, `'\\''`)}'`;
    const parts = ['curl -sS'];
    if (e.method !== 'GET') parts.push(`-X ${e.method}`);
    if (e.access !== 'public') parts.push('-H "Authorization: Bearer $PXD_TOKEN"');
    if (e.access === 'public' && e.method !== 'GET') parts.push("-H 'X-PXD: 1'");
    if (e.body !== null && t.body.trim()) {
      let b = t.body;
      try { b = JSON.stringify(JSON.parse(t.body)); } catch { /* sent as typed */ }
      parts.push("-H 'Content-Type: application/json'", `-d ${sq(b)}`);
    }
    if (e.path === '/stream') parts.push('-N');
    parts.push(sq(url(e, t, true)));
    return parts.join(' ');
  }

  async function send(e: Ep) {
    const t = tries[key(e)];
    t.error = '';
    let body: string | undefined;
    if (e.body !== null) {
      try { JSON.parse(t.body); } catch { t.error = 'The body isn\'t valid JSON.'; return; }
      body = t.body;
    }
    if (e.warn && !(await ui.confirm(`Send ${e.method} ${e.path}?`, { detail: `${e.warn} It goes as you (${session.me?.user}).`, confirm: 'Send', danger: true }))) return;
    t.busy = true;
    const t0 = performance.now();
    try {
      if (e.path === '/stream') { await listen(e, t, t0); return; }
      const res = await fetch(url(e, t), {
        method: e.method, credentials: 'same-origin',
        headers: body === undefined ? { 'X-PXD': '1' } : { 'X-PXD': '1', 'Content-Type': 'application/json' },
        body,
      });
      const text = await res.text();
      let shown = text, json = false;
      try { shown = pretty(JSON.parse(text)); json = true; } catch { /* not JSON */ }
      t.result = { status: res.status, text: res.statusText, ms: Math.round(performance.now() - t0), body: shown, json };
    } catch (x) {
      t.error = x instanceof Error ? x.message : 'The request failed.';
    } finally { t.busy = false; }
  }

  /** The event stream: what arrives in 6 seconds. */
  async function listen(e: Ep, t: Try, t0: number) {
    const ctl = new AbortController();
    const stop = setTimeout(() => ctl.abort(), 6000);
    let got = '';
    let status = 0, text = '';
    try {
      const res = await fetch(url(e, t), { credentials: 'same-origin', signal: ctl.signal });
      status = res.status; text = res.statusText;
      const r = res.body!.getReader();
      const dec = new TextDecoder();
      for (;;) {
        const { value, done } = await r.read();
        if (done) break;
        got += dec.decode(value, { stream: true });
        t.result = { status, text, ms: Math.round(performance.now() - t0), body: got, json: false };
      }
    } catch { /* stopped after 6 s */ }
    clearTimeout(stop);
    t.result = { status, text, ms: Math.round(performance.now() - t0), body: got + '\n(stopped after 6 seconds)', json: false };
    t.busy = false;
  }

  async function copy(s: string) {
    try { await navigator.clipboard.writeText(s); ui.toast('Copied'); } catch { ui.toast('The browser would not copy: select it instead', 'error'); }
  }

  const matches = (e: Ep) => {
    const s = q.trim().toLowerCase();
    return !s || `${e.method} ${e.path} ${e.summary} ${e.about}`.toLowerCase().includes(s);
  };
  let shown = $derived(docs ? docs.groups.map((g) => ({ ...g, endpoints: g.endpoints.filter(matches) })).filter((g) => g.endpoints.length) : []);
  let count = $derived(docs ? docs.groups.reduce((n, g) => n + g.endpoints.length, 0) : 0);
  const statusTone = (s: number) => (s < 300 ? 'ok' : s < 500 ? 'warn' : 'bad');
</script>

<div class="intro">
  <h1>API</h1>
  <p class="lead">Everything the web UI does, it does through this API, and so can scripts, Home Assistant and other tools. Each call below says what it does, who may use it, what to send and what comes back; open one to try it.</p>
</div>

{#if failed}
  <div class="card">Couldn't load the API's description: {failed}</div>
{:else if docs}
  <div class="layout">
    <aside>
      <input class="search" type="search" placeholder="Search {count} calls" bind:value={q} aria-label="Search the API" />
      <nav aria-label="API sections">
        <a href="#start">Getting started</a>
        {#each shown as g}<a href={'#' + groupAnchor(g.name)}>{g.name} <span class="muted">{g.endpoints.length}</span></a>{/each}
      </nav>
    </aside>

    <div class="content">
      <section class="card" id="start">
        <h2>Getting started</h2>
        <dl class="kv">
          <dt>Address</dt><dd><span class="mono">{origin}/api/v1</span> <button class="small ghost" onclick={() => copy(origin + '/api/v1')}>Copy</button></dd>
          <dt>Signing in</dt>
          <dd>
            {docs.auth}
            {#if session.admin}<a href="/settings/tokens" onclick={nav}>Make a token</a>.{:else}An admin makes tokens.{/if}
          </dd>
          <dt>Example</dt>
          <dd>
            <pre class="code">export PXD_TOKEN=pxd_…   # from Settings, API tokens
curl -sS -H "Authorization: Bearer $PXD_TOKEN" {origin}/api/v1/outlets</pre>
          </dd>
          <dt>Here</dt><dd>Calls tried on this page go as you ({session.me?.user}, {session.me?.role}), with your permissions, the way the web UI's own do. Anything that changes something asks first.</dd>
          <dt>Live updates</dt><dd><span class="mono">GET /stream</span> keeps sending changes as they happen (Server-Sent Events): no need to poll.</dd>
          <dt>Errors</dt><dd>{docs.errors}</dd>
          <dt>For tools</dt><dd>The same descriptions as <a href="/api/v1/openapi.json" download="pxd-openapi.json">OpenAPI 3.1</a>, for Postman, Insomnia or code generators.</dd>
        </dl>
      </section>

      {#each shown as g}
        <section id={groupAnchor(g.name)}>
          <h2 class="group">{g.name}</h2>
          <p class="muted group-about">{g.about}</p>
          <div class="card list">
            {#each g.endpoints as e (key(e))}
              {@const k = key(e)}
              {@const no = notAllowed(e)}
              <div class="ep" id={anchor(e)} class:open={open[k]}>
                <button class="head" onclick={() => expand(e)} aria-expanded={!!open[k]}>
                  <span class="method m-{e.method.toLowerCase()}">{e.method}</span>
                  <span class="path mono">{e.path}</span>
                  <span class="summary">{e.summary}</span>
                  <span class="pill access a-{e.access}" title={e.access_words}>{accessLabel[e.access] ?? e.access}</span>
                </button>
                {#if open[k] && tries[k]}
                  {@const t = tries[k]}
                  <div class="body">
                    {#if e.about}<p>{e.about}</p>{/if}
                    <p class="muted small-text"><strong>Who:</strong> {e.access_words}</p>

                    <div class="cols">
                      <div>
                        {#if e.params.length}
                          <h4>Parameters</h4>
                          <table class="params">
                            <tbody>
                              {#each e.params as p}
                                <tr>
                                  <td class="mono">{p.name}<div class="muted small-text">{p.in === 'path' ? 'in the path' : 'query, optional'}</div></td>
                                  <td>{p.about}</td>
                                </tr>
                              {/each}
                            </tbody>
                          </table>
                        {/if}
                        {#if e.body !== null}
                          <h4>Send</h4>
                          {#if e.body_about}<p class="small-text">{e.body_about}</p>{/if}
                          <pre class="code">{layout(e.body)}</pre>
                        {/if}
                      </div>
                      <div>
                        <h4>Answer</h4>
                        <p class="small-text">{e.returns}</p>
                        {#if e.example !== null}<pre class="code">{layout(e.example)}</pre>{/if}
                      </div>
                    </div>

                    <div class="try">
                      <h4>Try it</h4>
                      {#if e.no_try}
                        <p class="muted small-text">Not from here: {e.no_try}</p>
                      {:else if no}
                        <p class="muted small-text">You can't: {no}</p>
                      {:else}
                        {#if e.params.length}
                          <div class="inputs">
                            {#each e.params as p}
                              <label class="field">
                                <span class="mono small-text">{p.name}</span>
                                <input class="mono" bind:value={t.params[p.name]} placeholder={p.in === 'query' ? '(not sent)' : ''} />
                              </label>
                            {/each}
                          </div>
                        {/if}
                        {#if e.body !== null}
                          <textarea class="mono" rows={Math.min(12, t.body.split('\n').length + 1)} bind:value={t.body} spellcheck="false" aria-label="Request body"></textarea>
                        {/if}
                        <div class="row" style="gap:10px;margin-top:10px;flex-wrap:wrap">
                          <button class={e.warn ? 'danger solid' : 'primary'} disabled={t.busy} onclick={() => send(e)}>{t.busy ? (e.path === '/stream' ? 'Listening…' : 'Sending…') : e.warn ? 'Send…' : 'Send'}</button>
                          <span class="mono small-text muted">{e.method} {url(e, t)}</span>
                        </div>
                        {#if e.warn}<p class="warn-text small-text">{e.warn}</p>{/if}
                        {#if t.error}<p class="error">{t.error}</p>{/if}
                        {#if t.result}
                          <div class="result">
                            <div class="row" style="gap:10px"><span class="status s-{statusTone(t.result.status)}">{t.result.status} {t.result.text}</span><span class="muted small-text">{t.result.ms} ms</span></div>
                            <pre class="code out">{t.result.body || '(empty)'}</pre>
                          </div>
                        {/if}
                      {/if}
                      <div class="curl">
                        <span class="muted small-text">The same with curl and a token:</span>
                        <div class="row" style="gap:8px;align-items:flex-start">
                          <pre class="code" style="flex:1;margin:0">{curl(e, t)}</pre>
                          <button class="small ghost" onclick={() => copy(curl(e, t))}>Copy</button>
                        </div>
                      </div>
                    </div>
                  </div>
                {/if}
              </div>
            {/each}
          </div>
        </section>
      {/each}
      {#if !shown.length}<div class="card muted">Nothing matches "{q}".</div>{/if}
    </div>
  </div>
{:else}
  <div class="card muted">Loading…</div>
{/if}

<style>
  .intro { margin-bottom: 18px; }
  .intro h1 { margin: 0 0 6px; }
  .intro .lead { max-width: 820px; }
  .layout { display: grid; grid-template-columns: 220px 1fr; gap: 24px; align-items: start; }
  aside { position: sticky; top: 76px; display: flex; flex-direction: column; gap: 10px; }
  aside nav { display: flex; flex-direction: column; }
  aside nav a { padding: 6px 10px; border-radius: 8px; color: var(--text); text-decoration: none; font-size: 0.92rem; display: flex; justify-content: space-between; }
  aside nav a:hover { background: var(--panel-2); }
  .search { width: 100%; }
  .content { min-width: 0; display: flex; flex-direction: column; gap: 22px; }
  section { scroll-margin-top: 76px; }
  h2.group { margin: 0 0 4px; font-size: 1.1rem; }
  .group-about { margin: 0 0 10px; font-size: 0.9rem; }
  .list { padding: 0; overflow: hidden; }
  .ep { border-top: 1px solid var(--line); scroll-margin-top: 76px; }
  .ep:first-child { border-top: none; }
  .head { all: unset; box-sizing: border-box; display: grid; grid-template-columns: 64px minmax(0, auto) 1fr auto; gap: 12px; align-items: center; width: 100%; padding: 11px 16px; cursor: pointer; }
  .head:hover, .ep.open .head { background: var(--panel-2); }
  .head:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .method { font-family: var(--mono); font-size: 0.74rem; font-weight: 700; text-align: center; padding: 3px 0; border-radius: 6px; }
  .m-get { background: var(--accent-soft); color: var(--accent); }
  .m-post { background: var(--on-soft); color: var(--on); }
  .m-put, .m-patch { background: var(--warn-soft); color: var(--warn); }
  .m-delete { background: var(--crit-soft); color: var(--crit); }
  .path { font-size: 0.88rem; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .summary { color: var(--muted); font-size: 0.9rem; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .access { font-size: 0.72rem; white-space: nowrap; }
  .a-public, .a-signed_in { background: var(--on-soft); color: var(--on); border-color: transparent; }
  .a-admin, .a-admin_or_certificate { background: var(--accent-soft); color: var(--accent); border-color: transparent; }
  .body { padding: 6px 16px 18px; border-top: 1px dashed var(--line); }
  .body p { margin: 10px 0; }
  h4 { margin: 14px 0 6px; font-size: 0.85rem; text-transform: uppercase; letter-spacing: 0.04em; color: var(--muted); }
  .cols { display: grid; grid-template-columns: 1fr 1fr; gap: 20px; }
  .params td { vertical-align: top; padding: 6px 10px 6px 0; font-size: 0.9rem; }
  .code { background: var(--panel-2); border: 1px solid var(--line); border-radius: 9px; padding: 9px 11px; font-family: var(--mono); font-size: 0.8rem; white-space: pre-wrap; overflow-wrap: anywhere; margin: 6px 0; }
  .out { max-height: 380px; overflow: auto; }
  .try { margin-top: 8px; border-top: 1px solid var(--line); }
  .inputs { display: flex; gap: 10px; flex-wrap: wrap; margin-bottom: 8px; }
  .inputs .field { margin: 0; display: flex; flex-direction: column; gap: 3px; }
  .inputs input { width: 12em; }
  textarea { font-family: var(--mono); font-size: 0.82rem; color: var(--text); background: var(--panel-2); border: 1px solid var(--line-2); border-radius: 9px; padding: 8px 11px; width: 100%; resize: vertical; }
  textarea:focus { outline: 2px solid var(--accent); outline-offset: 1px; }
  .result { margin-top: 12px; }
  .status { font-family: var(--mono); font-weight: 700; font-size: 0.85rem; padding: 2px 8px; border-radius: 6px; }
  .s-ok { background: var(--on-soft); color: var(--on); }
  .s-warn { background: var(--warn-soft); color: var(--warn); }
  .s-bad { background: var(--crit-soft); color: var(--crit); }
  .curl { margin-top: 14px; }
  .warn-text { color: var(--warn); margin: 8px 0 0; }
  @media (max-width: 900px) {
    .layout { grid-template-columns: 1fr; }
    aside { position: static; }
    aside nav { flex-direction: row; flex-wrap: wrap; gap: 4px; }
    .cols { grid-template-columns: 1fr; }
    .head { grid-template-columns: 58px 1fr auto; }
    .summary { grid-column: 1 / -1; white-space: normal; }
  }
</style>
