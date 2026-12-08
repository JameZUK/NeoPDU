<script lang="ts">
  // The chart's range in figures: average, the lowest average (the always-on load), peak, energy and its cost.
  import type { Price, RangeStats } from '../lib/api';
  import { kwh, money, watts, split } from '../lib/format';

  let { r, price = null }: { r: RangeStats; price?: Price | null } = $props();
  let cells = $derived([
    { label: 'Average', v: r.avg_w !== null ? watts(r.avg_w) : '–', title: 'Average power over the range' },
    { label: 'Minimum', v: r.min_w !== null ? watts(r.min_w) : '–', title: 'The lowest average in the range: the load that never switches off' },
    { label: 'Peak', v: r.peak_w !== null ? watts(r.peak_w) : '–', title: 'The highest reading in the range' },
    { label: 'Energy', v: kwh(r.energy_wh), title: 'Energy used over the range', sub: r.cost !== null && price ? money(r.cost, price.currency) : null },
  ]);
</script>

<div class="range">
  {#each cells as c}
    {@const [num, u] = split(c.v)}
    <div class="stat" title={c.title}>
      <div class="label">{c.label}</div>
      <div class="value">{num}{#if u}<small>{u}</small>{/if}{#if c.sub}<span class="sub muted">{c.sub}</span>{/if}</div>
    </div>
  {/each}
  {#if r.coverage < 0.95}<div class="cov muted">Measured for {Math.round(r.coverage * 100)} % of this range.</div>{/if}
</div>

<style>
  .range { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 14px; margin-top: 14px; padding-top: 14px; border-top: 1px solid var(--line); }
  .value { font-size: 1.15rem; }
  .sub { font-size: 0.8rem; font-weight: 500; margin-left: 8px; }
  .cov { grid-column: 1 / -1; font-size: 0.8rem; margin-top: -6px; }
  @media (max-width: 560px) { .range { grid-template-columns: repeat(2, minmax(0, 1fr)); } }
</style>
