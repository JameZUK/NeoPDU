<script lang="ts">
  // An outlet's less-used actions behind ⋯: Identify (or Stop), Cycle, and its page.
  import type { Outlet } from '../lib/api';
  import { identifyOutlet, switchOutlet } from '../lib/actions';
  import { session } from '../lib/session.svelte';
  import { router } from '../lib/router.svelte';

  let { o }: { o: Outlet } = $props();
  let open = $state(false);
  let root = $state<HTMLElement | null>(null);
  let can = $derived(session.canSwitch(o.n));

  $effect(() => {
    if (!open) return;
    const away = (e: Event) => { if (root && !root.contains(e.target as Node)) open = false; };
    const esc = (e: KeyboardEvent) => { if (e.key === 'Escape') { open = false; (root?.querySelector('.dots') as HTMLElement | null)?.focus(); } };
    document.addEventListener('pointerdown', away);
    document.addEventListener('keydown', esc);
    return () => { document.removeEventListener('pointerdown', away); document.removeEventListener('keydown', esc); };
  });
  const act = (f: () => void) => (e: Event) => { e.stopPropagation(); open = false; f(); };
</script>

<div class="menu" bind:this={root}>
  <button class="dots ghost" aria-label="More for outlet {o.n}" aria-haspopup="menu" aria-expanded={open}
    onclick={(e) => { e.stopPropagation(); open = !open; }} onkeydown={(e) => e.stopPropagation()}>
    <svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><circle cx="3" cy="8" r="1.5" /><circle cx="8" cy="8" r="1.5" /><circle cx="13" cy="8" r="1.5" /></svg>
  </button>
  {#if open}
    <div class="items" role="menu">
      {#if can}
        <button role="menuitem" onclick={act(() => identifyOutlet(o))}>
          {o.identify_until !== null ? 'Stop identifying' : 'Identify'}<small>{o.identify_until !== null ? 'its LED stops blinking' : 'blink its LED, to find it'}</small>
        </button>
        <button role="menuitem" disabled={!o.on || !!o.pending} onclick={act(() => switchOutlet(o, 'cycle'))}>
          Cycle<small>{o.on ? 'off, then on again' : 'it’s off'}</small>
        </button>
      {/if}
      <button role="menuitem" onclick={act(() => router.go(`/outlets/${o.n}`))}>Open<small>readings, history, settings</small></button>
    </div>
  {/if}
</div>

<style>
  .menu { position: relative; flex: none; }
  .dots { width: 28px; height: 28px; padding: 0; display: grid; place-items: center; border-radius: 8px; color: var(--muted); }
  .dots svg { fill: currentColor; }
  .dots:hover, .dots[aria-expanded='true'] { color: var(--text); background: var(--panel-2); }
  .items { position: absolute; right: 0; top: calc(100% + 4px); z-index: 20; min-width: 200px; padding: 5px;
    background: var(--panel); border: 1px solid var(--line); border-radius: 10px; box-shadow: var(--shadow); display: flex; flex-direction: column; }
  .items button { border: none; background: transparent; text-align: left; padding: 7px 10px; border-radius: 7px; font-size: 0.88rem;
    color: var(--text); display: flex; flex-direction: column; gap: 1px; }
  .items button small { color: var(--muted); font-size: 0.76rem; }
  .items button:hover:not(:disabled) { background: var(--panel-2); }
  .items button:disabled { opacity: 0.5; }
</style>
