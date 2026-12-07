// A clean restart of the PDU's controller (outlets keep their state), and waiting for it to come back.
import { api, ApiError } from './api';
import { ui } from './ui.svelte';

class Restart {
  active = $state(false);
  phase = $state<'stopping' | 'down' | 'slow'>('stopping');
  /** Where the unit will be if the restart applies new network settings at another address. */
  newUrl = $state<string | null>(null);

  async run(opts: { undo?: boolean; newUrl?: string | null } = {}) {
    let r: { simulated?: boolean };
    try {
      r = (opts.undo ? await api.undoNetwork() : await api.reboot()) as { simulated?: boolean };
    } catch (e) {
      ui.toast(e instanceof ApiError ? e.message : 'Request failed', 'error');
      return;
    }
    this.active = true;
    this.phase = 'stopping';
    this.newUrl = opts.newUrl ?? null;
    if (r.simulated) { setTimeout(() => location.reload(), 1500); return; }
    const t0 = Date.now();
    let down = false;
    const tick = async () => {
      try {
        await api.health();
        if (down) { location.reload(); return; }
      } catch {
        down = true;
        this.phase = 'down';
      }
      if (Date.now() - t0 > 150_000) this.phase = 'slow';
      setTimeout(tick, 2000);
    };
    setTimeout(tick, 2500);
  }
}
export const restart = new Restart();
