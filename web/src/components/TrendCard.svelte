<script lang="ts">
  // The last 30 days: energy per day, and in words: the change on the 24 hours and 7 days before, the trend,
  // and a 30-day month at the last week's rate. Or the last 12 months, per month, from the daily totals the PDU
  // keeps for a year.
  import { api, type Price, type SeriesStats } from '../lib/api';
  import { change, kwh, money, watts } from '../lib/format';
  import DailyBars from './DailyBars.svelte';

  let { s, timezone, price = null, which = 'inlet' }:
    { s: SeriesStats; timezone: string; price?: Price | null; which?: 'inlet' | number } = $props();
  let view = $state<'days' | 'months'>('days');
  // A year of daily totals, fetched when the months are first shown (and every hour after).
  let year = $state<number[][] | null>(null);
  $effect(() => {
    if (view !== 'months') return;
    const load = () => api.daily(366).then((d) => (year = which === 'inlet' ? d.inlet : (d.outlets[which - 1] ?? []))).catch(() => (year = []));
    load();
    const t = setInterval(load, 3_600_000);
    return () => clearInterval(t);
  });
  /** Daily totals as months, in the PDU's timezone: [first day, Wh, average W, share of the month's days with data]. */
  let months = $derived.by(() => {
    if (!year) return [];
    const key = (t: number) => {
      try { return new Intl.DateTimeFormat('en-CA', { year: 'numeric', month: '2-digit', timeZone: timezone }).format(t * 1000); }
      catch { return new Date(t * 1000).toISOString().slice(0, 7); }
    };
    const out = new Map<string, { t: number; wh: number; wsum: number; cov: number; n: number }>();
    for (const [t, wh, w, cov] of year) {
      const k = key(t), m = out.get(k) ?? { t, wh: 0, wsum: 0, cov: 0, n: 0 };
      m.wh += wh; m.wsum += w * cov; m.cov += cov; m.n++;
      out.set(k, m);
    }
    return [...out.entries()].sort().map(([k, m]) => {
      const [y, mo] = k.split('-').map(Number);
      const inMonth = new Date(Date.UTC(y, mo, 0)).getUTCDate();
      return [m.t, m.wh, m.cov ? m.wsum / m.cov : 0, Math.min(1, m.cov / inMonth)];
    }).slice(-12);
  });
  let days = $derived(view === 'days' ? (s.trend.days ?? []) : months);
  let total = $derived(days.reduce((sum, d) => sum + d[1], 0));
  /** ▲ ▼ ■: the direction, in text ink (more energy isn't necessarily wrong). */
  const dir = (f: number, flat: number) => (f > flat ? 'up' : f < -flat ? 'down' : 'flat');
  const mark = (d: string) => (d === 'up' ? '▲' : d === 'down' ? '▼' : '■');
  // The trend line's change over the 30 days. Steady: under 2 % of the average, or half a watt.
  let slope = $derived.by(() => {
    const m = s.trend.w_per_day;
    if (m === null) return null;
    const month = m * 30;
    const d = dir(month, Math.max(0.5, (s.compare.week.now_w ?? 0) * 0.02));
    const a = Math.abs(month);
    const w = a >= 10 ? String(Math.round(a)) : a.toFixed(1);
    return { d, word: d === 'flat' ? 'steady' : m > 0 ? 'rising' : 'falling', by: d === 'flat' ? null : `${m > 0 ? '+' : '−'}${w} W in 30 days` };
  });
  let comparisons = $derived([
    { label: 'On the 24 h before', c: s.compare.day },
    { label: 'On the 7 days before', c: s.compare.week },
  ]);
</script>

