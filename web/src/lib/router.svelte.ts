// A tiny history-API router: pxd serves index.html for any non-API path.
class Router {
  path = $state(location.pathname);
  constructor() {
    addEventListener('popstate', () => (this.path = location.pathname));
  }
  go(path: string) {
    if (path !== this.path) {
      history.pushState(null, '', path);
      this.path = path;
      scrollTo(0, 0);
    }
  }
}
export const router = new Router();

/** Use as onclick on <a href=...>: in-app navigation without a page load. */
export function nav(e: MouseEvent) {
  const a = e.currentTarget as HTMLAnchorElement;
  if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey) return;
  e.preventDefault();
  router.go(a.getAttribute('href') ?? '/');
}
