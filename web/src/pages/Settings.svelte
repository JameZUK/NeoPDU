<script lang="ts">
  import type { Component } from 'svelte';
  import { router, nav } from '../lib/router.svelte';
  import { session } from '../lib/session.svelte';
  import { sys } from '../lib/system.svelte';
  import General from './settings/General.svelte';
  import Groups from './settings/Groups.svelte';
  import Network from './settings/Network.svelte';
  import Mqtt from './settings/Mqtt.svelte';
  import Users from './settings/Users.svelte';
  import Tokens from './settings/Tokens.svelte';
  import Ssh from './settings/Ssh.svelte';
  import Certificate from './settings/Certificate.svelte';
  import Import from './settings/Import.svelte';
  import Backup from './settings/Backup.svelte';
  import Firmware from './settings/Firmware.svelte';
  import Notifications from './settings/Notifications.svelte';
  import Account from './settings/Account.svelte';
  import Appearance from './settings/Appearance.svelte';

  type Item = { id: string; label: string; admin: boolean; c: Component };
  const sections: { group: string; items: Item[] }[] = [
    { group: 'This PDU', items: [
      { id: 'general', label: 'General', admin: true, c: General },
      { id: 'groups', label: 'Outlet groups', admin: true, c: Groups },
      { id: 'network', label: 'Network', admin: true, c: Network },
    ] },
    { group: 'Integrations', items: [
      { id: 'home-assistant', label: 'Home Assistant', admin: true, c: Mqtt },
      { id: 'notifications', label: 'Syslog and email', admin: true, c: Notifications },
    ] },
    { group: 'Access', items: [
      { id: 'users', label: 'Users', admin: true, c: Users },
      { id: 'tokens', label: 'API tokens', admin: true, c: Tokens },
      { id: 'certificate', label: 'HTTPS certificate', admin: true, c: Certificate },
      { id: 'ssh', label: 'SSH and console', admin: true, c: Ssh },
    ] },
    { group: 'Maintenance', items: [
      { id: 'firmware', label: 'Firmware', admin: true, c: Firmware },
      { id: 'backup', label: 'Backup and restore', admin: true, c: Backup },
      { id: 'import', label: 'Import stock settings', admin: true, c: Import },
    ] },
    { group: 'You', items: [
      { id: 'account', label: 'My account', admin: false, c: Account },
      { id: 'appearance', label: 'Appearance', admin: false, c: Appearance },
    ] },
  ];
  let visible = $derived(
    sections.map((g) => ({ ...g, items: g.items.filter((i) => !i.admin || session.admin) })).filter((g) => g.items.length),
  );
  let id = $derived(router.path.split('/')[2] ?? '');
  let current = $derived(visible.flatMap((g) => g.items).find((i) => i.id === id) ?? visible[0].items[0]);
</script>

<div class="settings">
  <aside>
    <h1>Settings</h1>
    <nav aria-label="Settings sections">
      {#each visible as g}
        <div class="group">{g.group}</div>
        {#each g.items as i}
          <a href="/settings/{i.id}" onclick={nav} class:active={i === current}>
            {i.label}
            {#if i.id === 'network' && sys.trialLeft !== null}<span class="dot warn" title="Settings on trial"></span>{/if}
          </a>
        {/each}
      {/each}
    </nav>
  </aside>
  <section>
    <h1 class="title">{current.label}</h1>
    {#key current.id}<current.c />{/key}
  </section>
</div>

<style>
  .settings { display: grid; grid-template-columns: 210px minmax(0, 1fr); gap: 28px; align-items: start; }
  aside { position: sticky; top: 76px; }
  aside h1 { margin-bottom: 14px; }
  nav { display: flex; flex-direction: column; gap: 1px; }
  .group { font-size: 0.72rem; font-weight: 650; text-transform: uppercase; letter-spacing: 0.06em; color: var(--muted); margin: 14px 10px 4px; }
  .group:first-child { margin-top: 0; }
  nav a { display: flex; align-items: center; justify-content: space-between; color: var(--text); padding: 6px 10px; border-radius: 8px; font-size: 0.93rem; text-decoration: none; }
  nav a:hover { background: var(--panel-2); }
  nav a.active { background: var(--accent-soft); color: var(--accent); font-weight: 600; }
  .title { font-size: 1.25rem; margin: 4px 0 16px; }
  @media (max-width: 820px) {
    .settings { grid-template-columns: 1fr; gap: 6px; }
    aside { position: static; }
    nav { flex-direction: row; overflow-x: auto; gap: 4px; padding-bottom: 6px; }
    .group { display: none; }
    nav a { white-space: nowrap; border: 1px solid var(--line); }
    .title { display: none; }
  }
</style>
