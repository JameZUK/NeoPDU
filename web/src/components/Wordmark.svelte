<script lang="ts">
  // The product name, as in the logo: "Neo" in the logo's green (--neo).
  let { size = '1.02rem' }: { size?: string } = $props();
</script>

<span class="word" style:font-size={size}><span class="neo">Neo</span>PDU</span>

<style>
  .word { font: 700 1em/1 ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; letter-spacing: -0.02em; white-space: nowrap; }
  .neo { color: var(--neo); }
</style>
