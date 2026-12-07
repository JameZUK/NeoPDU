<script lang="ts">
  // A critical outlet (its settings): never switched off, only cycled.
  let { text = false }: { text?: boolean } = $props();
  const why = 'Critical outlet: only cycled, never switched off';
</script>

<span class="critical" title={why} aria-label={text ? undefined : why}>
  <svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true">
    <rect x="3" y="7" width="10" height="7" rx="1.5" fill="currentColor" />
    <path d="M5.2 7V5.2a2.8 2.8 0 0 1 5.6 0V7" fill="none" stroke="currentColor" stroke-width="1.6" />
  </svg>
  {#if text}<span>Critical: only cycled</span>{/if}
</span>

<style>
  .critical { display: inline-flex; align-items: center; gap: 5px; color: var(--muted); font-size: 0.84rem; vertical-align: -1px; }
</style>
