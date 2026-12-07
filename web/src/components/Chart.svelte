<script lang="ts">
  // History chart: the average as a line over a min-max band, sized to its container, with round-number
  // ticks, time ticks on clock boundaries, gaps where there's no data, and a pointer readout.
  // points: [t, p_min, p_avg, p_max, i_avg, i_max]
  let { points, field = 'power', height = 220 }: { points: number[][]; field?: 'power' | 'current'; height?: number } = $props();
  const PADL = 48, PADR = 10, PADT = 10, PADB = 26;
  let w = $state(0);
  let hover = $state<number | null>(null);

  const pick = (p: number[]) => (field === 'power' ? { lo: p[1], mid: p[2], hi: p[3] } : { lo: p[4], mid: p[4], hi: p[5] });
  const unit = $derived(field === 'power' ? 'W' : 'A');
  const fmtv = (v: number) => (field === 'power' ? (v >= 100 ? Math.round(v).toString() : v.toFixed(1)) : v.toFixed(2));

  function niceStep(max: number, n: number) {
    const raw = max / n, mag = 10 ** Math.floor(Math.log10(raw)), f = raw / mag;
    return (f <= 1 ? 1 : f <= 2 ? 2 : f <= 2.5 ? 2.5 : f <= 5 ? 5 : 10) * mag;
  }
  const STEPS = [300, 600, 900, 1800, 3600, 7200, 10800, 21600, 43200, 86400, 172800, 604800];

  let d = $derived.by(() => {
    if (points.length < 2 || w < 100) return null;
    const t0 = points[0][0], t1 = points[points.length - 1][0];
    const iw = w - PADL - PADR, ih = height - PADT - PADB;
    const peak = Math.max(...points.map((p) => pick(p).hi), field === 'power' ? 1 : 0.01);
    const ystep = niceStep(peak, height < 180 ? 3 : 4);
    const ymax = Math.ceil((peak * 1.05) / ystep) * ystep;
    const x = (t: number) => PADL + ((t - t0) / Math.max(1, t1 - t0)) * iw;
    const y = (v: number) => PADT + (1 - v / ymax) * ih;
    // A gap is more than three typical intervals without a point.
    const diffs = points.slice(1).map((p, i) => p[0] - points[i][0]).sort((a, b) => a - b);
    const gap = 3 * (diffs[Math.floor(diffs.length / 2)] || 60);
    let line = '', band = '';
    let seg: number[][] = [];
    const flush = () => {
      if (!seg.length) return;
      line += seg.map((p, i) => `${i ? 'L' : 'M'}${x(p[0]).toFixed(1)},${y(pick(p).mid).toFixed(1)}`).join('');
      band += seg.map((p, i) => `${i ? 'L' : 'M'}${x(p[0]).toFixed(1)},${y(pick(p).hi).toFixed(1)}`).join('')
        + [...seg].reverse().map((p) => `L${x(p[0]).toFixed(1)},${y(pick(p).lo).toFixed(1)}`).join('') + 'Z';
      seg = [];
    };
    points.forEach((p, i) => { if (i && p[0] - points[i - 1][0] > gap) flush(); seg.push(p); });
    flush();
    const dec = Math.max(0, -Math.floor(Math.log10(ystep) + 1e-9) + (ystep / 10 ** Math.floor(Math.log10(ystep)) === 2.5 ? 1 : 0));
    const yt: { y: number; label: string }[] = [];
    for (let i = 0; i * ystep <= ymax + 1e-9; i++) yt.push({ y: y(i * ystep), label: (i * ystep).toFixed(dec) });
    // Time ticks: the smallest clock-aligned step that leaves ~90 px per label.
    const span = t1 - t0;
    const step = STEPS.find((s) => (span / s) * 90 <= iw) ?? 604800;
    const tz = new Date().getTimezoneOffset() * 60;
    const daily = step >= 86400;
    const fmt = (t: number) => new Date(t * 1000).toLocaleString(undefined, daily
      ? { weekday: span <= 8 * 86400 ? 'short' : undefined, day: 'numeric', month: 'short' }
      : { hour: '2-digit', minute: '2-digit' });
    const xt: { x: number; label: string }[] = [];
    for (let t = Math.ceil((t0 - tz) / step) * step + tz; t <= t1; t += step) {
      const px = x(t);
      if (px > PADL + 18 && px < w - PADR - 18) xt.push({ x: px, label: fmt(t) });
    }
    return { line, band, x, y, yt, xt, iw };
  });

  function move(e: PointerEvent) {
    if (!d) return;
    const r = (e.currentTarget as SVGElement).getBoundingClientRect();
    const px = e.clientX - r.left;
    let best = 0, bd = Infinity;
    points.forEach((p, i) => { const dd = Math.abs(d!.x(p[0]) - px); if (dd < bd) { bd = dd; best = i; } });
    hover = best;
  }
  let tip = $derived.by(() => {
    if (hover === null || !d || !points[hover]) return null;
    const p = points[hover], v = pick(p);
    return {
      x: d.x(p[0]), y: d.y(v.mid),
      when: new Date(p[0] * 1000).toLocaleString(undefined, { weekday: 'short', day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' }),
      value: `${fmtv(v.mid)} ${unit}`,
      range: field === 'power' ? (v.hi - v.lo >= 0.05 ? `${fmtv(v.lo)}–${fmtv(v.hi)} ${unit}` : '') : `peak ${fmtv(v.hi)} ${unit}`,
    };
  });
</script>

<div class="chart" bind:clientWidth={w} style="height:{height}px">
  {#if d}
    <svg width={w} {height} role="img" aria-label="{field} history"
      onpointermove={move} onpointerdown={move} onpointerleave={() => (hover = null)}>
      {#each d.yt as t, i}
        <line x1={PADL} x2={w - PADR} y1={t.y} y2={t.y} stroke="var(--line)" stroke-dasharray={i ? '3 4' : undefined} />
        <text x={PADL - 8} y={t.y + 4} text-anchor="end" class="tick">{t.label}{i === d.yt.length - 1 ? ` ${unit}` : ''}</text>
      {/each}
      {#each d.xt as t}
        <line x1={t.x} x2={t.x} y1={height - PADB} y2={height - PADB + 4} stroke="var(--line-2)" />
        <text x={t.x} y={height - 7} text-anchor="middle" class="tick">{t.label}</text>
      {/each}
      <path d={d.band} fill="var(--accent)" opacity="0.14" />
      <path d={d.line} fill="none" stroke="var(--accent)" stroke-width="1.8" stroke-linejoin="round" />
      {#if tip}
        <line x1={tip.x} x2={tip.x} y1={PADT} y2={height - PADB} stroke="var(--muted)" stroke-dasharray="3 3" />
        <circle cx={tip.x} cy={tip.y} r="4.5" fill="var(--accent)" stroke="var(--panel)" stroke-width="2" />
      {/if}
    </svg>
    {#if tip}
      <div class="tip" style="left:{Math.min(Math.max(tip.x, 80), w - 80)}px">
        <span class="muted">{tip.when}</span>
        <strong class="num">{tip.value}</strong>{#if tip.range}<span class="muted num">{tip.range}</span>{/if}
      </div>
    {/if}
  {:else if points.length < 2}
    <div class="none muted">Not enough history yet: a point is added every minute.</div>
  {/if}
</div>

<style>
  .chart { position: relative; width: 100%; user-select: none; touch-action: pan-y; }
  svg { display: block; overflow: visible; }
  .tick { font-size: 11px; fill: var(--muted); font-variant-numeric: tabular-nums; }
  .tip { position: absolute; top: -6px; transform: translate(-50%, -100%); display: flex; gap: 8px; align-items: baseline; white-space: nowrap;
    background: var(--panel); border: 1px solid var(--line); box-shadow: var(--shadow); border-radius: 8px; padding: 4px 10px; font-size: 0.82rem; pointer-events: none; }
  .none { height: 100%; display: grid; place-items: center; font-size: 0.9rem; }
</style>
