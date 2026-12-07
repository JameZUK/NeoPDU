<script lang="ts">
  import { api, type Role, type Token } from '../../lib/api';
  import { err, outletsText, parseOutlets } from '../../lib/forms';
  import { time } from '../../lib/format';
  import { ui } from '../../lib/ui.svelte';

  let tokens = $state<Token[]>([]);
  let secret = $state('');
  let nt = $state({ name: '', role: 'operator' as Role, outlets: '' });
  const load = () => api.tokens().then((t) => (tokens = t)).catch(err);
  $effect(() => { load(); });

  async function add(e: SubmitEvent) {
    e.preventDefault();
    try {
      const r = await api.addToken({ name: nt.name, role: nt.role, outlets: nt.role === 'operator' ? parseOutlets(nt.outlets) : null });
      secret = r.secret;
      nt = { name: '', role: 'operator', outlets: '' };
      await load();
    } catch (x) { err(x); }
  }
  async function revoke(t: Token) {
    if (!(await ui.confirm(`Revoke the token "${t.name}"?`, { detail: 'Anything using it stops working at once.', confirm: 'Revoke', danger: true }))) return;
    try { await api.deleteToken(t.id); await load(); } catch (x) { err(x); }
  }
  async function copy() {
    try { await navigator.clipboard.writeText(secret); ui.toast('Copied'); } catch { ui.toast('Copy it by hand: the browser refused', 'error'); }
  }
</script>

<div class="stack">
  {#if secret}
    <div class="banner info">
      <div class="msg">
        <strong>New token: copy it now</strong>
        It isn't shown again. Send it as <span class="mono">Authorization: Bearer …</span>
        <input class="mono" readonly value={secret} style="margin-top:8px" onfocus={(e) => (e.currentTarget as HTMLInputElement).select()} />
      </div>
      <div class="row" style="gap:8px"><button class="primary" onclick={copy}>Copy</button><button class="ghost" onclick={() => (secret = '')}>Done</button></div>
    </div>
  {/if}
  <div class="card">
    <h2>API tokens</h2>
    <p class="lead">For scripts and other systems using the REST API without a password.</p>
    {#if tokens.length}
      <table>
        <thead><tr><th>Name</th><th>Access</th><th>Outlets</th><th>Created</th><th></th></tr></thead>
        <tbody>
          {#each tokens as t}
            <tr>
              <td><strong>{t.name}</strong> <span class="muted mono">{t.id}</span></td>
              <td><span class="pill">{t.role === 'viewer' ? 'Read only' : t.role === 'certificate' ? 'Certificates only' : 'Read and switch'}</span></td>
              <td class="muted">{t.role === 'operator' ? outletsText(t.outlets) : '—'}</td>
              <td class="muted">{time(t.created)}</td>
              <td class="actions-cell"><button class="small ghost danger" onclick={() => revoke(t)}>Revoke</button></td>
            </tr>
          {/each}
        </tbody>
      </table>
    {:else}
      <div class="empty">No tokens.</div>
    {/if}
  </div>
  <form class="card" onsubmit={add}>
    <h2 style="margin-bottom:14px">Create a token</h2>
    <div class="form-grid">
      <div class="field"><label for="tn">Name</label><input id="tn" placeholder="e.g. backup-script" bind:value={nt.name} required /></div>
      <div class="field"><label for="tr">Access</label><select id="tr" bind:value={nt.role}><option value="viewer">Read only</option><option value="operator">Read and switch</option><option value="certificate">Install HTTPS certificates only</option></select>{#if nt.role === 'certificate'}<div class="help">For an ACME client's deploy hook: it can install a certificate and do nothing else.</div>{/if}</div>
      {#if nt.role === 'operator'}<div class="field"><label for="to">Outlets</label><input id="to" placeholder="all" bind:value={nt.outlets} /><div class="help">Like 4-8 or 1, 3. Blank for all.</div></div>{/if}
    </div>
    <div class="actions"><button class="primary">Create</button></div>
  </form>
</div>
