import type { ModpackItem } from '../../types/installer';

/**
 * Shape of `metadata.modpack_info` on a registered instance
 * (backend `ModpackOriginInfo`). Every field is optional because the backend may
 * omit absent data; the UI must omit unknown values instead of inventing them.
 */
export interface ModpackOriginInfo {
  provider?: string | null;
  project_id?: string | null;
  project_name?: string | null;
  project_slug?: string | null;
  version_id?: string | null;
  version_name?: string | null;
  icon_url?: string | null;
  summary?: string | null;
  website_url?: string | null;
  file_hashes?: Record<string, string> | null;
  /**
   * True when this origin is a synthetic base-server placeholder (vanilla or a
   * bare loader) rather than a real modpack. Such origins must never be
   * rendered as modpacks; `null`/absent keeps the legacy "present means real"
   * behaviour.
   */
  disabled?: boolean | null;
}

/**
 * Normalized instance row the workspace consumes. Derived from the backend
 * `StoredInstance.metadata`, but only the fields the UI actually renders.
 */
export interface InstanceSelectItem {
  icon_url?: string | null;
  id: string;
  name: string;
  /** Loader family slug, e.g. "neoforge" / "fabric" / "vanilla". */
  loader: string;
  /** Exact loader build the instance was installed with, e.g. "0.20.1". */
  loader_version?: string | null;
  mc_version: string;
  /** Upper-case state, e.g. "RUNNING" / "STOPPED". */
  state: string;
  syncing_mod_info?: boolean;
  recovery_required?: boolean;
  pid?: number | null;
  modpack_info?: ModpackOriginInfo | null;
}

export type ProviderSlug = 'curseforge' | 'modrinth' | 'local';

/**
 * Normalizes the provider spelling the backend may use. `ModpackProvider`
 * serializes as snake_case (`curse_forge`) but other code paths emit
 * `curseforge`; tolerate both.
 */
export function normalizeProvider(provider?: string | null): ProviderSlug | null {
  const slug = (provider ?? '').toLowerCase().replace(/[_\s-]/g, '');
  if (slug === 'curseforge') return 'curseforge';
  if (slug === 'modrinth') return 'modrinth';
  if (slug === 'local') return 'local';
  return null;
}

export function providerLabel(provider?: string | null): string {
  const slug = normalizeProvider(provider);
  if (slug === 'curseforge') return 'CurseForge';
  if (slug === 'modrinth') return 'Modrinth';
  if (slug === 'local') return '本地';
  return (provider ?? '').trim();
}

const LOADER_LABELS: Record<string, string> = {
  neoforge: 'NeoForge',
  forge: 'Forge',
  fabric: 'Fabric',
  quilt: 'Quilt',
  vanilla: 'Vanilla',
  paper: 'Paper',
};

export function loaderLabel(loader?: string | null): string {
  const value = (loader ?? '').trim();
  if (!value) return '';
  return LOADER_LABELS[value.toLowerCase()] ?? value;
}

/**
 * Loader family together with its exact build when known, e.g. `Fabric 0.20.1`.
 * Falls back to the bare family when the version is absent — a version is never
 * invented. Returns an empty string when there is no family at all so callers
 * can apply their own "Vanilla" fallback.
 */
export function loaderDisplay(loader?: string | null, loaderVersion?: string | null): string {
  const family = loaderLabel(loader);
  const version = (loaderVersion ?? '').trim();
  if (!version) return family;
  return family ? `${family} ${version}` : version;
}

/**
 * True only for a genuine modpack origin: present and not the synthetic
 * base-server placeholder (`disabled === true`). An absent/null `disabled` keeps
 * the legacy behaviour of treating a present origin as a real modpack.
 */
export function isRealModpack(info?: ModpackOriginInfo | null): boolean {
  return !!info && info.disabled !== true;
}

export function sameModpack(a?: ModpackOriginInfo | null, b?: ModpackOriginInfo | null): boolean {
  return !!a && !!b && isRealModpack(a) && isRealModpack(b) && !!a.project_id?.trim() && a.project_id === b.project_id
    && (normalizeProvider(a.provider) === 'curseforge' || normalizeProvider(a.provider) === 'modrinth') && normalizeProvider(a.provider) === normalizeProvider(b.provider);
}

