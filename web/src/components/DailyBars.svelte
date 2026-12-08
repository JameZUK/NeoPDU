<script lang="ts">
  // Energy per day or per month (the PDU's local days, in its timezone) as columns, with the least-squares
  // trend over the complete days. The period in progress, and periods with gaps in the data, are lighter.
  // days: [period start (local midnight), Wh, average W, coverage 0-1], oldest first.
  import { kwh, money, watts } from '../lib/format';

  let { days, timezone, currency = '', price = null, height = 150, period = 'day' }:
    { days: number[][]; timezone: string; currency?: string; price?: number | null; height?: number; period?: 'day' | 'month' } = $props();
  const PADL = 44, PADR = 6, PADT = 8, PADB = 22;
  let w = $state(0);
  let hover = $state<number | null>(null);

  function niceStep(max: number, n: number) {
    const raw = max / n, mag = 10 ** Math.floor(Math.log10(raw)), f = raw / mag;
    return (f <= 1 ? 1 : f <= 2 ? 2 : f <= 2.5 ? 2.5 : f <= 5 ? 5 : 10) * mag;
  }
  const date = (t: number, o: Intl.DateTimeFormatOptions) => {
    try { return new Date(t * 1000).toLocaleDateString(undefined, { ...o, timeZone: timezone }); }
    catch { return new Date(t * 1000).toLocaleDateString(undefined, o); }
  };

  /** The month (1-12) a time falls in, in the PDU's timezone. */
  const monthOf = (t: number) => {
    try { return Number(new Intl.DateTimeFormat('en-US', { month: 'numeric', timeZone: timezone }).format(t * 1000)); }
    catch { return new Date(t * 1000).getMonth() + 1; }
  };

  let d = $derived.by(() => {
    if (!days.length || w < 120) return null;
    const iw = w - PADL - PADR, ih = height - PADT - PADB;
    const kw = days.map((x) => x[1] / 1000);
    const peak = Math.max(...kw, 0.01);
    const kwUnit = peak >= 1;
    const scale = kwUnit ? 1 : 1000; // Wh on the axis when every day is under 1 kWh
    const ystep = niceStep(peak * scale, 3);
    const ymax = Math.ceil((peak * scale * 1.08) / ystep) * ystep;
    const slot = iw / days.length;
    const bw = Math.max(3, Math.min(24, slot - 2));
    const y = (v: number) => PADT + (1 - (v * scale) / ymax) * ih;
    const bars = days.map((x, i) => {
      const cx = PADL + slot * (i + 0.5);
      const top = y(x[1] / 1000), base = PADT + ih;
      const h = Math.max(0, base - top);
      const r = Math.min(4, h, bw / 2);
      // A column with a 4px rounded top, square at the baseline.
      const x0 = cx - bw / 2, x1 = cx + bw / 2;
      const path = h <= 0.5 ? '' : `M${x0},${base}V${top + r}Q${x0},${top} ${x0 + r},${top}H${x1 - r}Q${x1},${top} ${x1},${top + r}V${base}Z`;
      const partial = i === days.length - 1 || x[3] < 0.9;
      return { cx, path, partial, slot };
    });
    // The trend: least squares over the complete days (all but today, measured for at least 90 % of the day).
    const pts = days.map((x, i) => [i, x[1] / 1000, x[3]]).filter((p, i) => i < days.length - 1 && p[2] >= 0.9);
    let trend: string | null = null;
    if (period === 'day' && pts.length >= 7) {
      const n = pts.length, sx = pts.reduce((s, p) => s + p[0], 0), sy = pts.reduce((s, p) => s + p[1], 0);
      const sxx = pts.reduce((s, p) => s + p[0] * p[0], 0), sxy = pts.reduce((s, p) => s + p[0] * p[1], 0);
      const den = n * sxx - sx * sx;
      if (den) {
        const m = (n * sxy - sx * sy) / den, b = (sy - m * sx) / n;
        const a = pts[0][0], z = pts[pts.length - 1][0];
        trend = `M${PADL + slot * (a + 0.5)},${y(Math.max(0, m * a + b))}L${PADL + slot * (z + 0.5)},${y(Math.max(0, m * z + b))}`;
      }
    }
    const yt: { y: number; label: string }[] = [];
    for (let i = 0; i * ystep <= ymax + 1e-9; i++) yt.push({ y: PADT + (1 - (i * ystep) / ymax) * ih, label: `${+(i * ystep).toFixed(2)}` });
    // A date under every few columns, so the labels don't collide.
    const every = Math.max(1, Math.ceil(60 / slot));
    const xt = days.map((x, i) => ({ i, x: bars[i].cx, label: period === 'month'
      ? date(x[0], { month: 'short', year: i === 0 || monthOf(x[0]) === 1 ? '2-digit' : undefined })
      : date(x[0], { day: 'numeric', month: 'short' }) }))
      .filter((t) => (days.length - 1 - t.i) % every === 0);
    return { bars, trend, yt, xt, unit: kwUnit ? 'kWh' : 'Wh', base: PADT + ih };
  });

  function move(e: PointerEvent) {
    if (!d) return;
    const r = (e.currentTarget as SVGElement).getBoundingClientRect();
    const i = Math.floor((e.clientX - r.left - PADL) / d.bars[0].slot);
    hover = i >= 0 && i < days.length ? i : null;
  }
  let tip = $derived.by(() => {
    if (hover === null || !d) return null;
    const x = days[hover];
    return {
      x: d.bars[hover].cx,
      when: (period === 'month' ? date(x[0], { month: 'long', year: 'numeric' }) : date(x[0], { weekday: 'short', day: 'numeric', month: 'short' }))
        + (hover === days.length - 1 ? ' (so far)' : ''),
      energy: kwh(x[1]), avg: watts(x[2]),
      cost: price ? money((x[1] / 1000) * price, currency) : null,
      gaps: hover < days.length - 1 && x[3] < 0.9 ? `measured ${Math.round(x[3] * 100)} % of the ${period}` : null,
    };
  });
