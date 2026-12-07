// App-wide UI state: confirmation dialog, toasts, theme.
export interface Ask { message: string; detail?: string; confirm: string; danger: boolean; password?: boolean; resolve: (ok: boolean, value?: string) => void }
export interface Toast { id: number; text: string; kind: 'info' | 'error' }

class Ui {
  ask = $state<Ask | null>(null);
  toasts = $state<Toast[]>([]);
  theme = $state<'auto' | 'light' | 'dark'>((localStorage.getItem('theme') as 'light' | 'dark') ?? 'auto');
  private next = 1;

  confirm(message: string, opts: { detail?: string; confirm?: string; danger?: boolean } = {}): Promise<boolean> {
    return new Promise((resolve) => {
      this.ask = { message, detail: opts.detail, confirm: opts.confirm ?? 'Confirm', danger: opts.danger ?? false, resolve };
    });
  }
  /** Ask for the user's password again (for changes to how they sign in); null if cancelled. */
  askPassword(message: string, opts: { detail?: string; confirm?: string; danger?: boolean } = {}): Promise<string | null> {
    return new Promise((resolve) => {
      this.ask = {
        message, detail: opts.detail, confirm: opts.confirm ?? 'Continue', danger: opts.danger ?? false, password: true,
        resolve: (ok, v) => resolve(ok ? (v ?? '') : null),
      };
    });
  }
  answer(ok: boolean, value?: string) {
    this.ask?.resolve(ok, value);
    this.ask = null;
  }
  toast(text: string, kind: 'info' | 'error' = 'info') {
    const id = this.next++;
    this.toasts = [...this.toasts, { id, text, kind }];
    setTimeout(() => (this.toasts = this.toasts.filter((t) => t.id !== id)), kind === 'error' ? 6000 : 3500);
  }
  setTheme(t: 'auto' | 'light' | 'dark') {
    this.theme = t;
    if (t === 'auto') { localStorage.removeItem('theme'); delete document.documentElement.dataset.theme; }
    else { localStorage.setItem('theme', t); document.documentElement.dataset.theme = t; }
  }
}
export const ui = new Ui();
if (ui.theme !== 'auto') document.documentElement.dataset.theme = ui.theme;
