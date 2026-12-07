<script lang="ts">
  // About NeoPDU: the logo large over its code rain, then the build, the parts it's made of and the hardware
  // (GET /about, plus the UI's own build from vite.config.ts).
  import { api, type About, type AboutComponent } from '../lib/api';
  import { time } from '../lib/format';
  import CodeRain from './CodeRain.svelte';
  import Wordmark from './Wordmark.svelte';

  let { open = $bindable(false) }: { open?: boolean } = $props();
  let dlg: HTMLDialogElement | undefined = $state();
  let body: HTMLDivElement | undefined = $state();
  let a = $state<About | null>(null);
  let failed = $state('');

  $effect(() => {
    if (open && dlg && !dlg.open) {
      dlg.showModal();
      if (body) body.scrollTop = 0;
      if (!a) {
        failed = '';
        api.about().then((x) => (a = x)).catch((x) => (failed = x instanceof Error ? x.message : String(x)));
      }
    }
    if (!open && dlg?.open) dlg.close();
  });

  const ui = __UI_BUILD__;
  const uiPart: AboutComponent = {
    name: 'Web UI',
    version: ui.version,
    about: `This interface${ui.commit ? `, from commit ${ui.commit}${ui.modified ? ' with changes' : ''}` : ''}: Svelte ${ui.svelte}, built with Vite ${ui.vite}`,
    license: 'MIT OR Apache-2.0',
  };
  // The UI goes after pxd: the two halves of NeoPDU itself, then what they're built with and run on.
  let parts = $derived.by(() => {
    if (!a) return [];
    const i = a.components.findIndex((c) => c.name === 'pxd') + 1;
    return [...a.components.slice(0, i), uiPart, ...a.components.slice(i)];
  });

  const day = (t: number) =>
    new Date(t * 1000).toLocaleDateString(undefined, { day: 'numeric', month: 'long', year: 'numeric' });
  const size = (kb: number) => (kb >= 1024 ? `${+(kb / 1024).toFixed(1)} MB` : `${kb} KB`);
  // Where pxd runs from, named as the Firmware page names it (hw/install/pxd-run picks one).
  const place = (p: string): [string, boolean] =>
    p.startsWith('/tmp/') ? ['A new version on trial, from RAM', false]
    : p.startsWith('/flash/pxd/') ? ['The update kept in the flash', true]
    : p.startsWith('/flash/') ? ['The system image’s copy, on the flash', true]
    : ['The copy built into the kernel image', false];
</script>

<dialog
  bind:this={dlg}
  class="about"
  aria-labelledby="about-title"
  onclose={() => (open = false)}
  onclick={(e) => { if (e.target === dlg) open = false; }}
