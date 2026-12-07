// The unit's identity and anything every page should know about (a network-settings or firmware trial).
import { api } from './api';

class Sys {
  hostname = $state<string | null>(null);
  model = $state('');
  /** Seconds left to keep network settings on trial (admins see a banner); counts down locally. */
  trialLeft = $state<number | null>(null);
  /** Seconds left to keep a new firmware version on trial; counts down locally. */
  firmwareLeft = $state<number | null>(null);
  private timers: ReturnType<typeof setInterval>[] = [];

  async refresh() {
    try {
      const s = await api.system();
      this.hostname = s.hostname;
      this.model = s.model;
      this.trialLeft = s.network_trial_left_s;
      this.firmwareLeft = s.firmware_trial_left_s;
      document.title = s.hostname ? `${s.hostname} · NeoPDU` : 'NeoPDU';
    } catch { /* signed out or restarting: the next refresh tries again */ }
  }
  start() {
    if (this.timers.length) return;
    this.refresh();
    this.timers.push(setInterval(() => this.refresh(), 30_000));
    this.timers.push(setInterval(() => {
      if (this.trialLeft !== null) this.trialLeft = Math.max(0, this.trialLeft - 1);
      if (this.firmwareLeft !== null) this.firmwareLeft = Math.max(0, this.firmwareLeft - 1);
    }, 1000));
  }
  stop() {
    this.timers.forEach(clearInterval);
    this.timers = [];
  }
}
export const sys = new Sys();
