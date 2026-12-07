import { api, ApiError, type Outlet } from './api';
import { ui } from './ui.svelte';

/** Switch with a confirmation whenever power is cut (off or cycle). */
export async function switchOutlet(o: Outlet, action: 'on' | 'off' | 'cycle') {
  if (action !== 'on') {
    const ok = await ui.confirm(
      action === 'off' ? `Turn off ${o.name}?` : `Power-cycle ${o.name}?`,
      {
        detail: `Outlet ${o.n}${o.power_w >= 1 ? ` is drawing ${Math.round(o.power_w)} W` : ''}.`
          + (o.critical ? ' It’s critical: whatever it powers (the PDU’s network, perhaps) is off for its off-time, then the PDU turns it back on by itself.' : ''),
        confirm: action === 'off' ? 'Turn off' : 'Cycle', danger: true,
      },
    );
    if (!ok) return;
  }
  try {
    await api.action(o.n, action);
  } catch (e) {
    ui.toast(e instanceof ApiError ? e.message : 'Request failed', 'error');
  }
}
