<script lang="ts">
  import { api, type Role, type User } from '../../lib/api';
  import { err, outletsText, parseOutlets } from '../../lib/forms';
  import { session } from '../../lib/session.svelte';
  import { ui } from '../../lib/ui.svelte';

  let users = $state<User[]>([]);
  let editing = $state<{ name: string; role: Role; outlets: string; password: string } | null>(null);
  let nu = $state({ name: '', role: 'operator' as Role, outlets: '', password: '' });
  const load = () => api.users().then((u) => (users = u)).catch(err);
  $effect(() => { load(); });
  const roleText: Record<Role, string> = { admin: 'Administrator', operator: 'Operator', viewer: 'Viewer', certificate: 'Certificates only' };

  async function add(e: SubmitEvent) {
    e.preventDefault();
    try {
      await api.addUser({ name: nu.name, role: nu.role, outlets: nu.role === 'operator' ? parseOutlets(nu.outlets) : null, password: nu.password });
      ui.toast(`User ${nu.name} added`);
      nu = { name: '', role: 'operator', outlets: '', password: '' };
      await load();
    } catch (x) { err(x); }
  }
  async function saveEdit() {
    if (!editing) return;
    try {
      await api.patchUser(editing.name, {
        role: editing.role, outlets: editing.role === 'operator' ? parseOutlets(editing.outlets) : null,
        ...(editing.password ? { password: editing.password } : {}),
      });
      ui.toast(editing.password ? 'Saved (password changed)' : 'Saved');
      editing = null;
      await load();
    } catch (x) { err(x); }
  }
  /** For someone who has lost their phone and their recovery codes. */
  async function resetMfa(u: User) {
    if (!(await ui.confirm(`Turn off two-step sign-in for ${u.name}?`, {
      detail: 'Their password alone will sign them in, and they are signed out now. Do this only once you know it is them asking (they lost their authenticator and recovery codes). They can set it up again in My account.',
      confirm: 'Turn off', danger: true,
    }))) return;
    try { await api.resetUserMfa(u.name); ui.toast(`Two-step sign-in off for ${u.name}`); load(); } catch (x) { err(x); }
  }

  async function remove(u: User) {
    if (!(await ui.confirm(`Delete user ${u.name}?`, { detail: 'Their sessions end at once.', confirm: 'Delete', danger: true }))) return;
    try { await api.deleteUser(u.name); await load(); } catch (x) { err(x); }
  }
</script>

<div class="stack">
  <div class="card">
    <h2>Users</h2>
    <p class="lead">Viewers see everything but change nothing. Operators also switch outlets (all, or the ones listed). Administrators change settings too.</p>
    <table>
      <thead><tr><th>User</th><th>Role</th><th>Outlets</th><th></th></tr></thead>
      <tbody>
        {#each users as u}
          {#if editing?.name === u.name}
            <tr>
              <td><strong>{u.name}</strong></td>
              <td><select bind:value={editing.role} aria-label="Role"><option value="viewer">Viewer</option><option value="operator">Operator</option><option value="admin">Administrator</option></select></td>
              <td>{#if editing.role === 'operator'}<input placeholder="all" aria-label="Outlets" bind:value={editing.outlets} />{:else}<span class="muted">{editing.role === 'admin' ? 'all' : '—'}</span>{/if}</td>
              <td class="actions-cell">
                {#if editing.name === session.me?.user}
                  <span class="muted small-text">Your own password: in Account</span>
                {:else}
                  <input type="password" autocomplete="new-password" placeholder="new password (optional)" aria-label="New password" style="max-width:200px" bind:value={editing.password} />
                {/if}
                <button class="small primary" onclick={saveEdit}>Save</button>
                <button class="small ghost" onclick={() => (editing = null)}>Cancel</button>
              </td>
            </tr>
          {:else}
            <tr>
              <td><strong>{u.name}</strong>{#if u.name === session.me?.user}<span class="muted"> (you)</span>{/if}{#if u.mfa.length}<span class="pill on mfa" title={'Two-step sign-in: ' + u.mfa.map((m) => (m === 'totp' ? 'authenticator app' : 'passkey')).join(', ')}>2-step</span>{/if}</td>
              <td><span class="pill" class:accent={u.role === 'admin'}>{roleText[u.role]}</span></td>
              <td class="muted">{u.role === 'operator' ? outletsText(u.outlets) : u.role === 'admin' ? 'all' : '—'}</td>
              <td class="actions-cell">
                <button class="small" onclick={() => (editing = { name: u.name, role: u.role, outlets: u.outlets === null ? '' : outletsText(u.outlets), password: '' })}>Edit</button>
                {#if u.name !== session.me?.user && u.mfa.length}<button class="small ghost" onclick={() => resetMfa(u)}>Turn off 2-step</button>{/if}
                {#if u.name !== session.me?.user}<button class="small ghost danger" onclick={() => remove(u)}>Delete</button>{/if}
              </td>
            </tr>
          {/if}
        {/each}
      </tbody>
    </table>
  </div>
  <form class="card" onsubmit={add}>
    <h2 style="margin-bottom:14px">Add a user</h2>
    <div class="form-grid two">
      <div class="field"><label for="un">Name</label><input id="un" bind:value={nu.name} required pattern={'[A-Za-z0-9._\\-]{1,32}'} autocomplete="off" /></div>
      <div class="field"><label for="ur">Role</label><select id="ur" bind:value={nu.role}><option value="viewer">Viewer (read only)</option><option value="operator">Operator (switches outlets)</option><option value="admin">Administrator</option></select></div>
      {#if nu.role === 'operator'}<div class="field"><label for="uo">Outlets</label><input id="uo" placeholder="all" bind:value={nu.outlets} /><div class="help">Like 4-8 or 1, 3. Blank for all.</div></div>{/if}
      <div class="field"><label for="up">Password</label><input id="up" type="password" autocomplete="new-password" minlength="8" bind:value={nu.password} required /><div class="help">At least 8 characters.</div></div>
    </div>
    <div class="actions"><button class="primary">Add user</button></div>
  </form>
</div>

<style>
  .mfa { margin-left: 8px; font-size: 0.72rem; }
</style>
