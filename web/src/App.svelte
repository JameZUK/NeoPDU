<script lang="ts">
  import { api } from './lib/api';
  import { live } from './lib/live.svelte';
  import { router, nav } from './lib/router.svelte';
  import { session } from './lib/session.svelte';
  import { sys } from './lib/system.svelte';
  import { mmss } from './lib/format';
  import { err } from './lib/forms';
  import Overlay from './components/Overlay.svelte';
  import Wordmark from './components/Wordmark.svelte';
  import Login from './pages/Login.svelte';
  import Dashboard from './pages/Dashboard.svelte';
  import OutletPage from './pages/OutletPage.svelte';
  import Events from './pages/Events.svelte';
  import Sensors from './pages/Sensors.svelte';
  import Settings from './pages/Settings.svelte';
  import About from './pages/About.svelte';
  import ApiPage from './pages/ApiPage.svelte';

  session.check();
  $effect(() => {
    if (session.me) { live.start(); sys.start(); }
    else { live.stop(); sys.stop(); }
  });

  let outletN = $derived(Number(router.path.match(/^\/outlets\/(\d+)$/)?.[1] ?? 0));
  let onNetwork = $derived(router.path === '/settings/network');
  let onFirmware = $derived(router.path === '/settings/firmware');

  async function silence() {
    try { await api.beeper('silence'); } catch (x) { err(x); }
  }

  async function logout() {
    try { await api.logout(); } catch { /* the session is gone either way */ }
    session.me = null;
    router.go('/');
  }

  const links = [
    { href: '/', label: 'Dashboard' },
    { href: '/sensors', label: 'Sensors' },
    { href: '/events', label: 'Events' },
    { href: '/settings', label: 'Settings' },
    { href: '/about', label: 'System' },
    { href: '/api-docs', label: 'API' },
  ];
  const active = (href: string) =>
    href === '/' ? router.path === '/' || router.path.startsWith('/outlets') : router.path.startsWith(href);
</script>

{#if !session.checked}
  <div></div>
{:else if !session.me}
  <Login />
{:else}
  <header>
    <div class="wrap bar">
      <a href="/" onclick={nav} class="brand">
        <img src="/favicon.svg" alt="" width="28" height="28" />
        <Wordmark />
        {#if sys.hostname}<span class="name">{sys.hostname}</span>{/if}
      </a>
      <nav>
        {#each links as l}
          <a href={l.href} onclick={nav} class:active={active(l.href)}>{l.label}</a>
        {/each}
      </nav>
      <div class="me">
        <span class="dot" class:on={live.connected && !live.stale} class:warn={live.stale}
          title={live.stale ? `No new readings for ${Math.round(live.age ?? 0)} s` : live.connected ? 'Live' : 'Reconnecting…'}></span>
        <span class="user">{session.me.user}</span>
        <button class="small ghost" onclick={logout}>Sign out</button>
      </div>
    </div>
  </header>
  {#if session.admin && sys.trialLeft !== null && !onNetwork}
    <div class="wrap trial">
      <div class="banner warn">
        <div class="msg"><strong>New network settings are on trial</strong>Keep them within {mmss(sys.trialLeft)}, or the PDU goes back to the previous ones (a restart before then does too).</div>
        <a href="/settings/network" onclick={nav}><button class="small">Review</button></a>
      </div>
    </div>
  {/if}
  {#if session.admin && sys.firmwareLeft !== null && !onFirmware}
    <div class="wrap trial">
      <div class="banner warn">
        <div class="msg"><strong>A new NeoPDU version is on trial</strong>Keep it within {mmss(sys.firmwareLeft)}, or the version before comes back by itself.</div>
        <a href="/settings/firmware" onclick={nav}><button class="small">Review</button></a>
      </div>
    </div>
  {/if}
  {#if live.refused}
    <div class="wrap trial">
      <div class="banner crit">
        <div class="msg"><strong>Outlet switching is off</strong>{live.refused.charAt(0).toUpperCase() + live.refused.slice(1)}.</div>
      </div>
    </div>
  {/if}
  {#if live.controller?.beeper.alarms.length}
    {@const b = live.controller.beeper}
    {@const loud = b.alarms.some((a) => !a.silenced)}
    <div class="wrap trial">
      <div class="banner" class:crit={loud} class:warn={!loud}>
        <div class="msg">
          <strong>{b.alarms.length === 1 ? 'Alarm' : `${b.alarms.length} alarms`}{b.on ? ': the PDU is beeping' : loud ? '' : ' (beeper silenced)'}</strong>
          {b.alarms.map((a) => a.message + (a.silenced && loud ? ' (silenced)' : '')).join('. ')}.
        </div>
        {#if loud && b.on && session.operates}<button class="small" onclick={silence}>Silence</button>{/if}
      </div>
    </div>
  {/if}
  {#if live.stale}
    <div class="wrap trial">
      <div class="banner warn">
        <div class="msg"><strong>No new readings for {Math.round(live.age ?? 0)} seconds</strong>The PDU is answering, but it hasn't read its relay boards since then: the outlet states and meters shown may be out of date. It restarts its relay engine by itself after a minute.</div>
      </div>
    </div>
  {/if}
  <main class="wrap">
    {#if outletN}
      <OutletPage n={outletN} />
    {:else if router.path === '/sensors'}
      <Sensors />
    {:else if router.path === '/events'}
      <Events />
    {:else if router.path.startsWith('/settings')}
      <Settings />
    {:else if router.path === '/about'}
      <About />
    {:else if router.path === '/api-docs'}
      <ApiPage />
    {:else}
      <Dashboard />
    {/if}
  </main>
{/if}
<Overlay />

<style>
  header { background: color-mix(in srgb, var(--panel) 88%, transparent); backdrop-filter: blur(8px); border-bottom: 1px solid var(--line); position: sticky; top: 0; z-index: 5; }
  .bar { display: grid; grid-template-columns: 1fr auto 1fr; align-items: center; gap: 16px; padding-top: 10px; padding-bottom: 10px; }
  .brand { display: flex; align-items: center; gap: 10px; color: var(--text); min-width: 0; text-decoration: none; }
  .brand .name { font-weight: 500; font-size: 0.95rem; color: var(--muted); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  nav { display: flex; gap: 2px; overflow-x: auto; }
  nav a { color: var(--muted); padding: 6px 13px; border-radius: 9px; white-space: nowrap; font-weight: 550; font-size: 0.93rem; text-decoration: none; }
  nav a:hover { color: var(--text); }
  nav a.active { color: var(--text); background: var(--panel-2); box-shadow: inset 0 0 0 1px var(--line); }
  .me { display: flex; gap: 10px; align-items: center; justify-content: flex-end; }
  .user { color: var(--muted); font-size: 0.9rem; }
  .trial { padding-bottom: 0; }
  @media (max-width: 720px) {
    .bar { grid-template-columns: 1fr auto; row-gap: 8px; }
    nav { grid-column: 1 / -1; grid-row: 2; }
    .user { display: none; }
  }
</style>
