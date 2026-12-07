<script lang="ts">
  import { api, type Group } from '../../lib/api';
  import { err, same, parseOutlets } from '../../lib/forms';
  import { outletList } from '../../lib/format';
  import { ui } from '../../lib/ui.svelte';

  type G = { id: string; name: string; members: string };
  let groups = $state<G[]>([]);
  let base = $state<G[]>([]);
  let loaded = $state(false);
  let busy = $state(false);
  let dirty = $derived(loaded && !same(groups, base));
  const take = (gs: Group[]) => {
    groups = gs.map((g) => ({ id: g.id, name: g.name, members: outletList(g.members) }));
    base = groups.map((g) => ({ ...g }));
    loaded = true;
  };
  $effect(() => { api.groups().then(take).catch(err); });

  async function save() {
    busy = true;
    try {
      take(await api.putGroups(groups.filter((g) => g.name.trim()).map((g) => ({ ...(g.id ? { id: g.id } : {}), name: g.name.trim(), members: parseOutlets(g.members) ?? [] }))));
      ui.toast('Groups saved');
    } catch (x) { err(x); } finally { busy = false; }
  }
</script>

<div class="card">
  <h2>Outlet groups</h2>
  <p class="lead">
    Switch several outlets at once: from the dashboard, the API (<span class="mono">POST /api/v1/groups/<i>id</i>/actions</span>) and MQTT
    (<span class="mono">…/group/<i>id</i>/set</span>, and a switch in Home Assistant). Switching a group on follows the power-on order and delay.
    The ID is made from the name when the group is saved first, and stays when it's renamed, so automations keep working.
  </p>
  {#if loaded}
    {#if groups.length}
      <div class="glist">
        <span class="h">Name</span><span class="h">Outlets</span><span class="h">ID</span><span></span>
        {#each groups as g, i}
          <input placeholder="Name" aria-label="Group {i + 1} name" bind:value={g.name} />
          <input placeholder="e.g. 1-3, 5" aria-label="Group {i + 1} outlets" bind:value={g.members} />
          <span class="mono small-text" class:muted={!g.id}>{g.id || 'when saved'}</span>
          <button class="small ghost danger" onclick={() => (groups = groups.filter((_, j) => j !== i))}>Remove</button>
        {/each}
      </div>
    {:else}
      <div class="empty">No groups yet.</div>
    {/if}
    <div class="actions" style="margin-top:14px">
      <button onclick={() => (groups = [...groups, { id: '', name: '', members: '' }])}>Add a group</button>
      <button class="primary" disabled={busy || !dirty} onclick={save}>Save</button>
      {#if dirty}<button class="ghost" onclick={() => (groups = base.map((g) => ({ ...g })))}>Discard changes</button>{/if}
    </div>
  {/if}
</div>

<style>
  .glist { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1fr) minmax(5em, auto) auto; gap: 8px 10px; align-items: center; max-width: 760px; }
  .h { font-size: 0.84rem; font-weight: 550; color: var(--muted); }
</style>
