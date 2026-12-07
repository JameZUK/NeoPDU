import { api, type Me } from './api';

class Session {
  me = $state<Me | null>(null);
  checked = $state(false);
  setupNeeded = $state(false);
  /** Someone has a passkey for this address: the login page offers it. */
  passkeyLogin = $state(false);

  async check() {
    try {
      this.me = await api.me();
    } catch {
      this.me = null;
      try {
        const s = await api.setupNeeded();
        this.setupNeeded = s.needed;
        this.passkeyLogin = s.passkey_login;
      } catch { this.setupNeeded = false; }
    }
    this.checked = true;
  }
  get admin() { return this.me?.role === 'admin'; }
  /** Admins and operators: may silence and test the beeper. */
  get operates() { return this.me?.role === 'admin' || this.me?.role === 'operator'; }
  canSwitch(n: number) {
    const m = this.me;
    if (!m) return false;
    if (m.role === 'admin') return true;
    return m.role === 'operator' && (m.outlets === null || m.outlets.includes(n));
  }
}
export const session = new Session();