>
  <div class="hero">
    {#if open}<CodeRain />{/if}
    <div class="shade"></div>
    <div class="hero-inner">
      <img src="/favicon.svg" alt="The NeoPDU logo" width="120" height="120" />
      <div class="title">
        <h2 id="about-title"><Wordmark size="2.6rem" /></h2>
        <div class="tag">{a?.summary ?? 'Replacement firmware for the Raritan Dominion PX'}</div>
        {#if a}
          <div class="ver">
            {[`Version ${a.version}`, a.commit, a.commit_time && day(a.commit_time)].filter(Boolean).join(' · ')}
          </div>
        {/if}
      </div>
    </div>
    <button class="close" aria-label="Close" onclick={() => (open = false)}>✕</button>
  </div>

  <div class="body" bind:this={body}>
    {#if failed}
      <p class="error">Couldn't load the details: {failed}</p>
    {:else if !a}
      <p class="muted">Loading…</p>
    {:else}
      {#if a.simulated}
        <div class="banner info"><div class="msg">Simulator: the system's parts and the hardware below are a sample from a DPCR8A-16.</div></div>
      {/if}
      <dl class="kv">
        <dt>Author</dt>
        <dd>
          {a.author}{#if a.author_url}{' · '}<a href={a.author_url} target="_blank" rel="noopener noreferrer">{a.author_url.replace(/^https?:\/\//, '')}</a>{/if}
        </dd>
        <dt>Version</dt><dd>{a.version}</dd>
        <dt>Built from</dt>
        <dd>
          {#if a.commit}
            commit <span class="mono">{a.commit}</span>{#if a.commit_time}, {time(a.commit_time)}{/if}
            {#if a.modified}<span class="pill warn">with changes not yet committed</span>{/if}
          {:else}—{/if}
        </dd>
        <dt>Licence</dt><dd>{a.license}</dd>
        <dt>Running from</dt>
        <dd>
          {#if !a.install.pxd}—
          {:else}
            {@const [where, written] = place(a.install.pxd)}
            {where} (<span class="mono">{a.install.pxd}</span>){#if written && a.install.pxd_written}, written {time(a.install.pxd_written)}{/if}
          {/if}
        </dd>
        <dt>Kernel image</dt>
        <dd>{#if a.install.kernel_image_written}<span class="mono">/flash/uImage</span>, written {time(a.install.kernel_image_written)}{:else}—{/if}</dd>
      </dl>

      <h3>What it's made of</h3>
      <div class="scroll">
        <table>
          <thead><tr><th>Part</th><th>Version</th><th>What it does</th><th>Licence</th></tr></thead>
          <tbody>
            {#each parts as c}
              <tr>
                <td class="name">{c.name}</td>
                <td class="mono">{c.version ?? '—'}</td>
                <td>{c.about}</td>
                <td class="lic">{c.license}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>

      <h3>Hardware</h3>
      <dl class="kv">
        <dt>Board</dt><dd>{a.hardware.board ?? '—'}</dd>
        <dt>Processor</dt>
        <dd>{a.hardware.cpu ?? '—'}{#if a.hardware.bogomips}, {a.hardware.bogomips} BogoMIPS{/if}</dd>
        <dt>Memory</dt><dd>{a.hardware.memory_kb ? `${size(a.hardware.memory_kb)} for Linux` : '—'}</dd>
        <dt>Flash</dt><dd>{a.hardware.flash_kb ? size(a.hardware.flash_kb) : '—'}</dd>
      </dl>

      <p class="fine">
        NeoPDU isn't made or supported by Raritan; Raritan and Dominion are Raritan's trademarks.
      </p>
    {/if}
    <div class="row" style="justify-content:flex-end">
      <button onclick={() => (open = false)}>Close</button>
    </div>
  </div>
</dialog>

<style>
  dialog.about {
    padding: 0; border: 1px solid var(--line); border-radius: var(--radius); background: var(--panel); color: var(--text);
    width: min(780px, 96vw); max-height: 92vh; overflow: hidden; box-shadow: var(--shadow);
  }
  dialog.about[open] { display: flex; flex-direction: column; }
  dialog.about::backdrop { background: rgb(0 0 0 / 0.55); backdrop-filter: blur(2px); }

  .hero { position: relative; flex: none; min-height: 190px; background: #06120a; color: #e8ffee; overflow: hidden; --neo: #3dff74; }
  .shade { position: absolute; inset: 0; background: radial-gradient(ellipse 70% 90% at 32% 50%, rgb(6 18 10 / 0.92) 25%, rgb(6 18 10 / 0.55) 70%, rgb(6 18 10 / 0.35)); }
  .hero-inner { position: relative; display: flex; align-items: center; gap: 24px; padding: 34px 36px; }
  .hero-inner img { flex: none; filter: drop-shadow(0 0 18px rgb(61 255 116 / 0.35)); border-radius: 26px; }
  .title { min-width: 0; }
  .tag { margin-top: 10px; color: #b9d8c2; }
  .ver { margin-top: 6px; font: 0.88rem ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; color: #3dff74; opacity: 0.9; }
  .close { position: absolute; top: 12px; right: 12px; background: rgb(6 18 10 / 0.6); color: #e8ffee; border: 1px solid rgb(61 255 116 / 0.3); padding: 4px 10px; }

  .body { overflow: auto; padding: 22px 26px; display: flex; flex-direction: column; gap: 16px; }
  /* The body scrolls: its parts keep their height rather than shrinking to fit. */
  .body > * { flex: none; }
  h3 { margin-top: 6px; }
  .scroll { overflow-x: auto; }
  td.name { font-weight: 600; white-space: nowrap; }
  td.lic { color: var(--muted); font-size: 0.85rem; white-space: nowrap; }
  .pill { margin-left: 6px; }
  .fine { color: var(--muted); font-size: 0.82rem; margin: 0; }

  @media (max-width: 600px) {
    .hero { min-height: 0; }
    .hero-inner { gap: 14px; padding: 22px 52px 20px 18px; align-items: flex-start; }
    .hero-inner img { width: 64px; height: 64px; border-radius: 14px; }
    .hero-inner :global(.word) { font-size: 1.9rem !important; }
    .tag { margin-top: 6px; font-size: 0.9rem; }
    .ver { font-size: 0.78rem; }
    .body { padding: 18px; }
    td.lic, th:last-child { display: none; }
  }
</style>
