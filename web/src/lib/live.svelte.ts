// Live state from the SSE stream (`GET /api/v1/stream`).
//
// EventSource retries a dropped connection by itself, but gives up for good on an HTTP error, as after
// a pxd restart (the session is gone: 401) or when the PDU has too many streams open (503). Then this
// asks who we are: logged out goes to the login page, anything else reconnects with a backoff. The
// server also ends the stream (`ended`) when the session is logged out or the token revoked.
import { ApiError, api, type Controller, type Inlet, type LogEntry, type Outlet, type Sensor } from './api';
import { session } from './session.svelte';
import { pduNow, setPduNow } from './clock';

/** Readings older than this (s) are shown as stale: the PDU is up but its relay-board bus isn't. */
export const STALE_S = 10;

class Live {
  outlets = $state<Outlet[]>([]);
  inlet = $state<Inlet | null>(null);
  /** The controller's temperature, alarms and beeper. */
  controller = $state<Controller | null>(null);
  /** External 1-Wire sensors, by number. */
  sensors = $state<Sensor[]>([]);
  /** Why NeoPDU doesn't switch this unit's outlets (an unknown model, or boards that don't fit it), or null. */
  refused = $state<string | null>(null);
  updated = $state(0);
  connected = $state(false);
  log = $state<LogEntry[]>([]);
  /** The PDU's clock (lib/clock.ts), ticking while started (for `age`). */
  now = $state(pduNow());
  private es: EventSource | null = null;
  private listeners: ((e: LogEntry) => void)[] = [];
  private retry: ReturnType<typeof setTimeout> | null = null;
  private tick: ReturnType<typeof setInterval> | null = null;
  private backoff = 2000;

  /** Seconds since the PDU last read its relay boards (null before the first reading). */
  get age(): number | null {
    return this.updated ? Math.max(0, this.now - this.updated) : null;
  }
  get stale() {
    const a = this.age;
    return this.connected && a !== null && a > STALE_S;
  }

  start() {
    if (this.es) return;
    this.tick ??= setInterval(() => (this.now = pduNow()), 1000);
    const es = new EventSource('/api/v1/stream');
    this.es = es;
    es.onopen = () => { this.connected = true; this.backoff = 2000; };
    es.onerror = () => {
      this.connected = false;
      if (es.readyState === EventSource.CLOSED) this.recover();
    };
    es.addEventListener('state', (ev) => {
      const s = JSON.parse((ev as MessageEvent).data) as {
        outlets: Outlet[]; inlet: Inlet; updated: number; controller: Controller; sensors?: Sensor[];
        switching_refused?: string | null; now?: number;
      };
      if (s.now) setPduNow(s.now);
      this.now = pduNow();
      this.outlets = s.outlets;
      this.inlet = s.inlet;
      this.controller = s.controller;
      this.sensors = s.sensors ?? [];
      this.refused = s.switching_refused ?? null;
      this.updated = s.updated;
      this.connected = true;
    });
    es.addEventListener('log', (ev) => {
      const e = JSON.parse((ev as MessageEvent).data) as LogEntry;
      this.log = [e, ...this.log].slice(0, 200);
      for (const l of this.listeners) l(e);
    });
    es.addEventListener('ended', () => this.recover(0));
  }

  /** The stream is closed for good: find out why, then log in again or reconnect. */
  private recover(delay = this.backoff) {
    this.es?.close();
    this.es = null;
    this.connected = false;
    if (this.retry) return;
    this.retry = setTimeout(async () => {
      this.retry = null;
      try {
        await api.me();
        this.backoff = Math.min(this.backoff * 2, 30_000);
        this.start();
      } catch (e) {
        if (e instanceof ApiError && e.status === 401) session.me = null;
        else this.recover();
      }
    }, delay);
  }

  stop() {
    this.es?.close();
    this.es = null;
    this.connected = false;
    if (this.retry) clearTimeout(this.retry);
    if (this.tick) clearInterval(this.tick);
    this.retry = this.tick = null;
  }

  /** Returns the unsubscribe function (use as an $effect's cleanup). */
  onLog(f: (e: LogEntry) => void): () => void {
    this.listeners.push(f);
    return () => (this.listeners = this.listeners.filter((x) => x !== f));
  }
}

export const live = new Live();
