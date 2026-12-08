import { pduNow } from './clock';
export const amps = (a: number) => (a >= 10 ? a.toFixed(1) : a.toFixed(2)) + ' A';
export const watts = (w: number) => (w >= 1000 ? (w / 1000).toFixed(2) + ' kW' : Math.round(w) + ' W');
export const volts = (v: number) => Math.round(v) + ' V';
export const energy = (wh: number) =>
  wh >= 1_000_000 ? (wh / 1_000_000).toFixed(2) + ' MWh' : wh >= 1000 ? (wh / 1000).toFixed(2) + ' kWh' : wh.toFixed(1) + ' Wh';
export const pf = (p: number) => p.toFixed(2);
/** Energy for statistics: "850 Wh", "12.4 kWh", "1,204 kWh". */
export const kwh = (wh: number) =>
  wh < 1000 ? Math.round(wh) + ' Wh' : wh < 100_000 ? (wh / 1000).toFixed(wh < 10_000 ? 2 : 1) + ' kWh' : Math.round(wh / 1000).toLocaleString() + ' kWh';
/** Money in the PDU's currency ("£3.42"); a plain number without one. */
export function money(v: number, currency: string) {
  if (!currency) return v.toFixed(2);
  try { return new Intl.NumberFormat(undefined, { style: 'currency', currency }).format(v); } catch { return `${v.toFixed(2)} ${currency}`; }
}
/** A change as a signed percentage: "+12 %", "−3 %", "±0 %". */
export function change(f: number) {
  const p = Math.round(f * 100);
  return (p > 0 ? '+' : p < 0 ? '−' : '±') + Math.abs(p) + ' %';
}

/** A value and its unit, split (for a big number with a small unit). */
export function split(s: string): [string, string] {
  const i = s.lastIndexOf(' ');
  return i < 0 ? [s, ''] : [s.slice(0, i), s.slice(i + 1)];
}

export function time(t: number) {
  return new Date(t * 1000).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'medium' });
}
export function clock(t: number) {
  return new Date(t * 1000).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit', second: '2-digit' });
}
/** "Today", "Yesterday", or a date. */
export function day(t: number) {
  const d = new Date(t * 1000), now = new Date();
  const start = (x: Date) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const diff = Math.round((start(now) - start(d)) / 86_400_000);
  if (diff === 0) return 'Today';
  if (diff === 1) return 'Yesterday';
  return d.toLocaleDateString(undefined, { weekday: 'short', day: 'numeric', month: 'short', year: diff > 300 ? 'numeric' : undefined });
}
/** How long ago a time from the PDU was, by the PDU's clock (lib/clock.ts). */
export function ago(t: number | null) {
  if (!t) return 'never';
  return span(pduNow() - t) + ' ago';
}
/** A short duration: "45 s", "12 min", "3 h", "2 d". */
export function span(s: number) {
  s = Math.max(0, Math.round(s));
  if (s < 60) return `${s} s`;
  if (s < 3600) return `${Math.round(s / 60)} min`;
  if (s < 86400) return `${Math.round(s / 3600)} h`;
  return `${Math.round(s / 86400)} d`;
}
export function duration(s: number) {
  const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60);
  return d ? `${d} d ${h} h` : h ? `${h} h ${m} min` : `${m} min`;
}
export const mmss = (s: number) => `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, '0')}`;

/** Outlet numbers as ranges: [1,2,3,5] → "1–3, 5". */
export function outletList(ns: number[]) {
  const s = [...ns].sort((a, b) => a - b), out: string[] = [];
  for (let i = 0; i < s.length; ) {
    let j = i;
    while (j + 1 < s.length && s[j + 1] === s[j] + 1) j++;
    out.push(j - i >= 2 ? `${s[i]}–${s[j]}` : j > i ? `${s[i]}, ${s[j]}` : `${s[i]}`);
    i = j + 1;
  }
  return out.join(', ');
}