</script>

<div class="bars" bind:clientWidth={w} style="height:{height}px">
  {#if d}
    <svg width={w} {height} role="img" aria-label="Energy per {period}, last {days.length} {period}s"
      onpointermove={move} onpointerdown={move} onpointerleave={() => (hover = null)}>
      {#each d.yt as t, i}
        <line x1={PADL} x2={w - PADR} y1={t.y} y2={t.y} stroke="var(--line)" />
        <text x={PADL - 7} y={t.y + 4} text-anchor="end" class="tick">{t.label}{i === d.yt.length - 1 ? ` ${d.unit}` : ''}</text>
      {/each}
      {#each d.bars as b, i}
        {#if hover === i}<rect x={b.cx - b.slot / 2} y={8} width={b.slot} height={d.base - 8} fill="var(--panel-2)" />{/if}
        {#if b.path}<path d={b.path} fill="var(--accent)" opacity={b.partial ? 0.4 : 0.9} />{/if}
      {/each}
      {#if d.trend}<path d={d.trend} stroke="var(--text)" stroke-width="2" stroke-dasharray="5 4" fill="none" stroke-linecap="round" />{/if}
      {#each d.xt as t}<text x={t.x} y={height - 6} text-anchor="middle" class="tick">{t.label}</text>{/each}
    </svg>
    {#if tip}
      <div class="tip" style="{tip.x > w / 2 ? `right:${w - tip.x + 10}px` : `left:${tip.x + 10}px`}">
        <div class="muted">{tip.when}</div>
        <div><strong class="num">{tip.energy}</strong>{#if tip.cost}<span class="muted num">{' · '}{tip.cost}</span>{/if}</div>
        <div class="muted num">average {tip.avg}</div>
        {#if tip.gaps}<div class="muted small">{tip.gaps}</div>{/if}
      </div>
    {/if}
  {/if}
</div>

<style>
  .bars { position: relative; width: 100%; user-select: none; touch-action: pan-y; }
  svg { display: block; overflow: visible; }
  .tick { font-size: 11px; fill: var(--muted); font-variant-numeric: tabular-nums; }
  .tip { position: absolute; top: 0; display: flex; flex-direction: column; gap: 1px; white-space: nowrap; pointer-events: none; z-index: 2;
    background: var(--panel); border: 1px solid var(--line); box-shadow: var(--shadow); border-radius: 8px; padding: 6px 10px; font-size: 0.82rem; }
  .small { font-size: 0.75rem; }
</style>
