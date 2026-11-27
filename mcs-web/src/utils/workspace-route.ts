export const WORKSPACE_TAB_IDS = [
  'home',
  'console',
  'game-messages',
  'service-config',
  'jvm',
  'world',
  'mods',
  'backups',
  'restart-settings',
  'files',
  'events',
] as const;

export type WorkspaceTab = (typeof WORKSPACE_TAB_IDS)[number];

export type WorkspaceRoute =
  | { kind: 'root' }
  | { kind: 'admin' }
  | { kind: 'instance'; instanceId: string; tab: WorkspaceTab };

const WORKSPACE_TAB_SET: ReadonlySet<string> = new Set(WORKSPACE_TAB_IDS);

export function isWorkspaceTab(value: string | null | undefined): value is WorkspaceTab {
  return typeof value === 'string' && WORKSPACE_TAB_SET.has(value);
}

/**
 * Parses a browser pathname into a typed workspace route.
 * Supported paths:
 * - `/admin` -> `{ kind: 'admin' }`
 * - `/instances/:id` -> `{ kind: 'instance', instanceId, tab: 'home' }`
 * - `/instances/:id/:tab` -> `{ kind: 'instance', instanceId, tab }` (unknown tab falls back to `'home'`)
 * - `/` or any unrecognized path -> `{ kind: 'root' }`
 */
export function parseWorkspaceRoute(pathname: string): WorkspaceRoute {
  const cleanPath = pathname.split(/[?#]/, 1)[0] ?? '';
  const segments = cleanPath.split('/').filter(Boolean);
  if (segments.length === 0) return { kind: 'root' };
  if (segments[0] === 'admin' && segments.length === 1) return { kind: 'admin' };
  if (segments[0] === 'instances' && (segments.length === 2 || segments.length === 3)) {
    let instanceId: string;
    try {
      instanceId = decodeURIComponent(segments[1]);
    } catch {
      return { kind: 'root' };
    }
    if (!instanceId.trim()) return { kind: 'root' };
    const tab: WorkspaceTab = isWorkspaceTab(segments[2]) ? segments[2] : 'home';
    return { kind: 'instance', instanceId, tab };
  }
  return { kind: 'root' };
}

/** Formats a typed workspace route into its canonical pathname. */
export function formatWorkspaceRoute(route: WorkspaceRoute): string {
  if (route.kind === 'admin') return '/admin';
  if (route.kind === 'instance') {
    const id = route.instanceId.trim();
    if (!id) return '/';
    const tab: WorkspaceTab = isWorkspaceTab(route.tab) ? route.tab : 'home';
    return `/instances/${encodeURIComponent(id)}/${tab}`;
  }
  return '/';
}

/** Formats the active workspace view state into its canonical URL pathname. */
export function formatWorkspaceLocation(state: {
  showAdmin: boolean;
  instanceId: string;
  tab: WorkspaceTab;
}): string {
  if (state.showAdmin) return formatWorkspaceRoute({ kind: 'admin' });
  if (state.instanceId.trim()) {
    return formatWorkspaceRoute({ kind: 'instance', instanceId: state.instanceId, tab: state.tab });
  }
  return formatWorkspaceRoute({ kind: 'root' });
}

export interface InitialWorkspaceFallback {
  storedInstanceId?: string | null;
  storedTaskTab?: string | null;
  legacyBackupsFlag?: string | null;
}

export interface InitialWorkspaceState {
  showAdmin: boolean;
  instanceId: string;
  tab: WorkspaceTab;
  fromUrl: boolean;
}

/**
 * Resolves initial App navigation state from the current URL pathname, falling
 * back to persisted browser storage only when the URL is root (`/`).
 */
export function resolveInitialWorkspaceRoute(
  pathname: string,
  fallback: InitialWorkspaceFallback = {},
): InitialWorkspaceState {
  const fallbackInstanceId = (fallback.storedInstanceId ?? '').trim();
  const fallbackTab: WorkspaceTab =
    fallback.storedTaskTab === 'mods' || fallback.storedTaskTab === 'backups'
      ? fallback.storedTaskTab
      : fallback.legacyBackupsFlag === '1'
        ? 'backups'
        : 'home';

  const parsed = parseWorkspaceRoute(pathname);
  if (parsed.kind === 'admin') {
    return { showAdmin: true, instanceId: fallbackInstanceId, tab: fallbackTab, fromUrl: true };
  }
  if (parsed.kind === 'instance') {
    return { showAdmin: false, instanceId: parsed.instanceId, tab: parsed.tab, fromUrl: true };
  }
  return { showAdmin: false, instanceId: fallbackInstanceId, tab: fallbackTab, fromUrl: false };
}

/** Syncs `window.location.pathname` using the History API when it differs from `path`. */
export function syncBrowserUrl(path: string, mode: 'push' | 'replace'): void {
  if (typeof window === 'undefined' || !window.history) return;
  try {
    if (window.location.pathname === path) return;
    if (mode === 'push') {
      window.history.pushState(null, '', path);
    } else {
      window.history.replaceState(null, '', path);
    }
  } catch {
    /* Restricted browser history API */
  }
}
