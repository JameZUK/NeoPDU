import { ApiError } from './api';
import { ui } from './ui.svelte';
import { outletList } from './format';

export const err = (e: unknown) => ui.toast(e instanceof ApiError ? e.message : 'Request failed', 'error');
export const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
export const outletsText = (o: number[] | null) => (o === null ? 'all' : outletList(o) || 'none');
/** "1, 2, 5" or "4-8" or "1-3 6"; blank or "all" = null (all outlets). */
export function parseOutlets(s: string): number[] | null {
  const t = s.trim();
  if (t === '' || t === 'all') return null;
  const out: number[] = [];
  for (const part of t.split(/[\s,]+/).filter(Boolean)) {
    const m = part.match(/^(\d+)\s*[-–]\s*(\d+)$/);
    if (m) for (let i = Number(m[1]); i <= Number(m[2]); i++) out.push(i);
    else out.push(Number(part));
  }
  return [...new Set(out)].sort((a, b) => a - b);
}
