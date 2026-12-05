// Minimal history router. The server answers every non-API GET with the app shell.

export interface Route {
  name: string;
  params: Record<string, string>;
  query: URLSearchParams;
}

const patterns: [string, RegExp][] = [
  ['sources', /^\/(?:sources\/?)?$/],
  ['source-new', /^\/sources\/new$/],
  ['source', /^\/sources\/(?<id>[0-9a-f-]{36})$/],
  ['activity', /^\/activity$/],
  ['repositories', /^\/repositories$/],
  ['repository-new', /^\/repositories\/new$/],
  ['repository', /^\/repositories\/(?<id>[0-9a-f-]{36})$/],
  ['browse', /^\/browse$/],
  ['restore', /^\/restore$/],
  ['settings', /^\/settings$/],
];

export function match(pathname: string, search = ''): Route {
  for (const [name, re] of patterns) {
    const m = re.exec(pathname);
    if (m) return { name, params: { ...(m.groups ?? {}) }, query: new URLSearchParams(search) };
  }
  return { name: 'not-found', params: {}, query: new URLSearchParams(search) };
}

class Router {
  route = $state<Route>(match(location.pathname, location.search));

  constructor() {
    addEventListener('popstate', () => this.sync());
    // Same-origin links navigate without a reload.
    document.addEventListener('click', (e) => {
      if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey)
        return;
      const a = (e.target as Element | null)?.closest?.('a');
      if (!a || a.target || a.hasAttribute('download') || a.origin !== location.origin) return;
      if (a.pathname.startsWith('/api/') || a.pathname.startsWith('/health/')) return;
      e.preventDefault();
      this.go(a.pathname + a.search);
    });
  }

  go(href: string, replace = false) {
    if (replace) history.replaceState(null, '', href);
    else history.pushState(null, '', href);
    this.sync();
    if (!replace) scrollTo(0, 0);
  }

  private sync() {
    this.route = match(location.pathname, location.search);
  }
}

export const router = new Router();
export const navigate = (href: string, replace = false) => router.go(href, replace);
