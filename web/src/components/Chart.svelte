<script lang="ts">
  // History chart: the average as a line over a min-max band, sized to its container, with round-number
  // ticks, time ticks on clock boundaries, gaps where there's no data, and a pointer readout.
  // points: [t, p_min, p_avg, p_max, i_avg, i_max]
  // stack (power only): series [t, W] drawn as stacked bands under the line, which is then the total.
  export type StackSeries = { key: string; label: string; color: string; points: number[][] };
  let { points, field = 'power', height = 220, stack = [] }:
    { points: number[][]; field?: 'power' | 'current'; height?: number; stack?: StackSeries[] } = $props();
  const PADL = 48, PADR = 10, PADT = 10, PADB = 26;
  let w = $state(0);
  let hover = $state<number | null>(null);

  const pick = (p: number[]) => (field === 'power' ? { lo: p[1], mid: p[2], hi: p[3] } : { lo: p[4], mid: p[4], hi: p[5] });
  const unit = $derived(field === 'power' ? 'W' : 'A');
  const fmtv = (v: number) => (field === 'power' ? (v >= 100 ? Math.round(v).toString() : v.toFixed(1)) : v.toFixed(2));
  let stacked = $derived(field === 'power' && stack.length > 0);

  function niceStep(max: number, n: number) {
    const raw = max / n, mag = 10 ** Math.floor(Math.log10(raw)), f = raw / mag;
    return (f <= 1 ? 1 : f <= 2 ? 2 : f <= 2.5 ? 2.5 : f <= 5 ? 5 : 10) * mag;
  }
  const STEPS = [300, 600, 900, 1800, 3600, 7200, 10800, 21600, 43200, 86400, 172800, 604800];
  /** A gap is more than three typical intervals without a point. */
  function gapOf(ts: number[]) {
    const diffs = ts.slice(1).map((t, i) => t - ts[i]).sort((a, b) => a - b);
    return 3 * (diffs[Math.floor(diffs.length / 2)] || 60);
  }

  // The stack on one time grid: every series' value at each time (0 where it has none), bottom first.
  let grid = $derived.by(() => {
    if (!stacked) return null;
    const ts = [...new Set(stack.flatMap((s) => s.points.map((p) => p[0])))].sort((a, b) => a - b);
    const vals = stack.map((s) => { const m = new Map(s.points.map((p) => [p[0], p[1]])); return ts.map((t) => m.get(t) ?? 0); });
    const tops = ts.map((_, i) => vals.reduce((sum, v) => sum + v[i], 0));
    return { ts, vals, tops };
  });

  let d = $derived.by(() => {
    if (points.length < 2 || w < 100) return null;
    const allT = grid ? [...points.map((p) => p[0]), ...grid.ts] : points.map((p) => p[0]);
    const t0 = Math.min(...allT), t1 = Math.max(...allT);
    const iw = w - PADL - PADR, ih = height - PADT - PADB;
    const peak = Math.max(...points.map((p) => pick(p).hi), ...(grid?.tops ?? []), field === 'power' ? 1 : 0.01);
    const ystep = niceStep(peak, height < 180 ? 3 : 4);
    const ymax = Math.ceil((peak * 1.05) / ystep) * ystep;
    const x = (t: number) => PADL + ((t - t0) / Math.max(1, t1 - t0)) * iw;
    const y = (v: number) => PADT + (1 - v / ymax) * ih;
    const gap = gapOf(points.map((p) => p[0]));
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
    // Stacked bands: each from the running total below it to its top, split where the grid has gaps.
    const bands: { color: string; area: string; edge: string }[] = [];
    if (grid && grid.ts.length > 1) {
      const sg = gapOf(grid.ts);
      const runs: number[][] = [];
      let run: number[] = [];
      grid.ts.forEach((t, i) => { if (i && t - grid.ts[i - 1] > sg) { runs.push(run); run = []; } run.push(i); });
      runs.push(run);
      const below = grid.ts.map(() => 0);
      stack.forEach((s, k) => {
        let area = '', edge = '';
        for (const r of runs) {
          if (r.length < 2) continue;
          const top = r.map((i) => [x(grid.ts[i]), y(below[i] + grid.vals[k][i])]);
          const bot = r.map((i) => [x(grid.ts[i]), y(below[i])]).reverse();
          const pts = (a: number[][], first: string) => a.map(([px, py], j) => `${j ? 'L' : first}${px.toFixed(1)},${py.toFixed(1)}`).join('');
          area += pts(top, 'M') + pts(bot, 'L') + 'Z';
          edge += pts(top, 'M');
        }
        grid.ts.forEach((_, i) => (below[i] += grid.vals[k][i]));
        bands.push({ color: s.color, area, edge });
      });
    }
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
    return { line, band, bands, x, y, yt, xt, iw };
  });

  /** The point nearest the pointer: on the stack's grid when there is one, else on the line. */
  function move(e: PointerEvent) {
    if (!d) return;
    const r = (e.currentTarget as SVGElement).getBoundingClientRect();
    const px = e.clientX - r.left;
    const ts = grid && grid.ts.length > 1 ? grid.ts : points.map((p) => p[0]);
    let best = 0, bd = Infinity;
    ts.forEach((t, i) => { const dd = Math.abs(d!.x(t) - px); if (dd < bd) { bd = dd; best = i; } });
    hover = best;
  }
  const when = (t: number) => new Date(t * 1000).toLocaleString(undefined, { weekday: 'short', day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' });
  let tip = $derived.by(() => {
    if (hover === null || !d) return null;
    if (grid && grid.ts.length > 1) {
      const t = grid.ts[hover];
      if (t === undefined) return null;
      // The line's point nearest this time, for the total.
      let near: number[] | null = null, nd = Infinity;
      for (const p of points) { const dd = Math.abs(p[0] - t); if (dd < nd) { nd = dd; near = p; } }
      const rows = stack.map((s, k) => ({ label: s.label, color: s.color, v: grid!.vals[k][hover!] }))
        .filter((r) => r.v >= 0.05).sort((a, b) => b.v - a.v);
      return {
        x: d.x(t), y: d.y(grid.tops[hover]), when: when(t),
        value: near && nd <= 3600 ? `${fmtv(pick(near).mid)} ${unit}` : '', range: '', rows,
      };
    }
    const p = points[hover];
    if (!p) return null;
    const v = pick(p);
    return {
      x: d.x(p[0]), y: d.y(v.mid), when: when(p[0]),
      value: `${fmtv(v.mid)} ${unit}`,
      range: field === 'power' ? (v.hi - v.lo >= 0.05 ? `${fmtv(v.lo)}–${fmtv(v.hi)} ${unit}` : '') : `peak ${fmtv(v.hi)} ${unit}`,
      rows: [] as { label: string; color: string; v: number }[],
    };
  });
</script>

<div class="chart" bind:clientWidth={w} style="height:{height}px">
  {#if d}
    <svg width={w} {height} role="img" aria-label="{field} history{stacked ? ', with each outlet stacked' : ''}"
      onpointermove={move} onpointerdown={move} onpointerleave={() => (hover = null)}>
      {#each d.yt as t, i}
        <line x1={PADL} x2={w - PADR} y1={t.y} y2={t.y} stroke="var(--line)" stroke-dasharray={i ? '3 4' : undefined} />
        <text x={PADL - 8} y={t.y + 4} text-anchor="end" class="tick">{t.label}{i === d.yt.length - 1 ? ` ${unit}` : ''}</text>
      {/each}
      {#each d.xt as t}
        <line x1={t.x} x2={t.x} y1={height - PADB} y2={height - PADB + 4} stroke="var(--line-2)" />
        <text x={t.x} y={height - 7} text-anchor="middle" class="tick">{t.label}</text>
      {/each}
      {#if stacked}
        {#each d.bands as b}
          <path d={b.area} fill={b.color} opacity="0.78" />
        {/each}
        <!-- The surface gap between bands. -->
        {#each d.bands as b}
          <path d={b.edge} fill="none" stroke="var(--panel)" stroke-width="1.5" stroke-linejoin="round" />
        {/each}
        <path d={d.line} fill="none" stroke="var(--text)" stroke-width="2" stroke-linejoin="round" stroke-linecap="round" />
      {:else}
        <path d={d.band} fill="var(--accent)" opacity="0.14" />
        <path d={d.line} fill="none" stroke="var(--accent)" stroke-width="1.8" stroke-linejoin="round" />
      {/if}
      {#if tip}
        <line x1={tip.x} x2={tip.x} y1={PADT} y2={height - PADB} stroke="var(--muted)" stroke-dasharray="3 3" />
        <circle cx={tip.x} cy={tip.y} r="4.5" fill={stacked ? 'var(--text)' : 'var(--accent)'} stroke="var(--panel)" stroke-width="2" />
      {/if}
    </svg>
    {#if tip}
      {#if tip.rows.length || stacked}
        <div class="tip list" style="{tip.x > w / 2 ? `right:${w - tip.x + 12}px` : `left:${tip.x + 12}px`}">
          <div class="muted">{tip.when}</div>
          {#if tip.value}<div class="row total"><span>Total</span><strong class="num">{tip.value}</strong></div>{/if}
          {#each tip.rows.slice(0, 8) as r}
            <div class="row"><span><i style="background:{r.color}"></i>{r.label}</span><span class="num">{fmtv(r.v)} {unit}</span></div>
          {/each}
          {#if tip.rows.length > 8}<div class="muted small">and {tip.rows.length - 8} more</div>{/if}
        </div>
      {:else}
        <div class="tip" style="left:{Math.min(Math.max(tip.x, 80), w - 80)}px">
          <span class="muted">{tip.when}</span>
          <strong class="num">{tip.value}</strong>{#if tip.range}<span class="muted num">{tip.range}</span>{/if}
        </div>
      {/if}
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
    background: var(--panel); border: 1px solid var(--line); box-shadow: var(--shadow); border-radius: 8px; padding: 4px 10px; font-size: 0.82rem; pointer-events: none; z-index: 2; }
  .tip.list { top: 0; transform: none; flex-direction: column; align-items: stretch; gap: 2px; min-width: 170px; padding: 7px 10px; }
  .tip .row { display: flex; justify-content: space-between; gap: 14px; }
  .tip .row.total { font-weight: 600; border-bottom: 1px solid var(--line); padding-bottom: 3px; margin-bottom: 2px; }
  .tip .row span:first-child { display: inline-flex; align-items: center; gap: 7px; overflow: hidden; text-overflow: ellipsis; max-width: 160px; }
  .tip i { width: 9px; height: 9px; border-radius: 3px; flex: none; }
  .tip .small { font-size: 0.75rem; }
  .none { height: 100%; display: grid; place-items: center; font-size: 0.9rem; }
</style>
