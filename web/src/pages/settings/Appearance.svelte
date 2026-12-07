<script lang="ts">
  import { ui } from '../../lib/ui.svelte';
  const themes = [['auto', 'Match the system'], ['light', 'Light'], ['dark', 'Dark']] as const;
</script>

<div class="card">
  <h2>Theme</h2>
  <p class="lead">Stored in this browser only.</p>
  <div class="seg">
    {#each themes as [t, label]}
      <button class:active={ui.theme === t} onclick={() => ui.setTheme(t)}>{label}</button>
    {/each}
  </div>
</div>
