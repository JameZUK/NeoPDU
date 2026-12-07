<script lang="ts">
  import { ui } from '../lib/ui.svelte';
  import { restart } from '../lib/restart.svelte';
  import { sys } from '../lib/system.svelte';
  let dlg: HTMLDialogElement | undefined = $state();
  let pw = $state('');
  $effect(() => { if (!ui.ask) pw = ''; });
  $effect(() => {
    if (ui.ask && dlg && !dlg.open) dlg.showModal();
    if (!ui.ask && dlg?.open) dlg.close();
  });
</script>

<dialog bind:this={dlg} onclose={() => ui.ask && ui.answer(false)}>
  {#if ui.ask}
    <h2>{ui.ask.message}</h2>
    {#if ui.ask.detail}<p class="muted" style="margin:8px 0 0">{ui.ask.detail}</p>{/if}
    {#if ui.ask.password}
      <form onsubmit={(e) => { e.preventDefault(); ui.answer(true, pw); }}>
        <div class="field" style="margin:16px 0 0">
          <label for="ask-pw">Your password</label>
          <!-- svelte-ignore a11y_autofocus -->
          <input id="ask-pw" type="password" autocomplete="current-password" bind:value={pw} required autofocus />
        </div>
        <div class="row" style="justify-content:flex-end;margin-top:20px">
          <button type="button" onclick={() => ui.answer(false)}>Cancel</button>
          <button class={ui.ask.danger ? 'danger solid' : 'primary'} disabled={!pw}>{ui.ask.confirm}</button>
        </div>
      </form>
    {:else}
      <div class="row" style="justify-content:flex-end;margin-top:20px">
        <button onclick={() => ui.answer(false)}>Cancel</button>
        <button class={ui.ask.danger ? 'danger solid' : 'primary'} onclick={() => ui.answer(true)}>{ui.ask.confirm}</button>
      </div>
    {/if}
  {/if}
</dialog>

{#if restart.active}
  <div class="restart" role="status">
    <div class="card">
      <div class="spinner" aria-hidden="true"></div>
      <h2>Restarting {sys.hostname ?? 'the PDU'}…</h2>
      <p class="muted">
        {#if restart.phase === 'stopping'}Saving state and stopping.{:else if restart.phase === 'down'}Waiting for it to come back (about 40 seconds).{:else}It's taking longer than usual.{/if}
        The outlets stay as they are.
      </p>
      {#if restart.newUrl}
        <p>With the new network settings it will be at <a href={restart.newUrl}>{restart.newUrl}</a>. Open it there and keep the settings within 10 minutes, or it goes back to the old ones.</p>
      {/if}
    </div>
  </div>
{/if}

<div class="toasts" aria-live="polite">
  {#each ui.toasts as t (t.id)}
    <div class="toast" class:err={t.kind === 'error'}>{t.text}</div>
  {/each}
</div>

<style>
  dialog { border: 1px solid var(--line); border-radius: var(--radius); background: var(--panel); color: var(--text); padding: 22px; width: min(440px, 92vw); box-shadow: var(--shadow); }
  dialog::backdrop { background: rgb(0 0 0 / 0.45); backdrop-filter: blur(2px); }
  .restart { position: fixed; inset: 0; z-index: 20; display: grid; place-items: center; padding: 16px; background: color-mix(in srgb, var(--bg) 82%, transparent); backdrop-filter: blur(4px); }
  .restart .card { width: min(460px, 100%); text-align: center; padding: 28px; }
  .restart h2 { margin: 16px 0 8px; }
  .restart p { margin: 0 0 10px; }
  .spinner { width: 34px; height: 34px; margin: 0 auto; border-radius: 50%; border: 3px solid var(--line-2); border-top-color: var(--accent); animation: spin 0.9s linear infinite; }
  @keyframes spin { to { transform: rotate(360deg); } }
  .toasts { position: fixed; bottom: 16px; right: 16px; left: 16px; display: flex; flex-direction: column; align-items: flex-end; gap: 8px; pointer-events: none; z-index: 30; }
  .toast { background: var(--text); color: var(--bg); padding: 10px 15px; border-radius: 10px; box-shadow: var(--shadow); max-width: 420px; pointer-events: auto; font-size: 0.92rem; }
  .toast.err { background: var(--crit); color: #fff; }
</style>