<div class="card trend">
  <div class="row spread head">
    <h3>{view === 'days' ? 'Last 30 days' : 'Last 12 months'}</h3>
    <div class="row">
      {#if days.length}<span class="muted small-text">{kwh(total)}{#if price}{' · '}{money((total / 1000) * price.per_kwh, price.currency)}{/if}</span>{/if}
      <div class="seg" role="group" aria-label="Period">
        <button class:active={view === 'days'} aria-pressed={view === 'days'} onclick={() => (view = 'days')}>30 days</button>
        <button class:active={view === 'months'} aria-pressed={view === 'months'} onclick={() => (view = 'months')}>12 months</button>
      </div>
    </div>
  </div>
  <div class="body">
    <div class="chart">
      {#if days.length}
        <DailyBars {days} {timezone} currency={price?.currency ?? ''} price={price?.per_kwh ?? null} period={view === 'days' ? 'day' : 'month'} />
      {:else}
        <div class="muted none">{view === 'months' && year === null ? 'Loading…' : 'No daily totals yet.'}</div>
      {/if}
    </div>
    <dl class="facts">
      {#each comparisons as { label, c }}
        <div>
          <dt>{label}</dt>
          <dd>
            {#if c.change !== null}
              <span class="arrow" aria-hidden="true">{mark(dir(c.change, 0.005))}</span><strong class="num">{change(c.change)}</strong>
              {#if c.now_w !== null}<span class="muted num">{' · avg '}{watts(c.now_w)}</span>{/if}
            {:else}<span class="muted">not enough data yet</span>{/if}
          </dd>
        </div>
      {/each}
      <div>
        <dt title="The straight line through the complete days">Trend, 30 days</dt>
        <dd>
          {#if slope}
            <span class="arrow" aria-hidden="true">{mark(slope.d)}</span><strong>{slope.word}</strong>{#if slope.by}<span class="muted num">{' · '}{slope.by}</span>{/if}
          {:else}<span class="muted">after a week of complete days</span>{/if}
        </dd>
      </div>
      {#if s.trend.year_kwh != null}
        <div>
          <dt title="The daily totals of the last 365 days">Last 365 days</dt>
          <dd>
            <strong class="num">{kwh(s.trend.year_kwh * 1000)}</strong>{#if s.trend.year_cost != null && price}<span class="muted num">{' · '}{money(s.trend.year_cost, price.currency)}</span>{/if}
            {#if s.trend.year_days !== undefined && s.trend.year_days < 365}<span class="muted small">{' · '}{s.trend.year_days} days measured</span>{/if}
          </dd>
        </div>
      {/if}
      <div>
        <dt title="A 30-day month at the average of the last 7 days">Projected month</dt>
        <dd>
          {#if s.trend.month_kwh !== null}
            <strong class="num">{kwh(s.trend.month_kwh * 1000)}</strong>{#if s.trend.month_cost !== null && price}<span class="muted num">{' · '}{money(s.trend.month_cost, price.currency)}</span>{/if}
          {:else}<span class="muted">not enough data yet</span>{/if}
        </dd>
      </div>
    </dl>
  </div>
  <p class="foot muted">Days and months are the PDU's ({timezone}). Comparisons use average power, so a gap in the data doesn't skew them{#if view === 'days'}; the dashed line is the trend over complete days{/if}.</p>
</div>

<style>
  .head { margin-bottom: 8px; gap: 10px; flex-wrap: wrap; }
  .head .row { gap: 12px; align-items: center; }
  .small { font-size: 0.8rem; }
  .body { display: flex; flex-direction: column; gap: 14px; }
  .facts { margin: 0; display: grid; grid-template-columns: repeat(auto-fit, minmax(170px, 1fr)); gap: 12px 18px;
    padding-top: 12px; border-top: 1px solid var(--line); }
  .facts dt { font-size: 0.72rem; text-transform: uppercase; letter-spacing: 0.04em; color: var(--muted); font-weight: 600; }
  .facts dd { margin: 2px 0 0; font-size: 0.95rem; }
  .arrow { font-size: 0.7rem; color: var(--muted); margin-right: 4px; vertical-align: 1px; }
  .none { height: 150px; display: grid; place-items: center; font-size: 0.9rem; }
  .foot { font-size: 0.76rem; margin: 10px 0 0; }
  @media (max-width: 560px) { .facts { grid-template-columns: 1fr 1fr; } }
</style>
