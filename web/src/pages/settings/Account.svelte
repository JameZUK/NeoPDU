<script lang="ts">
  import { api } from '../../lib/api';
  import { err } from '../../lib/forms';
  import { session } from '../../lib/session.svelte';
  import { ui } from '../../lib/ui.svelte';
  import TwoStep from './TwoStep.svelte';

  let pw = $state({ current: '', next: '', again: '' });
  async function change(e: SubmitEvent) {
    e.preventDefault();
    if (pw.next !== pw.again) { ui.toast('The new passwords differ', 'error'); return; }
    try {
      await api.patchUser(session.me!.user, { password: pw.next, current_password: pw.current });
      pw = { current: '', next: '', again: '' };
      ui.toast('Password changed: sign in again');
      session.me = null;
    } catch (x) { err(x); }
  }
</script>

<div class="stack">
<form class="card" onsubmit={change} style="max-width:460px">
  <h2>Change your password</h2>
  <p class="lead">Signed in as <strong>{session.me?.user}</strong> ({session.me?.role}). Changing it signs you out everywhere.</p>
  <div class="field"><label for="pc">Current password</label><input id="pc" type="password" autocomplete="current-password" bind:value={pw.current} required /></div>
  <div class="field"><label for="pn">New password</label><input id="pn" type="password" autocomplete="new-password" minlength="8" bind:value={pw.next} required /><div class="help">At least 8 characters.</div></div>
  <div class="field"><label for="pa">New password again</label><input id="pa" type="password" autocomplete="new-password" bind:value={pw.again} required /></div>
  <div class="actions"><button class="primary">Change password</button></div>
</form>
<TwoStep />
</div>