/** Reads the first numeric Java version within `window` chars after `anchor`. */
function numberAfter(text: string, anchor: RegExp, window = 16): string | null {
  const match = anchor.exec(text);
  if (!match) return null;
  const tail = text.slice(match.index + match[0].length, match.index + match[0].length + window);
  const number = tail.match(/([0-9][0-9._]*)/);
  return number ? number[1].replace(/[._]+$/, '') : null;
}

/**
 * Extracts the ACTUAL running Java runtime from a preflight report.
 *
 * The backend reports the confirmed runtime as a fact (e.g. "实际运行时 Java 25").
 * This helper deliberately does NOT fall back to a recommended major: a
 * recommendation must never be shown as if it were the running JVM. Returns
 * `null` when no actual runtime is reported so the caller omits the field
 * entirely rather than inventing a value.
 */
export function extractJavaVersion(report: unknown): string | null {
  if (!report || typeof report !== 'object') return null;
  const record = report as Record<string, unknown>;

  // Explicit runtime fields, when present, describe the confirmed JVM.
  for (const key of ['java_version', 'javaVersion', 'runtime_java', 'java_runtime']) {
    const value = record[key];
    if (typeof value === 'string' && value.trim()) {
      const match = value.match(/([0-9][0-9._]*)/);
      if (match) return match[1].replace(/[._]+$/, '');
    }
    if (typeof value === 'number' && Number.isFinite(value)) return String(value);
  }

  // The Java preflight check reports the actual runtime as a fact, e.g.
  // "实际运行时 Java 25（该 MC 版本推荐 Java 25）". Only that phrase counts; any
  // "推荐" number is intentionally ignored so a recommendation is never shown
  // as the running JVM.
  const checks = Array.isArray(record.checks) ? record.checks : [];
  for (const check of checks) {
    if (!check || typeof check !== 'object') continue;
    const { message, detail } = check as { message?: unknown; detail?: unknown };
    for (const text of [message, detail]) {
      if (typeof text !== 'string' || !text.trim()) continue;
      const actual = numberAfter(text, /实际运行时/);
      if (actual) return actual;
    }
  }
  return null;
}

/**
 * Fetches an instance's preflight report and resolves its ACTUAL Java runtime.
 * Returns `null` when the report is unavailable or reports no confirmed runtime
 * so the caller can omit the Java field instead of guessing.
 */
export async function fetchJavaRuntime(
  instanceId: string,
  signal?: AbortSignal,
): Promise<string | null> {
  try {
    const response = await fetch(`/api/instances/${encodeURIComponent(instanceId)}/preflight`, {
      method: 'GET',
      headers: { Accept: 'application/json' },
      credentials: 'include',
      signal,
    });
    if (!response.ok) return null;
    const report = await response.json().catch(() => null);
    return extractJavaVersion(report);
  } catch {
    return null;
  }
}

/** Public provider page for a modpack, or null when it cannot be derived. */
export function providerProjectUrl(info: ModpackOriginInfo): string | null {
  const slug = normalizeProvider(info.provider);
  if (slug === 'curseforge' && info.project_id) {
    return `https://www.curseforge.com/minecraft/modpacks/${info.project_slug || info.project_id}`;
  }
  if (slug === 'modrinth' && (info.project_slug || info.project_id)) {
    return `https://modrinth.com/modpack/${info.project_slug || info.project_id}`;
  }
  return null;
}

/**
 * Builds a minimal `ModpackItem` for the read-only detail modal from the stored
 * `modpack_info`. Returns null when the provider/project cannot be resolved.
 */
export function modpackItemFromInfo(
  info: ModpackOriginInfo,
  context: { mcVersion?: string; loader?: string },
): (ModpackItem & { raw_id: string }) | null {
  const provider = normalizeProvider(info.provider);
  if (!provider || !info.project_id) return null;
  const item: ModpackItem & { raw_id: string } = {
    id: `${provider}:${info.project_id}`,
    raw_id: info.project_id,
    provider,
    slug: info.project_slug || info.project_id,
    name: info.project_name || info.project_slug || info.project_id,
    summary: info.summary || '',
    downloadCount: 0,
    gameVersions: context.mcVersion ? [context.mcVersion] : [],
    loaders: context.loader ? [context.loader] : [],
  };
  if (info.icon_url) item.iconUrl = info.icon_url;
  return item;
}
