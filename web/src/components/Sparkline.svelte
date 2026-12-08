<script lang="ts">
  // A small time series: points [t, value] over a fixed window, so a short history sits at the right.
  // `max`: a scale shared with other sparklines (so they compare by eye); without it, its own.
  let { points, from, to, height = 34, color = 'var(--accent)', max: shared }:
    { points: number[][]; from: number; to: number; height?: number; color?: string; max?: number } = $props();
  const W = 240;
  const id = `sp${Math.random().toString(36).slice(2, 8)}`;
  let path = $derived.by(() => {
    const pts = points.filter((p) => p[0] >= from);
    if (pts.length < 2) return null;
    const max = (shared !== undefined ? Math.max(shared, 0.5) : Math.max(...pts.map((p) => p[1]), 0.5)) * 1.12;
    const xy = pts.map((p) => [((p[0] - from) / Math.max(1, to - from)) * W, height - 1.5 - (p[1] / max) * (height - 4)]);
    const line = xy.map(([x, y], i) => `${i ? 'L' : 'M'}${x.toFixed(1)},${y.toFixed(1)}`).join('');
    return { line, area: `${line}L${xy[xy.length - 1][0].toFixed(1)},${height}L${xy[0][0].toFixed(1)},${height}Z` };
  });
</script>

<svg viewBox="0 0 {W} {height}" preserveAspectRatio="none" style="width:100%;height:{height}px;display:block" aria-hidden="true">
  <defs>
    <linearGradient id={id} x1="0" x2="0" y1="0" y2="1">
      <stop offset="0" stop-color={color} stop-opacity="0.22" />
      <stop offset="1" stop-color={color} stop-opacity="0" />
    </linearGradient>
  </defs>
  {#if path}
    <path d={path.area} fill="url(#{id})" />
    <path d={path.line} fill="none" stroke={color} stroke-width="1.5" vector-effect="non-scaling-stroke" stroke-linejoin="round" />
  {:else}
    <line x1="0" x2={W} y1={height - 1.5} y2={height - 1.5} stroke="var(--line-2)" stroke-dasharray="3 4" vector-effect="non-scaling-stroke" />
  {/if}
</svg>
