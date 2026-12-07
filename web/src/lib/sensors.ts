// External sensors: how they're named and shown (rust/pxd/src/sensors.rs).
import type { ContactType, Sensor, SensorKind, SensorStatus, Thresholds } from './api';

export const kindLabel: Record<SensorKind, string> = {
  temperature: 'Temperature', humidity: 'Humidity', air_pressure: 'Air pressure', air_flow: 'Air flow', contact: 'Contact',
};
export const contactLabel: Record<ContactType, string> = {
  contact: 'Dry contact', smoke: 'Smoke detector', water: 'Water detector', vibration: 'Vibration detector',
};
/** Decimals shown, a little finer than stock's (whole degrees, whole percent). */
const decimals: Record<SensorKind, number> = { temperature: 1, humidity: 1, air_pressure: 0, air_flow: 2, contact: 0 };

export function statusText(s: Sensor): string {
  switch (s.status) {
    case 'normal': return 'Normal';
    case 'below_lower_critical': return 'Below critical';
    case 'below_lower_warning': return 'Below warning';
    case 'above_upper_warning': return 'Above warning';
    case 'above_upper_critical': return 'Above critical';
    case 'alarm': return 'Alarm';
    case 'unavailable': return s.connected ? 'No reading' : 'Not connected';
  }
}

/** The pill and dot class for a status. */
export function tone(s: SensorStatus): string {
  if (s === 'alarm' || s.endsWith('critical')) return 'crit';
  if (s.endsWith('warning')) return 'warn';
  return s === 'normal' ? 'on' : '';
}

/** [number, unit] as shown; contacts give their input. */
export function reading(s: Sensor): [string, string] {
  if (s.kind === 'contact') return [s.input === 'open' ? 'Open' : s.input === 'closed' ? 'Closed' : '—', ''];
  if (s.value === null) return ['—', ''];
  return [s.value.toFixed(decimals[s.kind]), s.unit];
}

export const fmt = (kind: SensorKind, v: number, unit: string) => `${v.toFixed(decimals[kind])} ${unit}`;
export const fahrenheit = (c: number) => `${(c * 1.8 + 32).toFixed(1)} °F`;

/** "Normal 20–55 °C", from the warning thresholds (or the critical ones where a warning is off). */
export function normalRange(kind: SensorKind, t: Thresholds, unit: string): string | null {
  const lo = t.lower_warning ?? t.lower_critical;
  const hi = t.upper_warning ?? t.upper_critical;
  const d = decimals[kind];
  if (lo === null && hi === null) return null;
  if (lo === null) return `Normal up to ${hi!.toFixed(d)} ${unit}`;
  if (hi === null) return `Normal from ${lo.toFixed(d)} ${unit}`;
  return `Normal ${lo.toFixed(d)}–${hi.toFixed(d)} ${unit}`;
}

/** The tone a value has against the thresholds (what pxd's status would be, without hysteresis). */
function toneAt(t: Thresholds, x: number): string {
  if (t.upper_critical !== null && x >= t.upper_critical) return 'crit';
  if (t.upper_warning !== null && x >= t.upper_warning) return 'warn';
  if (t.lower_critical !== null && x <= t.lower_critical) return 'crit';
  if (t.lower_warning !== null && x <= t.lower_warning) return 'warn';
  return 'on';
}

/** A threshold bar: its zones (from, to, tone) and the value, as fractions of its length. */
export function bar(t: Thresholds, v: number | null): { zones: [number, number, string][]; at: number | null } {
  const th = [t.lower_critical, t.lower_warning, t.upper_warning, t.upper_critical].filter((x): x is number => x !== null);
  const marks = v === null ? th : [...th, v];
  if (!th.length) return { zones: [], at: null };
  let lo = Math.min(...marks), hi = Math.max(...marks);
  const pad = (hi - lo) * 0.18 || Math.max(1, Math.abs(hi) * 0.1);
  lo -= pad; hi += pad;
  const cuts = [lo, ...[...new Set(th)].sort((a, b) => a - b), hi];
  const f = (x: number) => (x - lo) / (hi - lo);
  const zones: [number, number, string][] = [];
  for (let i = 0; i + 1 < cuts.length; i++) {
    zones.push([f(cuts[i]), f(cuts[i + 1]), toneAt(t, (cuts[i] + cuts[i + 1]) / 2)]);
  }
  return { zones, at: v === null ? null : Math.min(1, Math.max(0, f(v))) };
}
