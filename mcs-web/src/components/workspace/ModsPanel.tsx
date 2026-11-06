import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertCircle,
  AlertTriangle,
  ArrowLeft,
  BookOpen,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Clock,
  Info,
  Loader2,
  Package,
  PackageOpen,
  Power,
  PowerOff,
  RefreshCw,
  ScanSearch,
  Search,
  ShieldAlert,
  Trash2,
  Wrench,
  X,
} from 'lucide-react';
import { renderMarkdownToHtml, sanitizeHtmlLinks } from '../../utils/markdown-renderer';

/**
 * Per-instance mod manager.
 *
 * Backend contract (scanner-aware):
 *   GET    /api/instances/:id/mods                  → ModsResponse (+ stale/scanning/last_scan)
 *   GET    /api/instances/:id/mods/:file            → ModEntry (full dependency list)
 *   POST   /api/instances/:id/mods/scan             body { mode }     → 202 { task_id, scan_id }
 *   GET    /api/instances/:id/mods/scan             → ScanStatusView { running, task_id, scan_id, last, stale, stale_reason }
 *   POST   /api/instances/:id/mods/:file/refresh    → 202 { task_id, scan_id } (poll scan status)
 *   POST   /api/instances/:id/mods/:file/disable    body {}            → 409 while not stopped
 *   POST   /api/instances/:id/mods/:file/enable     body { force }     → 409 when force required
 *   DELETE /api/instances/:id/mods/:file                                → 409 when not stopped / bridge
 *
 * The list is a cache read and never blocks on the provider network. Scans and
 * single-mod refreshes only read `mods/` and write the derived index, so they
 * are allowed in every instance state — the enable / disable / delete mutations
 * keep their `STOPPED`/`CRASHED` guard unchanged.
 *
 * The panel never fabricates values: it renders exactly the entries the server
 * returns and surfaces the backend's Chinese `message` verbatim on failure.
 * Diagnostics are read-only: problems are detected and listed, never auto-fixed.
 */

/** Dependency resolution status (backend contract). */
type DepStatus =
  | 'satisfied'
  | 'missing'
  | 'disabled'
  | 'version_mismatch'
  | 'conflict'
  | 'unknown'
  | 'no_problem';

/** Statuses accepted on the wire; anything else is treated as `unknown`. */
const DEP_STATUSES: readonly DepStatus[] = [
  'satisfied',
  'missing',
  'disabled',
  'version_mismatch',
  'conflict',
  'unknown',
  'no_problem',
];

/** One dependency edge as returned by the backend. */
interface ModDependency {
  mod_id: string;
  kind: string;
  satisfied: boolean;
  version_range: string | null;
  satisfied_by: string | null;
  /**
   * Resolution status (contract). Older responses only carry `satisfied`; the
   * normalizer derives a safe fallback so nothing regresses when it is absent.
   */
  status: DepStatus;
  /** Short Chinese status label; derived locally when the backend omits it. */
  status_label: string | null;
  /** The jar that provides this dependency, when one was found. */
  provider_file: string | null;
  provider_version: string | null;
  /** Whether the found provider is enabled; null when nothing was found. */
  provider_enabled: boolean | null;
}

/** One mod row as returned by `GET /api/instances/:id/mods`. */
interface ModEntry {
  file: string;
  path: string;
  size: number;
  modified_ms: number;
  sha256: string;
  enabled: boolean;
  disabled_reason: string | null;
  /** Chinese reason label (contract); never the raw `disabled_reason` enum. */
  disabled_reason_label: string | null;
  /** `user` | `platform` | any other backend value (kept verbatim). */
  disabled_by: string | null;
  disabled_detail: string | null;
  disabled_at_ms: number | null;
  mod_id: string | null;
  name: string | null;
  version: string | null;
  authors: string[];
  description: string | null;
  environment: string | null;
  pack_project_id: string | null;
  pack_file_id: string | null;
  dependencies: ModDependency[];
  mc_range: string | null;
  loader_range: string | null;
  compatible: boolean;
  incompatible_reason: string | null;
  duplicate_of: string | null;
  parse_error: string | null;
  is_bridge: boolean;
  deletable: boolean;
  toggleable: boolean;
  // --- Provider metadata (matches mods to CurseForge/Modrinth by file hash).
  // The backend is being written in parallel; every field is optional and its
  // absence is normal (locally uploaded jars may have no provider match).
  icon_url: string | null;
  provider: string | null;
  provider_mod_id: string | null;
  provider_url: string | null;
  provider_title: string | null;
  provider_author: string | null;
  provider_summary: string | null;
  downloads: number | null;
  categories: string[];
  provider_updated_ms: number | null;
  /**
   * Every platform this jar is associated with, normalised from the flat
   * `provider` fields *and* (when present) a `providers` array. Used to decide
   * whether the on-demand platform description can be opened, and which
   * platform to default to. Never fabricated: an empty array means "no known
   * platform association".
   */
  providers: ProviderRef[];
}

/** One platform association for a mod (CurseForge / Modrinth / other). */
interface ProviderRef {
  /** Lower-cased platform slug, e.g. `modrinth` | `curseforge`. */
  provider: string;
  project_id: string | null;
  url: string | null;
  /** Preferred platform when several are associated (backend hint, else flat). */
  preferred: boolean;
}

/**
 * The on-demand platform description (`GET /mods/:file/description?provider=…`).
 * `format` tells the renderer which sanitizer to use; both are mandatory.
 */
interface ModDescription {
  provider: string;
  project_id: string | null;
  title: string | null;
  format: string;
  body: string;
  fetched_at: number | null;
}

interface ModsCounts {
  total: number;
  enabled: number;
  disabled_user: number;
  disabled_platform: number;
  incompatible: number;
  missing_deps: number;
  disabled_deps: number;
  version_mismatch_deps: number;
  conflicts: number;
  duplicate: number;
  unparsed: number;
}

/** One recorded scan/refresh run (`last` in the scan-status response). */
interface ScanRun {
  run_id: string;
  mode: string;
  trigger: string;
  /** `ok` | `error` | `interrupted` (kept verbatim; never shown raw). */
  status: string;
  started_ms: number | null;
  finished_ms: number | null;
  /** Machine-readable per-phase counters (`new`, `changed`, `missing`, …). */
  counts: Record<string, number>;
  error: string | null;
  log_id: string | null;
}

/**
 * Scanner status (`GET /api/instances/:id/mods/scan`), also embedded in the
 * list response. The list never blocks on the provider network; it merely
 * reports whether the cached index is `stale` and whether a scan `running`.
 */
interface ScanStatus {
  running: boolean;
  task_id: string | null;
  scan_id: string | null;
  last: ScanRun | null;
  stale: boolean;
  stale_reason: string | null;
}

interface ModsResponse {
  instance_id: string;
  mc_version: string;
  loader: string;
  loader_version: string;
  mods_dir_exists: boolean;
  counts: ModsCounts;
  mods: ModEntry[];
  // --- Scanner fields (optional; older responses simply omit them).
  /** Directory fingerprint differs from the cached index. */
  stale: boolean;
  stale_reason: string | null;
  /** A scan/refresh task is running (or queued) for this instance. */
  scanning: boolean;
  /** The newest recorded run, or null when this instance was never scanned. */
  last_scan: ScanRun | null;
  /**
   * Whether a scan has ever completed. `null` means the backend did not say
   * (older contract); the panel then avoids claiming an instance is "cold".
   */
  has_completed_scan: boolean | null;
}

interface ModsPanelProps {
  /** Selected instance id; changing it reloads everything. */
  instanceId: string;
  /** Backend run state; anything other than `STOPPED` locks every mutating control. */
  serverState?: string;
  /** Parent must pass the instance recovery lock; mutations remain disabled. */
  recoveryNeeded?: boolean;
}

type LoadState = 'loading' | 'ready' | 'error';

/** Single status badge per row (precedence: unparsed > disabled > incompatible > duplicate > enabled). */
type ModStatus =
  | 'enabled'
  | 'disabled_user'
  | 'disabled_platform'
  | 'disabled'
  | 'incompatible'
  | 'duplicate'
  | 'unparsed';

const strOrNull = (value: unknown): string | null =>
  typeof value === 'string' && value.trim() !== '' ? value : null;

const numOr = (value: unknown, fallback: number): number => {
  if (typeof value === 'number' && Number.isFinite(value)) return value;
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : fallback;
};

/** Reads a finite number, or null when absent/not a number (never guesses). */
const numOrNull = (value: unknown): number | null => {
  if (typeof value === 'number' && Number.isFinite(value)) return value;
  if (typeof value === 'string' && value.trim() !== '') {
    const parsed = Number(value);
    if (Number.isFinite(parsed)) return parsed;
  }
  return null;
};

const strArray = (value: unknown): string[] =>
  Array.isArray(value) ? value.filter((item): item is string => typeof item === 'string') : [];

/**
 * Resolves a dependency status. Trusts the backend `status` when present;
 * otherwise falls back to the old `satisfied` flag. A status the backend sent
 * but we do not recognise is treated as `unknown` (neutral) — it is never
 * coerced to `satisfied` or `missing`, so an unparseable range is never
 * reported as a definite problem. `breaks`/`recommends` edges that are not
 * satisfied are never treated as a missing dependency.
 */
function deriveDepStatus(raw: unknown, satisfied: boolean, kind: string): DepStatus {
  if (typeof raw === 'string' && raw.trim() !== '') {
    return (DEP_STATUSES as readonly string[]).includes(raw) ? (raw as DepStatus) : 'unknown';
  }
  if (satisfied) return 'satisfied';
  if (kind === 'breaks' || kind === 'recommends') return 'no_problem';
  return 'missing';
}

/** Reads a finite number map (scan `counts`); non-numeric entries are dropped. */
function normalizeCounts(raw: unknown): Record<string, number> {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return {};
  const out: Record<string, number> = {};
  for (const [key, value] of Object.entries(raw as Record<string, unknown>)) {
    const n = numOrNull(value);
    if (n !== null) out[key] = n;
  }
  return out;
}

/** Defensive coercion of one recorded scan/refresh run; null when unusable. */
function normalizeScanRun(raw: unknown): ScanRun | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const record = raw as Record<string, unknown>;
  return {
    run_id: typeof record.run_id === 'string' ? record.run_id : '',
    mode: typeof record.mode === 'string' ? record.mode : '',
    trigger: typeof record.trigger === 'string' ? record.trigger : '',
    status: typeof record.status === 'string' ? record.status : '',
    started_ms: numOrNull(record.started_ms),
    finished_ms: numOrNull(record.finished_ms),
    counts: normalizeCounts(record.counts),
    error: strOrNull(record.error),
    log_id: strOrNull(record.log_id),
  };
}

/** Defensive coercion of `GET /mods/scan` (or an embedded scan block). */
function normalizeScanStatus(raw: unknown): ScanStatus | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const record = raw as Record<string, unknown>;
  return {
    running: record.running === true,
    task_id: strOrNull(record.task_id),
    scan_id: strOrNull(record.scan_id),
    last: normalizeScanRun(record.last),
    stale: record.stale === true,
    stale_reason: strOrNull(record.stale_reason),
  };
}

function normalizeDependency(raw: unknown): ModDependency | null {
  if (!raw || typeof raw !== 'object') return null;
  const record = raw as Record<string, unknown>;
  const modId = strOrNull(record.mod_id);
  if (!modId) return null;
  const kind = typeof record.kind === 'string' ? record.kind : '';
  const satisfied = record.satisfied === true;
  return {
    mod_id: modId,
    kind,
    satisfied,
    version_range: strOrNull(record.version_range),
    satisfied_by: strOrNull(record.satisfied_by),
    status: deriveDepStatus(record.status, satisfied, kind),
    status_label: strOrNull(record.status_label),
    provider_file: strOrNull(record.provider_file),
    provider_version: strOrNull(record.provider_version),
    provider_enabled:
      typeof record.provider_enabled === 'boolean' ? record.provider_enabled : null,
  };
}

/** Defensive coercion of a single mod row; null when it has no usable file name. */
function normalizeMod(raw: unknown): ModEntry | null {
  if (!raw || typeof raw !== 'object') return null;
  const record = raw as Record<string, unknown>;
  const file = strOrNull(record.file);
  if (!file) return null;
  return {
    file,
    path: typeof record.path === 'string' ? record.path : '',
    size: numOr(record.size, 0),
    modified_ms: numOr(record.modified_ms, 0),
    sha256: typeof record.sha256 === 'string' ? record.sha256 : '',
    enabled: record.enabled === true,
    disabled_reason: strOrNull(record.disabled_reason),
    disabled_reason_label: strOrNull(record.disabled_reason_label),
    disabled_by: strOrNull(record.disabled_by),
    disabled_detail: strOrNull(record.disabled_detail),
    disabled_at_ms:
      typeof record.disabled_at_ms === 'number' && Number.isFinite(record.disabled_at_ms)
        ? record.disabled_at_ms
        : null,
    mod_id: strOrNull(record.mod_id),
    name: strOrNull(record.name),
    version: strOrNull(record.version),
    authors: strArray(record.authors),
    description: strOrNull(record.description),
    environment: strOrNull(record.environment),
    pack_project_id: strOrNull(record.pack_project_id),
    pack_file_id: strOrNull(record.pack_file_id),
    dependencies: Array.isArray(record.dependencies)
      ? record.dependencies
          .map(normalizeDependency)
          .filter((dep): dep is ModDependency => dep !== null)
      : [],
    mc_range: strOrNull(record.mc_range),
    loader_range: strOrNull(record.loader_range),
    compatible: record.compatible !== false,
    incompatible_reason: strOrNull(record.incompatible_reason),
    duplicate_of: strOrNull(record.duplicate_of),
    parse_error: strOrNull(record.parse_error),
    is_bridge: record.is_bridge === true,
    deletable: record.deletable !== false,
    toggleable: record.toggleable !== false,
    icon_url: strOrNull(record.icon_url),
    provider: strOrNull(record.provider),
    provider_mod_id: strOrNull(record.provider_mod_id),
    provider_url: safePlatformUrl(record.provider_url),
    provider_title: strOrNull(record.provider_title),
    provider_author: strOrNull(record.provider_author),
    provider_summary: strOrNull(record.provider_summary),
    downloads: numOrNull(record.downloads),
    categories: strArray(record.categories),
    provider_updated_ms: numOrNull(record.provider_updated_ms),
    providers: buildProviderRefs(record),
  };
}

// --- Provider association & on-demand description --------------------------

/** Platforms the description endpoint can serve. */
const DESCRIPTION_PROVIDERS = ['modrinth', 'curseforge'] as const;

function isDescriptionProvider(provider: string): boolean {
  return (DESCRIPTION_PROVIDERS as readonly string[]).includes(provider);
}

/** Only actual project associations enable live platform descriptions. */
function normalizeProviderRef(raw: unknown): ProviderRef | null {
  if (!raw || typeof raw !== 'object') return null;
  const record = raw as Record<string, unknown>;
  const provider = strOrNull(record.provider)?.trim().toLowerCase();
  const project = record.project_id ?? record.mod_id;
  const projectId = typeof project === 'number' ? String(project) : strOrNull(project);
  if (!provider || !projectId) return null;
  return { provider, project_id: projectId, url: safePlatformUrl(record.url), preferred: record.preferred === true };
}

function safePlatformUrl(raw: unknown): string | null {
  try {
    const url = new URL(typeof raw === 'string' ? raw : '');
    return ['https:', 'http:'].includes(url.protocol) ? url.href : null;
  } catch { return null; }
}

function buildProviderRefs(record: Record<string, unknown>): ProviderRef[] {
  const raw = Array.isArray(record.platforms) ? record.platforms
    : Array.isArray(record.providers) ? record.providers : [];
  const out: ProviderRef[] = [];
  for (const item of raw) {
    const ref = normalizeProviderRef(item);
    if (ref && !out.some((entry) => entry.provider === ref.provider)) out.push(ref);
  }
  const flat = normalizeProviderRef({ provider: record.provider, project_id: record.provider_mod_id, url: record.provider_url });
  // Flat fields are a legacy fallback, not evidence of a second association.
  if (out.length === 0 && flat) out.push(flat);
  const preferred = strOrNull(record.preferred_provider)?.toLowerCase();
  if (preferred && out.some((ref) => ref.provider === preferred)) {
    for (const ref of out) ref.preferred = ref.provider === preferred;
  }
  if (out.length && !out.some((ref) => ref.preferred)) out[0].preferred = true;
  return out;
}

/** Deep-links this mod's associated platforms, defaulting to the preferred one. */
function descriptionProvidersOf(mod: ModEntry): ProviderRef[] {
  return mod.providers.filter((ref) => isDescriptionProvider(ref.provider));
}

function preferredDescriptionProvider(mod: ModEntry): string | null {
  const supported = descriptionProvidersOf(mod);
  if (supported.length === 0) return null;
  const preferred = supported.find((ref) => ref.preferred);
  return (preferred ?? supported[0]).provider;
}

/** Defensive coercion of the description response. */
function normalizeDescription(raw: unknown): ModDescription | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const record = raw as Record<string, unknown>;
  const body = typeof record.body === 'string' ? record.body : null;
  if (body === null) return null;
  return {
    provider: typeof record.provider === 'string' ? record.provider : '',
    project_id: strOrNull(record.project_id),
    title: strOrNull(record.title),
    format: typeof record.format === 'string' ? record.format.trim().toLowerCase() : '',
    body,
    fetched_at: numOrNull(record.fetched_at),
  };
}

function deriveCounts(mods: ModEntry[]): ModsCounts {
  const counts: ModsCounts = {
    total: mods.length,
    enabled: 0,
    disabled_user: 0,
    disabled_platform: 0,
    incompatible: 0,
    missing_deps: 0,
    disabled_deps: 0,
    version_mismatch_deps: 0,
    conflicts: 0,
    duplicate: 0,
    unparsed: 0,
  };
  for (const mod of mods) {
    if (mod.enabled) counts.enabled += 1;
    if (!mod.enabled && mod.disabled_by === 'user') counts.disabled_user += 1;
    if (!mod.enabled && mod.disabled_by === 'platform') counts.disabled_platform += 1;
    if (!mod.compatible) counts.incompatible += 1;
    // Problem dependency edges, classified by `status`. Only *enabled*
    // requesters contribute: a dependency of a disabled mod (e.g. a
    // client-only pack mod switched off by the platform) is not an active
    // server problem. `unknown` is neutral and never counted.
    if (mod.enabled) {
      for (const dep of mod.dependencies) {
        if (dep.status === 'missing') counts.missing_deps += 1;
        else if (dep.status === 'disabled') counts.disabled_deps += 1;
        else if (dep.status === 'version_mismatch') counts.version_mismatch_deps += 1;
        else if (dep.status === 'conflict') counts.conflicts += 1;
      }
    }
    if (mod.duplicate_of) counts.duplicate += 1;
    if (mod.parse_error) counts.unparsed += 1;
  }
  return counts;
}

/** Coerces the list response; counts fall back to values derived from the rows. */
function normalizeResponse(raw: unknown): ModsResponse | null {
  if (!raw || typeof raw !== 'object') return null;
  const record = raw as Record<string, unknown>;
  if (!Array.isArray(record.mods)) return null;
  const mods = record.mods.map(normalizeMod).filter((mod): mod is ModEntry => mod !== null);
  const derived = deriveCounts(mods);
  const rawCounts = (record.counts ?? {}) as Record<string, unknown>;
  const counts: ModsCounts = {
    total: numOr(rawCounts.total, derived.total),
    enabled: numOr(rawCounts.enabled, derived.enabled),
    disabled_user: numOr(rawCounts.disabled_user, derived.disabled_user),
    disabled_platform: numOr(rawCounts.disabled_platform, derived.disabled_platform),
    incompatible: numOr(rawCounts.incompatible, derived.incompatible),
    missing_deps: numOr(rawCounts.missing_deps, derived.missing_deps),
    disabled_deps: numOr(rawCounts.disabled_deps, derived.disabled_deps),
    version_mismatch_deps: numOr(rawCounts.version_mismatch_deps, derived.version_mismatch_deps),
    conflicts: numOr(rawCounts.conflicts, derived.conflicts),
    duplicate: numOr(rawCounts.duplicate, derived.duplicate),
    unparsed: numOr(rawCounts.unparsed, derived.unparsed),
  };
  // --- Scanner fields. The backend may embed a `scan` block (scanner-core) or
  // flatten the same fields onto the list (planned contract); accept both.
  const scanBlock =
    record.scan && typeof record.scan === 'object' && !Array.isArray(record.scan)
      ? normalizeScanStatus(record.scan)
      : null;
  const lastScan = normalizeScanRun(record.last_scan) ?? scanBlock?.last ?? null;
  const nested = record.scan && typeof record.scan === 'object' ? record.scan as Record<string, unknown> : {};
  const explicitCompleted = record.has_completed_scan ?? nested.has_completed_scan;
  const hasCompletedScan = typeof explicitCompleted === 'boolean' ? explicitCompleted
    : lastScan?.status === 'ok' ? true : null;
  return {
    instance_id: typeof record.instance_id === 'string' ? record.instance_id : '',
    mc_version: typeof record.mc_version === 'string' ? record.mc_version : '',
    loader: typeof record.loader === 'string' ? record.loader : '',
    loader_version: typeof record.loader_version === 'string' ? record.loader_version : '',
    mods_dir_exists: record.mods_dir_exists !== false,
    counts,
    mods,
    stale: record.stale === true || (scanBlock?.stale ?? false),
    stale_reason: strOrNull(record.stale_reason) ?? scanBlock?.stale_reason ?? null,
    scanning: record.scanning === true || (scanBlock?.running ?? false),
    last_scan: lastScan,
    has_completed_scan: hasCompletedScan,
  };
}

/** Reads the backend's Chinese error message (falls back to `error`/`detail`). */
function readMessage(body: unknown): string | null {
  if (body && typeof body === 'object') {
    const record = body as Record<string, unknown>;
    if (typeof record.message === 'string' && record.message.trim()) return record.message;
    if (typeof record.error === 'string' && record.error.trim()) return record.error;
    if (typeof record.detail === 'string' && record.detail.trim()) return record.detail;
  }
  return null;
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return '—';
  if (bytes < 1024) return `${bytes} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${kb.toFixed(1)} KB`;
  const mb = kb / 1024;
  if (mb < 1024) return `${mb.toFixed(2)} MB`;
  return `${(mb / 1024).toFixed(2)} GB`;
}

function formatTime(ms: number | null): string {
  if (!ms) return '未知';
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) return '未知';
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(
    date.getHours(),
  )}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

/** Chinese label for a scan-run status; unknown wire values never leak raw. */
const SCAN_STATUS_LABELS: Record<string, string> = {
  ok: '成功',
  error: '失败',
  interrupted: '已中断',
};

function scanStatusLabel(status: string): string {
  return SCAN_STATUS_LABELS[status.trim().toLowerCase()] ?? '未知';
}

/** Chinese label for a scan mode (`incremental` | `full` | `refresh`). */
function scanModeLabel(mode: string): string {
  const slug = mode.trim().toLowerCase();
  if (slug === 'full') return '全量';
  if (slug === 'incremental') return '增量';
  if (slug === 'refresh') return '单模组刷新';
  return '';
}

/** The row's single status badge, chosen by precedence. */
function modStatus(mod: ModEntry): ModStatus {
  if (mod.parse_error) return 'unparsed';
  if (!mod.enabled) {
    if (mod.disabled_by === 'platform') return 'disabled_platform';
    if (mod.disabled_by === 'user') return 'disabled_user';
    return 'disabled';
  }
  if (!mod.compatible) return 'incompatible';
  if (mod.duplicate_of) return 'duplicate';
  return 'enabled';
}

const STATUS_LABELS: Record<ModStatus, string> = {
  enabled: '启用',
  disabled_user: '用户禁用',
  disabled_platform: '平台禁用',
  disabled: '已禁用',
  incompatible: '不兼容',
  duplicate: '重复',
  unparsed: '无法解析',
};

const STATUS_TONES: Record<ModStatus, string> = {
  enabled: 'border-[#2b5924] bg-[#183014] text-[#55ff55]',
  disabled_user: 'border-[#3b4238] bg-[#1b1e19] text-[#a4ad9f]',
  disabled_platform: 'border-[#5a4a1e] bg-[#241f10] text-[#e5c158]',
  disabled: 'border-[#3b4238] bg-[#1b1e19] text-[#a4ad9f]',
  incompatible: 'border-[#5c1f1f] bg-[#2a1212] text-[#ff6b6b]',
  duplicate: 'border-[#5a4a1e] bg-[#241f10] text-[#e5c158]',
  unparsed: 'border-[#5c1f1f] bg-[#2a1212] text-[#f0b0b0]',
};

/** Severity styling for the diagnostics summary control and dialog (palette-locked). */
const DIAG_PILL_TONES: Record<DiagSeverity, string> = {
  red: 'border-[#5c1f1f] bg-[#2a1212] text-[#ff6b6b] hover:bg-[#3a1717]',
  amber: 'border-[#5a4a1e] bg-[#241f10] text-[#e5c158] hover:bg-[#33290f]',
};
const DIAG_HEADER_TEXT: Record<DiagSeverity, string> = {
  red: 'text-[#ff6b6b]',
  amber: 'text-[#e5c158]',
};
const DIAG_DOT: Record<DiagSeverity, string> = {
  red: 'bg-[#ff6b6b]',
  amber: 'bg-[#e5c158]',
};
const DIAG_EDGE: Record<DiagSeverity, string> = {
  red: '#ff6b6b',
  amber: '#e5c158',
};

/** Short Chinese status label per dependency status (used when the backend omits it). */
const DEP_STATUS_LABELS: Record<DepStatus, string> = {
  satisfied: '正常',
  missing: '缺少该模组',
  disabled: '依赖的模组已被禁用',
  version_mismatch: '依赖版本不一致',
  conflict: '版本冲突',
  unknown: '无法确认版本',
  no_problem: '无需处理',
};

function depStatusLabel(dep: ModDependency): string {
  return dep.status_label ?? DEP_STATUS_LABELS[dep.status];
}

/** Only `missing`/`conflict`/`disabled`/`version_mismatch` are problems;
 * `unknown` is neutral (informational) and `satisfied`/`no_problem` are clean. */
function depSeverity(status: DepStatus): DiagSeverity | null {
  if (status === 'missing' || status === 'conflict') return 'red';
  if (status === 'disabled' || status === 'version_mismatch') return 'amber';
  return null;
}

/** Neutral (informational) statuses that must not look satisfied or failed. */
function depIsUnknown(status: DepStatus): boolean {
  return status === 'unknown';
}

/** Chinese reason for a disabled mod; never the raw backend enum. */
function disabledReasonLabel(mod: ModEntry): string | null {
  return mod.disabled_reason_label ?? mod.disabled_detail;
}

/** Chinese label for `disabled_by`; unknown values keep their raw value. */
const DISABLED_BY_LABELS: Record<string, string> = {
  platform: '平台',
  user: '用户',
};

function disabledByLabel(by: string | null): string | null {
  if (!by) return null;
  return DISABLED_BY_LABELS[by.trim().toLowerCase()] ?? by;
}

/**
 * A genuinely missing dependency edge on an *enabled* mod. A disabled mod's
 * dependencies are still recorded (and shown in its detail drawer) but never
 * surface as active server issues here.
 */
function hasMissingDeps(mod: ModEntry): boolean {
  return mod.enabled && mod.dependencies.some((dep) => dep.status === 'missing');
}

/** A mod that needs an explicit, warned force-enable (platform-disabled or incompatible). */
function needsForceEnable(mod: ModEntry): boolean {
  return !mod.enabled && (mod.disabled_by === 'platform' || !mod.compatible);
}

function displayName(mod: ModEntry): string {
  return mod.provider_title ?? mod.name ?? mod.mod_id ?? mod.file;
}

/** Human label for a provider id; unknown/empty providers yield null. */
function providerLabel(provider: string | null): string | null {
  if (!provider) return null;
  const slug = provider.trim().toLowerCase();
  if (slug === 'curseforge') return 'CurseForge';
  if (slug === 'modrinth') return 'Modrinth';
  return provider;
}

function providerTone(provider: string | null): string {
  const slug = (provider ?? '').trim().toLowerCase();
  if (slug === 'curseforge') return 'border-[#7a4a1e] bg-[#2a1d10] text-[#f0a860]';
  if (slug === 'modrinth') return 'border-[#2b5924] bg-[#14240f] text-[#7ee08a]';
  return 'border-[#3b4238] bg-[#1b1e19] text-[#b8c2b3]';
}

/** Compact human count for download totals (1.2k / 3.4M). */
function formatCount(value: number): string {
  if (value >= 1_000_000) return `${(value / 1_000_000).toFixed(1).replace(/\.0$/, '')}M`;
  if (value >= 1_000) return `${(value / 1_000).toFixed(1).replace(/\.0$/, '')}k`;
  return String(value);
}

/** Two-letter initials placeholder derived from a name / id (never blank). */
function initialsOf(text: string): string {
  const trimmed = text.trim();
  if (!trimmed) return '?';
  const words = trimmed.split(/[\s_\-.]+/).filter(Boolean);
  if (words.length >= 2) return `${words[0][0]}${words[1][0]}`.toUpperCase();
  return trimmed.slice(0, 2).toUpperCase();
}

/**
 * Square provider-icon slot. Renders the provider icon when available and falls
 * back to a tidy letter placeholder (never a broken-image glyph). Provider
 * metadata is optional, so a missing `icon_url` is a normal, expected state.
 */
const ModIcon: React.FC<{ src: string | null; label: string; large?: boolean }> = ({
  src,
  label,
  large,
}) => {
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    setFailed(false);
  }, [src]);
  const box = large ? 'w-14 h-14' : 'w-10 h-10';
  const text = large ? 'text-sm' : 'text-[11px]';
  return (
    <div
      className={`mc-panel-sub ${box} shrink-0 border-2 border-black flex items-center justify-center overflow-hidden`}
      title={label}
      data-testid="mod-icon"
    >
      {src && !failed ? (
        <img
          src={src}
          alt=""
          loading="lazy"
          onError={() => setFailed(true)}
          className="w-full h-full object-cover"
        />
      ) : (
        <span className={`font-pixel ${text} text-[#8fdf76]`}>{initialsOf(label)}</span>
      )}
    </div>
  );
};

interface BadgeProps {
  tone: string;
  title?: string;
  children: React.ReactNode;
}

const Badge: React.FC<BadgeProps> = ({ tone, title, children }) => (
  <span
    title={title}
    className={`inline-flex items-center gap-1 px-1.5 py-0.5 border text-[9px] font-mono-code leading-none whitespace-nowrap ${tone}`}
  >
    {children}
  </span>
);

type StatusFilter =
  | 'all'
  | 'enabled'
  | 'disabled_user'
  | 'disabled_platform'
  | 'incompatible'
  | 'missing_deps'
  | 'duplicate'
  | 'unparsed';

const STATUS_FILTERS: Array<{ id: StatusFilter; label: string }> = [
  { id: 'all', label: '全部状态' },
  { id: 'enabled', label: '已启用' },
  { id: 'disabled_user', label: '用户禁用' },
  { id: 'disabled_platform', label: '平台禁用' },
  { id: 'incompatible', label: '不兼容' },
  { id: 'missing_deps', label: '缺失依赖' },
  { id: 'duplicate', label: '重复' },
  { id: 'unparsed', label: '无法解析' },
];

function matchesStatusFilter(mod: ModEntry, filter: StatusFilter): boolean {
  switch (filter) {
    case 'all':
      return true;
    case 'enabled':
      return mod.enabled;
    case 'disabled_user':
      return !mod.enabled && mod.disabled_by === 'user';
    case 'disabled_platform':
      return !mod.enabled && mod.disabled_by === 'platform';
    case 'incompatible':
      return !mod.compatible;
    case 'missing_deps':
      return hasMissingDeps(mod);
    case 'duplicate':
      return Boolean(mod.duplicate_of);
    case 'unparsed':
      return Boolean(mod.parse_error);
    default:
      return true;
  }
}

interface ConfirmState {
  kind: 'force-enable' | 'enable' | 'disable' | 'delete';
  mod: ModEntry;
}

/** A problem class's worst-case tone (red = must-fix, amber = informational). */
type DiagSeverity = 'red' | 'amber';

/** One row in the diagnostics dialog (a single detected problem). */
interface DiagRow {
  key: string;
  /** Bold primary label. */
  primary: string;
  /** Inline detail shown after the primary label. */
  detail?: string;
  /** Dimmed secondary line. */
  secondary?: string;
  /** When present the row is interactive (opens this mod's detail drawer). */
  mod?: ModEntry;
  /** Dependency status, kept for a `data-*` attribute only. */
  depStatus?: DepStatus;
  /** Backend disabled-reason enum, kept for a `data-*` attribute only. */
  reasonCode?: string;
}

interface DiagSection {
  id: string;
  label: string;
  severity: DiagSeverity;
  rows: DiagRow[];
  /** Unit shown after the row count (the four dep groups count dependencies). */
  countLabel?: string;
  /** Informational sections (platform-disabled) never count as problems. */
  informational?: boolean;
}

/**
 * States in which the mod files may be edited. A `CRASHED` instance has no
 * running process, so its mods are just as safe to edit as a stopped one.
 * Anything starting/running/stopping is locked (the jar is in use).
 */
const MOD_WRITABLE_STATES = ['STOPPED', 'CRASHED'];

function isModWritable(serverState?: string): boolean {
  return serverState !== undefined && MOD_WRITABLE_STATES.includes(serverState);
}

export const ModsPanel: React.FC<ModsPanelProps> = ({ instanceId, serverState, recoveryNeeded = false }) => {
  const writable = isModWritable(serverState) && !recoveryNeeded;
  const locked = !writable;
  const crashed = serverState === 'CRASHED';

  const listUrl = `/api/instances/${encodeURIComponent(instanceId)}/mods`;
  const [state, setState] = useState<LoadState>('loading');
  const [data, setData] = useState<ModsResponse | null>(null);
  const [error, setError] = useState('');
  const [softError, setSoftError] = useState('');
  const [refreshing, setRefreshing] = useState(false);

  const [query, setQuery] = useState('');
  const [statusFilter, setStatusFilter] = useState<StatusFilter>('all');

  // --- Scanner state. The list is cache-first (never blocks on the provider
  // network); scans/refreshes run as background tasks and are polled. ---
  const [scan, setScan] = useState<ScanStatus | null>(null);
  const [scanBusy, setScanBusy] = useState(false);
  const [scanError, setScanError] = useState('');
  const [scanMenuOpen, setScanMenuOpen] = useState(false);
  const [refreshBusy, setRefreshBusy] = useState(false);
  const scanMenuRef = useRef<HTMLDivElement>(null);
  const pollTimerRef = useRef<number | null>(null);
  const pollTokenRef = useRef(0);
  const instanceIdRef = useRef(instanceId);
  instanceIdRef.current = instanceId;
  const lifetimeRef = useRef(new AbortController());
  const listRequestRef = useRef(0);
  const detailRequestRef = useRef(0);
  const pollInFlightRef = useRef(false);
  const coldAutoRef = useRef(false);
  const pendingRefreshRef = useRef<string | null>(null);
  const prevScanningRef = useRef(false);
  const pollFailuresRef = useRef(0);

  const [pending, setPending] = useState<{ file: string; action: string } | null>(null);
  const [actionError, setActionError] = useState('');
  const [notice, setNotice] = useState('');
  const [confirm, setConfirm] = useState<ConfirmState | null>(null);

  const [detailFile, setDetailFile] = useState<string | null>(null);
  const [detail, setDetail] = useState<ModEntry | null>(null);
  const [detailState, setDetailState] = useState<LoadState>('loading');
  const [detailError, setDetailError] = useState('');

  const [descriptionProvider, setDescriptionProvider] = useState<string | null>(null);
  const [description, setDescription] = useState<ModDescription | null>(null);
  const [descriptionLoading, setDescriptionLoading] = useState(false);
  const [descriptionError, setDescriptionError] = useState('');
  const descriptionAbortRef = useRef<AbortController | null>(null);
  const descriptionRequestRef = useRef(0);
  const closeDescription = useCallback(() => {
    descriptionAbortRef.current?.abort();
    descriptionRequestRef.current += 1;
    setDescriptionProvider(null);
    setDescription(null);
    setDescriptionError('');
    setDescriptionLoading(false);
  }, []);
  const fetchDescription = useCallback(async (mod: ModEntry, provider: string) => {
    if (!descriptionProvidersOf(mod).some((ref) => ref.provider === provider)) return;
    descriptionAbortRef.current?.abort();
    const controller = new AbortController();
    descriptionAbortRef.current = controller;
    const request = ++descriptionRequestRef.current;
    const captured = instanceId;
    setDescriptionProvider(provider);
    setDescription(null);
    setDescriptionError('');
    setDescriptionLoading(true);
    try {
      const response = await fetch(`${listUrl}/${encodeURIComponent(mod.file)}/description?provider=${encodeURIComponent(provider)}`, {
        credentials: 'include', headers: { Accept: 'application/json' }, signal: controller.signal,
      });
      const body: unknown = await response.json().catch(() => null);
      if (!response.ok) throw new Error(readMessage(body) || `HTTP ${response.status}`);
      const parsed = normalizeDescription(body);
      if (!parsed || !['markdown', 'html'].includes(parsed.format)) throw new Error('平台介绍格式无法识别');
      if (controller.signal.aborted || request !== descriptionRequestRef.current || captured !== instanceIdRef.current) return;
      setDescription(parsed);
    } catch (err) {
      if (!controller.signal.aborted && request === descriptionRequestRef.current && captured === instanceIdRef.current)
        setDescriptionError(err instanceof Error ? err.message : '无法获取平台介绍');
    } finally {
      if (!controller.signal.aborted && request === descriptionRequestRef.current && captured === instanceIdRef.current) setDescriptionLoading(false);
    }
  }, [instanceId, listUrl]);
  const [diagOpen, setDiagOpen] = useState(false);
  const diagDialogRef = useRef<HTMLDivElement>(null);

  const hasDataRef = useRef(false);
  useEffect(() => {
    hasDataRef.current = data !== null;
  }, [data]);


  useEffect(() => {
    instanceIdRef.current = instanceId;
  }, [instanceId]);

  /** Stops the "/mods/scan" poll timer (idempotent). */
  const stopPolling = useCallback(() => {
    if (pollTimerRef.current !== null) {
      window.clearInterval(pollTimerRef.current);
      pollTimerRef.current = null;
    }
  }, []);

  // Reset every piece of state whenever the instance changes, and cancel any
  // in-flight poll so a late response from the previous instance is ignored.
  useEffect(() => {
    pollTokenRef.current += 1;
    lifetimeRef.current.abort();
    lifetimeRef.current = new AbortController();
    listRequestRef.current += 1;
    detailRequestRef.current += 1;
    closeDescription();
    pollInFlightRef.current = false;
    stopPolling();
    setState('loading');
    setData(null);
    setError('');
    setSoftError('');
    setRefreshing(false);
    setQuery('');
    setStatusFilter('all');
    setPending(null);
    setActionError('');
    setNotice('');
    setConfirm(null);
    setDetailFile(null);
    setDetail(null);
    setDetailState('loading');
    setDetailError('');
    setDiagOpen(false);
    setScan(null);
    setScanBusy(false);
    setScanError('');
    setScanMenuOpen(false);
    setRefreshBusy(false);
    coldAutoRef.current = false;
    pendingRefreshRef.current = null;
    prevScanningRef.current = false;
    pollFailuresRef.current = 0;
    return () => {
      pollTokenRef.current += 1;
      listRequestRef.current += 1;
      detailRequestRef.current += 1;
      lifetimeRef.current.abort();
      descriptionAbortRef.current?.abort();
      stopPolling();
    };
  }, [instanceId, stopPolling, closeDescription]);

  // Diagnostics dialog: focus the dialog on open, close on Escape, restore
  // focus on close, and lock background scrolling while it is open (house
  // modal pattern, mirroring HomePanel).
  useEffect(() => {
    if (!diagOpen) return;
    const previouslyFocused = document.activeElement as HTMLElement | null;
    const previousOverflow = document.body.style.overflow;
    document.body.style.overflow = 'hidden';
    diagDialogRef.current?.focus();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        setDiagOpen(false);
      }
    };
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('keydown', onKeyDown);
      document.body.style.overflow = previousOverflow;
      if (previouslyFocused && typeof previouslyFocused.focus === 'function') {
        previouslyFocused.focus();
      }
    };
  }, [diagOpen]);

  // Close the scan mode menu when clicking anywhere outside it.
  useEffect(() => {
    if (!scanMenuOpen) return;
    const onDown = (event: MouseEvent) => {
      if (scanMenuRef.current && !scanMenuRef.current.contains(event.target as Node)) {
        setScanMenuOpen(false);
      }
    };
    document.addEventListener('mousedown', onDown);
    return () => document.removeEventListener('mousedown', onDown);
  }, [scanMenuOpen]);

  // Authoritative refresh. The list is kept on screen while a refresh is in
  // flight so a successful write never blanks the view.
  const load = useCallback(async () => {
    if (!instanceId) {
      setData(null);
      setState('ready');
      return;
    }
    const request = ++listRequestRef.current;
    const signal = lifetimeRef.current.signal;
    const current = () => !signal.aborted && request === listRequestRef.current && instanceId === instanceIdRef.current;
    if (!hasDataRef.current) setState('loading');
    setRefreshing(true);
    setError('');
    setSoftError('');
    try {
      const response = await fetch(listUrl, {
        method: 'GET',
        headers: { Accept: 'application/json' },
        credentials: 'include', signal,
      });
      if (!response.ok) {
        const body = await response.json().catch(() => null);
        throw new Error(readMessage(body) || `HTTP ${response.status}`);
      }
      const body: unknown = await response.json().catch(() => null);
      if (!current()) return;
      const parsed = normalizeResponse(body);
      if (!parsed) throw new Error('服务端返回的模组数据格式无法识别');
      setData(parsed);
      setState('ready');
    } catch (err) {
      if (!current()) return;
      const message = err instanceof Error ? err.message : '无法获取模组列表';
      if (hasDataRef.current) {
        setState('ready');
        setSoftError(message);
      } else {
        setData(null);
        setError(message);
        setState('error');
      }
    } finally {
      if (current()) setRefreshing(false);
    }
  }, [instanceId, listUrl]);

  useEffect(() => {
    void load();
  }, [load]);

  // --- Scanner: derived status, polling, start ---------------------------------

  const scanning = scan?.running ?? data?.scanning ?? false;
  const stale = scan?.stale ?? data?.stale ?? false;
  const staleReason = scan?.stale_reason ?? data?.stale_reason ?? null;
  const lastScan = scan?.last ?? data?.last_scan ?? null;
  /**
   * No scan has ever completed and the cached list is empty → the index is
   * still being built. The backend is explicit about this (`has_completed_scan
   * === false`); we never guess from a bare empty list.
   */
  const cold = data !== null && data.mods.length === 0 && data.has_completed_scan === false;

  /** One `GET /mods/scan` read; ignores responses from a superseded instance. */
  const refreshScanStatus = useCallback(async (): Promise<ScanStatus | null> => {
    const captured = instanceId;
    const token = pollTokenRef.current;
    try {
      const response = await fetch(`${listUrl}/scan`, {
        method: 'GET',
        headers: { Accept: 'application/json' },
        credentials: 'include', signal: lifetimeRef.current.signal,
      });
      if (token !== pollTokenRef.current || captured !== instanceIdRef.current) return null;
      if (!response.ok) return null;
      const body: unknown = await response.json().catch(() => null);
      if (token !== pollTokenRef.current || captured !== instanceIdRef.current) return null;
      const parsed = normalizeScanStatus(body);
      if (parsed) setScan(parsed);
      return parsed;
    } catch {
      return null;
    }
  }, [instanceId, listUrl]);

  const beginPolling = useCallback(() => {
    stopPolling();
    const token = pollTokenRef.current;
    const captured = instanceId;
    const tick = async () => {
      if (token !== pollTokenRef.current || captured !== instanceIdRef.current) return;
      if (pollInFlightRef.current) return;
      pollInFlightRef.current = true;
      const status = await refreshScanStatus();
      if (token === pollTokenRef.current) pollInFlightRef.current = false;
      if (token !== pollTokenRef.current || captured !== instanceIdRef.current) return;
      if (status) {
        pollFailuresRef.current = 0;
        if (!status.running) stopPolling();
      } else {
        // Transient error: keep polling, but never forever.
        pollFailuresRef.current += 1;
        if (pollFailuresRef.current >= 10) { stopPolling(); setScanError('暂时无法确认扫描进度，请重新读取状态（已保留缓存）。'); }
      }
    };
    void tick();
    pollTimerRef.current = window.setInterval(() => void tick(), 1500);
  }, [instanceId, refreshScanStatus, stopPolling]);

  /** Starts an incremental or full scan. Scans are read-only, so they are
   * allowed in every instance state (even RUNNING) — unlike enable/disable. */
  const startScan = useCallback(
    async (mode: 'incremental' | 'full') => {
      if (!instanceId) return;
      const signal = lifetimeRef.current.signal;
      const current = () => !signal.aborted && instanceId === instanceIdRef.current;
      setScanMenuOpen(false);
      setScanBusy(true);
      setScanError('');
      setActionError('');
      setNotice('');
      try {
        const response = await fetch(`${listUrl}/scan`, {
          method: 'POST',
          headers: {
            'Content-Type': 'application/json',
            Origin: window.location.origin,
            'X-MCS-Request': '1',
          },
          credentials: 'include', signal,
          body: JSON.stringify({ mode }),
        });
        if (!response.ok) {
          const body = await response.json().catch(() => null);
          throw new Error(readMessage(body) || `HTTP ${response.status}`);
        }
        const body: unknown = await response.json().catch(() => null);
        if (!current()) return;
        const task = body && typeof body === 'object' ? (body as Record<string, unknown>) : {};
        setScan((prev) => ({
          running: true,
          task_id: strOrNull(task.task_id),
          scan_id: strOrNull(task.scan_id),
          last: prev?.last ?? lastScan,
          stale: prev?.stale ?? stale,
          stale_reason: prev?.stale_reason ?? staleReason,
        }));
        setNotice(
          mode === 'full'
            ? '已开始全量扫描：强制重新哈希并重新解析每个 jar 以重建索引（只读取 mods 目录，不会修改 jar 文件）…'
            : '已开始增量扫描：只处理新增 / 变化的模组文件…',
        );
        beginPolling();
      } catch (err) {
        if (current()) setScanError(err instanceof Error ? err.message : '无法启动扫描');
      } finally {
        if (current()) setScanBusy(false);
      }
    },
    [instanceId, listUrl, beginPolling, lastScan, stale, staleReason],
  );

  const loadDetail = useCallback(
    async (file: string) => {
      const request = ++detailRequestRef.current;
      const signal = lifetimeRef.current.signal;
      const current = () => !signal.aborted && request === detailRequestRef.current && instanceId === instanceIdRef.current;
      setDetailState('loading');
      setDetailError('');
      try {
        const response = await fetch(`${listUrl}/${encodeURIComponent(file)}`, {
          method: 'GET',
          headers: { Accept: 'application/json' },
          credentials: 'include', signal,
        });
        if (!response.ok) {
          const body = await response.json().catch(() => null);
          throw new Error(readMessage(body) || `HTTP ${response.status}`);
        }
        const body: unknown = await response.json().catch(() => null);
        if (!current()) return;
        const raw =
          body && typeof body === 'object' && !Array.isArray(body) && 'mod' in (body as object)
            ? (body as { mod: unknown }).mod
            : body;
        const parsed = normalizeMod(raw);
        if (!parsed) throw new Error('服务端返回的模组详情格式无法识别');
        setDetail(parsed);
        setDetailState('ready');
      } catch (err) {
        if (!current()) return;
        setDetailError(err instanceof Error ? err.message : '无法获取模组详情');
        setDetailState('error');
      }
    },
    [listUrl, instanceId],
  );

  const openDetail = useCallback(
    (mod: ModEntry) => {
      closeDescription();
      setDetailFile(mod.file);
      setDetail(mod);
      setDetailState('loading');
      setDetailError('');
      void loadDetail(mod.file);
    },
    [loadDetail, closeDescription],
  );

  const closeDetail = useCallback(() => {
    detailRequestRef.current += 1;
    closeDescription();
    setDetailFile(null);
    setDetail(null);
    setDetailError('');
  }, [closeDescription]);

  // When a scan/refresh transitions from running to idle, reload the cached
  // list (and, for a single-mod refresh, that exact item's detail). Existing
  // data stays on screen throughout; a failed task never blanks the view.
  useEffect(() => {
    const was = prevScanningRef.current;
    prevScanningRef.current = scanning;
    if (was && !scanning) {
      void load();
      const pending = pendingRefreshRef.current;
      pendingRefreshRef.current = null;
      if (pending && detailFile === pending) void loadDetail(pending);
      if (pending) {
        setNotice(lastScan?.status === 'ok' ? `已刷新 ${pending} 的信息与图标。` : '刷新任务未成功完成，已保留现有数据。');
      }
    }
  }, [scanning, load, loadDetail, detailFile, lastScan]);

  // Start polling whenever the backend reports a running task (e.g. an install
  // finished and auto-triggered a scan), without double-starting the timer.
  useEffect(() => {
    if (scanning && pollTimerRef.current === null) beginPolling();
  }, [scanning, beginPolling]);

  // Cold, never-scanned instance: kick off the first incremental scan once and
  // show “正在建立模组索引…” instead of a misleading “暂无模组”.
  useEffect(() => {
    if (!data || scanning || scanBusy || coldAutoRef.current) return;
    if (data.has_completed_scan === false && data.mods.length === 0) {
      coldAutoRef.current = true;
      void startScan('incremental');
    }
  }, [data, scanning, scanBusy, startScan]);

  /** Single-mod async refresh (drawer): re-parse + re-enrich one jar without a
   * global scan. Allowed in every instance state (read-only), polled to
   * completion, then the exact selected item is reloaded. */
  const refreshMod = useCallback(
    async (file: string) => {
      if (!instanceId || refreshBusy) return;
      const signal = lifetimeRef.current.signal;
      const current = () => !signal.aborted && instanceId === instanceIdRef.current;
      setRefreshBusy(true);
      setActionError('');
      setNotice('');
      try {
        const response = await fetch(`${listUrl}/${encodeURIComponent(file)}/refresh`, {
          method: 'POST',
          headers: { Origin: window.location.origin, 'X-MCS-Request': '1' },
          credentials: 'include', signal,
        });
        if (!response.ok) {
          const body = await response.json().catch(() => null);
          throw new Error(readMessage(body) || `HTTP ${response.status}`);
        }
        const body: unknown = await response.json().catch(() => null);
        if (!current()) return;
        const task = body && typeof body === 'object' ? (body as Record<string, unknown>) : {};
        pendingRefreshRef.current = file;
        setScan((prev) => ({
          running: true,
          task_id: strOrNull(task.task_id),
          scan_id: strOrNull(task.scan_id),
          last: prev?.last ?? lastScan,
          stale: prev?.stale ?? stale,
          stale_reason: prev?.stale_reason ?? staleReason,
        }));
        setNotice(`已开始刷新 ${file} 的信息与图标…`);
        beginPolling();
      } catch (err) {
        if (!current()) return;
        setActionError(
          `刷新失败：${err instanceof Error ? err.message : '未知错误'}（已保留现有数据）`,
        );
      } finally {
        if (current()) setRefreshBusy(false);
      }
    },
    [instanceId, listUrl, beginPolling, refreshBusy, lastScan, stale, staleReason],
  );

  // Every write goes through here: disable all controls, then re-read the
  // authoritative list instead of assuming the mutation took effect.
  const mutate = useCallback(
    async (mod: ModEntry, action: 'enable' | 'disable' | 'delete', options?: { force?: boolean }) => {
      if (!instanceId || !writable || mod.is_bridge || (action === 'delete' ? !mod.deletable : !mod.toggleable)) return;
      const signal = lifetimeRef.current.signal;
      const current = () => !signal.aborted && instanceId === instanceIdRef.current;
      setPending({ file: mod.file, action });
      setActionError('');
      setNotice('');
      try {
        const headers: Record<string, string> = {
          Origin: window.location.origin,
          'X-MCS-Request': '1',
        };
        let body: string | undefined;
        if (action === 'enable') {
          headers['Content-Type'] = 'application/json';
          body = JSON.stringify({ force: options?.force === true });
        } else if (action === 'disable') {
          headers['Content-Type'] = 'application/json';
          body = JSON.stringify({});
        }
        const url =
          action === 'delete'
            ? `${listUrl}/${encodeURIComponent(mod.file)}`
            : `${listUrl}/${encodeURIComponent(mod.file)}/${action}`;
        const response = await fetch(url, {
          method: action === 'delete' ? 'DELETE' : 'POST',
          headers,
          credentials: 'include', signal,
          body,
        });
        if (!current()) return;
        if (response.ok) {
          const verb = action === 'enable' ? '启用' : action === 'disable' ? '禁用' : '删除';
          setNotice(`已${verb} ${mod.file}，正在从服务端重新加载列表…`);
          setConfirm(null);
          await load();
        } else {
          const responseBody = await response.json().catch(() => null);
          if (!current()) return;
          const message = readMessage(responseBody);
          setActionError(message || `操作失败（HTTP ${response.status}）`);
          // Keep the confirmation open on failure so the verbatim message is visible.
        }
      } catch (err) {
        if (current()) setActionError(err instanceof Error ? `网络异常：${err.message}` : '网络异常，操作未执行');
      } finally {
        if (current()) setPending(null);
      }
    },
    [instanceId, listUrl, load, writable],
  );

  const requestToggle = useCallback(
    (mod: ModEntry) => {
      if (mod.enabled) {
        void mutate(mod, 'disable');
        return;
      }
      if (needsForceEnable(mod)) {
        setActionError('');
        setConfirm({ kind: 'force-enable', mod });
        return;
      }
      void mutate(mod, 'enable', { force: false });
    },
    [mutate],
  );

  const requestDelete = useCallback((mod: ModEntry) => {
    setActionError('');
    setConfirm({ kind: 'delete', mod });
  }, []);

  const inFlight = pending !== null;
  const controlsDisabled = locked || inFlight;

  const filtered = useMemo(() => {
    const mods = data?.mods ?? [];
    const q = query.trim().toLowerCase();
    return mods.filter((mod) => {
      if (!matchesStatusFilter(mod, statusFilter)) return false;
      if (!q) return true;
      const haystack = `${mod.name ?? ''} ${mod.mod_id ?? ''} ${mod.version ?? ''} ${mod.file}`.toLowerCase();
      return haystack.includes(q);
    });
  }, [data, query, statusFilter]);

  const counts = data?.counts ?? null;

  // Read-only diagnostics: grouped, stable, one problem per row. Derived from
  // the same per-mod fields the backend returns (`dependencies[].satisfied`,
  // `compatible`, `duplicate_of`, `parse_error`, `disabled_by`) — no new
  // endpoint and nothing fabricated.
  const diagnostics = useMemo(() => {
    const mods = data?.mods ?? [];
    const mcVersion = data?.mc_version || '未知';
    const loaderLabel = `${data?.loader || 'vanilla'}${data?.loader_version ? ` ${data.loader_version}` : ''}`;

    // 前置依赖诊断 — one short row per problem dependency edge, classified by
    // the backend `status`. `satisfied`/`no_problem`/`unknown` edges (including
    // non-applying `breaks`/`recommends`) are never rendered as problems, and a
    // *disabled* requester contributes nothing: its dependencies are still
    // shown in its detail drawer, but they are not active server issues.
    const missingRows: DiagRow[] = [];
    const conflictRows: DiagRow[] = [];
    const disabledDepRows: DiagRow[] = [];
    const versionMismatchRows: DiagRow[] = [];
    for (const mod of mods) {
      if (!mod.enabled) continue;
      for (const dep of mod.dependencies) {
        const status = dep.status;
        const severity = depSeverity(status);
        if (severity === null) continue;
        const base = {
          key: `${status}-${mod.file}-${dep.mod_id}`,
          primary: displayName(mod),
          mod,
          depStatus: status,
        };
        if (status === 'missing') {
          missingRows.push({
            ...base,
            detail: `→ 缺少 ${dep.mod_id}（需要 ${dep.version_range ?? '任意版本'}）`,
          });
        } else if (status === 'conflict') {
          conflictRows.push({
            ...base,
            detail: `与 ${dep.mod_id} 冲突（不兼容 ${dep.mod_id} ${dep.version_range ?? '当前版本'}）`,
          });
        } else if (status === 'disabled') {
          disabledDepRows.push({
            ...base,
            detail: `需要 ${dep.mod_id}，但 ${dep.mod_id} 已被平台禁用`,
          });
        } else {
          const range = dep.version_range ? ` ${dep.version_range}` : '';
          versionMismatchRows.push({
            ...base,
            detail: `需要 ${dep.mod_id}${range}，实例中为 ${dep.provider_version ?? '未知版本'}`,
          });
        }
      }
    }

    // 与当前版本不兼容 — declared range vs the instance's actual versions.
    const incompatibleRows: DiagRow[] = mods
      .filter((mod) => !mod.compatible)
      .map((mod) => {
        const declared = [
          `声明 MC ${mod.mc_range ?? '未声明'}`,
          mod.loader_range ? `加载器 ${mod.loader_range}` : null,
        ]
          .filter((part): part is string => Boolean(part))
          .join(' · ');
        const reason = mod.incompatible_reason ? ` · ${mod.incompatible_reason}` : '';
        return {
          key: `incompatible-${mod.file}`,
          primary: displayName(mod),
          detail: declared,
          secondary: `实际 MC ${mcVersion} · ${loaderLabel}${reason}`,
          mod,
        };
      });

    // 重复的 mod id — group files sharing an id; only real collisions listed.
    const idGroups = new Map<string, ModEntry[]>();
    for (const mod of mods) {
      const key = mod.duplicate_of ?? mod.mod_id;
      if (!key) continue;
      const group = idGroups.get(key);
      if (group) group.push(mod);
      else idGroups.set(key, [mod]);
    }
    const duplicateRows: DiagRow[] = [];
    for (const [id, group] of idGroups) {
      if (!group.some((mod) => mod.duplicate_of)) continue;
      const files = group.map((mod) => mod.file).sort((a, b) => a.localeCompare(b));
      duplicateRows.push({
        key: `duplicate-${id}`,
        primary: id,
        detail: `${files.length} 个文件共用该 id`,
        secondary: files.join('、'),
      });
    }

    // 无法解析元数据 — rows of the raw file name.
    const unparsedRows: DiagRow[] = mods
      .filter((mod) => mod.parse_error)
      .map((mod) => ({
        key: `unparsed-${mod.file}`,
        primary: mod.file,
        secondary: mod.parse_error ?? undefined,
        mod,
      }));

    // 平台已禁用 — informational (amber), not a must-fix error. The reason is
    // the Chinese `disabled_reason_label`, never the raw backend enum.
    const platformRows: DiagRow[] = mods
      .filter((mod) => !mod.enabled && mod.disabled_by === 'platform')
      .map((mod) => ({
        key: `platform-${mod.file}`,
        primary: displayName(mod),
        detail: disabledReasonLabel(mod) ?? '平台已禁用',
        secondary: mod.file,
        mod,
        reasonCode: mod.disabled_reason ?? undefined,
      }));

    const byName = (a: DiagRow, b: DiagRow) => a.primary.localeCompare(b.primary);
    const sections: DiagSection[] = [];
    if (missingRows.length > 0) {
      sections.push({
        id: 'missing',
        label: '缺少前置依赖',
        severity: 'red',
        countLabel: '个依赖',
        rows: missingRows.sort(byName),
      });
    }
    if (conflictRows.length > 0) {
      sections.push({
        id: 'conflict',
        label: '版本冲突',
        severity: 'red',
        countLabel: '个依赖',
        rows: conflictRows.sort(byName),
      });
    }
    if (disabledDepRows.length > 0) {
      sections.push({
        id: 'disabled_dep',
        label: '依赖的模组已被禁用',
        severity: 'amber',
        countLabel: '个依赖',
        rows: disabledDepRows.sort(byName),
      });
    }
    if (versionMismatchRows.length > 0) {
      sections.push({
        id: 'version_mismatch',
        label: '依赖版本不一致',
        severity: 'amber',
        countLabel: '个依赖',
        rows: versionMismatchRows.sort(byName),
      });
    }
    if (incompatibleRows.length > 0) {
      sections.push({
        id: 'incompatible',
        label: '与当前版本不兼容',
        severity: 'red',
        rows: incompatibleRows.sort(byName),
      });
    }
    if (duplicateRows.length > 0) {
      sections.push({ id: 'duplicate', label: '重复的 mod id', severity: 'amber', rows: duplicateRows.sort(byName) });
    }
    if (unparsedRows.length > 0) {
      sections.push({ id: 'unparsed', label: '无法解析元数据', severity: 'red', rows: unparsedRows.sort(byName) });
    }
    if (platformRows.length > 0) {
      sections.push({
        id: 'platform',
        label: '平台已禁用',
        severity: 'amber',
        informational: true,
        rows: platformRows.sort(byName),
      });
    }

    // The summary counts only real problems (not the informational platform
    // section), de-duplicated exactly like the sections above. The platform
    // section is surfaced separately as a count of informational notes (never
    // "0 项问题").
    const total = sections
      .filter((section) => !section.informational)
      .reduce((sum, section) => sum + section.rows.length, 0);
    const informationalCount = sections
      .filter((section) => section.informational)
      .reduce((sum, section) => sum + section.rows.length, 0);
    const severity: DiagSeverity = sections.some(
      (section) => !section.informational && section.severity === 'red',
    )
      ? 'red'
      : 'amber';
    return { sections, total, severity, informationalCount };
  }, [data]);

  // Clicking a diagnostics row: close the dialog, drop any filter that would
  // hide the mod, then open its existing detail drawer.
  const jumpToMod = useCallback(
    (mod: ModEntry) => {
      setDiagOpen(false);
      if (!matchesStatusFilter(mod, statusFilter)) setStatusFilter('all');
      const q = query.trim().toLowerCase();
      if (q) {
        const haystack =
          `${mod.name ?? ''} ${mod.mod_id ?? ''} ${mod.version ?? ''} ${mod.file}`.toLowerCase();
        if (!haystack.includes(q)) setQuery('');
      }
      openDetail(mod);
    },
    [statusFilter, query, openDetail],
  );

  return (
    <div className="mc-panel flex flex-col w-full" data-testid="mods-panel">
      {/* Header + status bar */}
      <div className="bg-[#171a15] px-4 py-3 border-b-2 border-black space-y-3">
        <div className="flex items-center justify-between gap-3 flex-wrap">
          <div className="flex items-center gap-2 min-w-0">
            <Package size={16} className="shrink-0 text-[#8fdf76]" />
            <div className="min-w-0">
              <div className="font-pixel text-xs text-[#e5c158]">模组管理</div>
              <div className="text-[10px] font-mono-code text-[#8e9988] flex items-center gap-2 flex-wrap">
                {data ? (
                  <>
                    <span>MC 版本 {data.mc_version || '未知'}</span>
                    <span>·</span>
                    <span>
                      {data.loader || 'vanilla'} {data.loader_version || ''}
                    </span>
                  </>
                ) : (
                  <span>实例级模组列表</span>
                )}
              </div>
            </div>
          </div>
          <button
            type="button"
            onClick={() => { void load(); if (scanning || scanError) { pollFailuresRef.current = 0; setScanError(''); beginPolling(); } }}
            disabled={refreshing}
            className="p-1.5 text-[#97a391] hover:text-white hover:bg-[#2b3327] border border-transparent hover:border-black transition-colors disabled:opacity-50"
            title="重新从服务端读取"
          >
            <RefreshCw size={14} className={refreshing ? 'animate-spin' : ''} />
          </button>
        </div>

        {/* Scanner controls. The list is cache-first and never blocks on the
            provider network; scan/refresh only read `mods/`, so they remain
            available in every instance state (including RUNNING) — unlike the
            enable / disable / delete mutations below. */}
        <div className="flex items-center gap-2 flex-wrap">
          <div className="relative" ref={scanMenuRef}>
            <div className="flex">
              <button
                type="button"
                data-testid="mods-scan"
                onClick={() => void startScan('incremental')}
                disabled={scanning || scanBusy || !instanceId}
                title="增量扫描：只处理新增 / 变化的模组文件（推荐）"
                className="mc-btn mc-btn-green text-[10px] py-1.5 px-3 flex items-center gap-1.5 disabled:opacity-50"
              >
                {scanning || scanBusy ? (
                  <Loader2 size={12} className="animate-spin" />
                ) : (
                  <ScanSearch size={12} />
                )}
                扫描
              </button>
              <button
                type="button"
                data-testid="mods-scan-menu"
                aria-label="更多扫描选项"
                aria-expanded={scanMenuOpen}
                onClick={() => setScanMenuOpen((value) => !value)}
                disabled={scanning || scanBusy || !instanceId}
                className="mc-btn mc-btn-gray text-[10px] py-1.5 px-1.5 flex items-center disabled:opacity-50"
              >
                <ChevronDown size={12} />
              </button>
            </div>
            {scanMenuOpen && (
              <div
                data-testid="mods-scan-dropdown"
                className="absolute left-0 top-full mt-1 z-40 w-72 border-2 border-black bg-[#1b1f19] shadow-2xl"
              >
                <button
                  type="button"
                  data-testid="mods-scan-incremental"
                  onClick={() => void startScan('incremental')}
                  className="w-full text-left px-3 py-2 hover:bg-[#242a1f] border-b border-[#2a3124]"
                >
                  <div className="text-[11px] font-pixel text-[#8fdf76]">增量扫描（推荐）</div>
                  <div className="text-[10px] font-mono-code text-[#8e9988] mt-0.5">
                    只处理新增 / 变化的模组文件。
                  </div>
                </button>
                <button
                  type="button"
                  data-testid="mods-scan-full"
                  onClick={() => void startScan('full')}
                  className="w-full text-left px-3 py-2 hover:bg-[#242a1f]"
                >
                  <div className="text-[11px] font-pixel text-[#e5c158]">全量扫描</div>
                  <div className="text-[10px] font-mono-code text-[#8e9988] mt-0.5 leading-relaxed">
                    强制重新哈希并重新解析每个 jar 以重建索引。只读取 mods 目录，不会修改任何 jar 文件。
                  </div>
                </button>
              </div>
            )}
          </div>

          <span
            data-testid="mods-scan-status"
            className="text-[10px] font-mono-code text-[#8e9988] flex items-center gap-1.5"
          >
            {scanning ? (
              <>
                <Loader2 size={11} className="animate-spin text-[#8fdf76]" />
                正在{lastScan?.trigger === 'refresh' ? '刷新' : '扫描'}模组索引…
              </>
            ) : lastScan ? (
              <>
                <Clock size={11} />
                上次扫描：{formatTime(lastScan.started_ms)} · {scanStatusLabel(lastScan.status)}
                {scanModeLabel(lastScan.mode) ? `（${scanModeLabel(lastScan.mode)}）` : ''}
              </>
            ) : (
              <span>尚未完成扫描</span>
            )}
          </span>

          {stale && !scanning && (
            <button
              type="button"
              data-testid="mods-update-index"
              onClick={() => void startScan('incremental')}
              disabled={scanBusy}
              className="mc-btn mc-btn-gray text-[9px] py-1 px-2.5 flex items-center gap-1 text-[#e5c158] disabled:opacity-50"
              title="检测到模组目录变化，立即更新索引"
            >
              <RefreshCw size={11} /> 更新索引
            </button>
          )}
        </div>

        {/* Stale hint: the cached list is shown, so the hint is inline and
            never blocks or replaces what we already have. */}
        {stale && !scanning && (
          <div
            data-testid="mods-stale-hint"
            className="flex items-start gap-2 border-2 border-[#5a4a1e] bg-[#241f10] px-3 py-2 text-[11px] text-[#e5c158]"
          >
            <AlertTriangle size={13} className="shrink-0 mt-0.5" />
            <span className="font-mono-code leading-relaxed">
              检测到模组目录发生变化{staleReason ? `（${staleReason}）` : ''}；当前显示缓存的索引，可能不是最新。
              可点击“更新索引”立即重新扫描。
            </span>
          </div>
        )}

        {scanError && (
          <div
            data-testid="mods-scan-error"
            className="flex items-start gap-2 border-2 border-[#6b2b2b] bg-[#241717] px-3 py-2 text-[11px] font-mono-code text-[#f0b0b0]"
          >
            <AlertCircle size={14} className="shrink-0 mt-0.5 text-[#ff6b6b]" />
            <span className="break-words">启动扫描失败：{scanError}</span>
          </div>
        )}

        {lastScan?.status === 'error' && lastScan.error && !scanning && (
          <div
            data-testid="mods-last-scan-error"
            className="flex items-start gap-2 border-2 border-[#6b2b2b] bg-[#241717] px-3 py-2 text-[11px] font-mono-code text-[#f0b0b0]"
          >
            <AlertTriangle size={13} className="shrink-0 mt-0.5 text-[#ff6b6b]" />
            <span className="break-words">上次扫描失败：{lastScan.error}</span>
          </div>
        )}

        {/* Lockout hint: mod jars are editable only while stopped or crashed */}
        {locked && (
          <div
            data-testid="mods-locked-banner"
            className="flex items-start gap-2 border-2 border-[#5a4a1e] bg-[#241f10] px-3 py-2 text-[11px] text-[#e5c158]"
          >
            <Info size={14} className="shrink-0 mt-0.5" />
            <span className="font-mono-code leading-relaxed">
              当前实例状态为 {serverState || '未知'}，实例正在运行 / 启动 / 停止中，模组文件可能正被占用。请先
              <span className="text-[#f0d27a]">停止实例</span>
              后再启用 / 禁用 / 删除模组。本版本不会在重启时自动应用任何改动；浏览与诊断仍可正常使用。
            </span>
          </div>
        )}

        {/* Crashed note: no running process, so the mods stay editable */}
        {crashed && (
          <div
            data-testid="mods-crashed-note"
            className="flex items-start gap-2 border-2 border-[#5c1f1f] bg-[#241717] px-3 py-2 text-[11px] text-[#f0b0b0]"
          >
            <AlertTriangle size={14} className="shrink-0 mt-0.5 text-[#ff6b6b]" />
            <span className="font-mono-code leading-relaxed">
              实例已崩溃（CRASHED），没有正在运行的进程，模组仍可安全启用 / 禁用 / 删除。如需恢复运行，请先处理崩溃原因。
            </span>
          </div>
        )}

        {/* Counts chips */}
        {counts && (
          <div className="flex flex-wrap gap-1.5" data-testid="mods-chips">
            <Badge tone="border-[#3b4238] bg-[#1b1e19] text-[#e8ece1]">总计 {counts.total}</Badge>
            <Badge tone="border-[#2b5924] bg-[#183014] text-[#55ff55]">已启用 {counts.enabled}</Badge>
            {counts.disabled_user > 0 && (
              <Badge tone="border-[#3b4238] bg-[#1b1e19] text-[#a4ad9f]">
                用户禁用 {counts.disabled_user}
              </Badge>
            )}
            {counts.disabled_platform > 0 && (
              <Badge tone="border-[#5a4a1e] bg-[#241f10] text-[#e5c158]">
                平台禁用 {counts.disabled_platform}
              </Badge>
            )}
            {counts.incompatible > 0 && (
              <Badge tone="border-[#5c1f1f] bg-[#2a1212] text-[#ff6b6b]">
                不兼容 {counts.incompatible}
              </Badge>
            )}
            {counts.missing_deps > 0 && (
              <Badge tone="border-[#5c1f1f] bg-[#2a1212] text-[#f0b0b0]">
                缺失依赖 {counts.missing_deps}
              </Badge>
            )}
            {counts.conflicts > 0 && (
              <Badge tone="border-[#5c1f1f] bg-[#2a1212] text-[#ff6b6b]">
                版本冲突 {counts.conflicts}
              </Badge>
            )}
            {counts.disabled_deps > 0 && (
              <Badge tone="border-[#5a4a1e] bg-[#241f10] text-[#e5c158]">
                依赖已禁用 {counts.disabled_deps}
              </Badge>
            )}
            {counts.version_mismatch_deps > 0 && (
              <Badge tone="border-[#5a4a1e] bg-[#241f10] text-[#e5c158]">
                依赖版本不一致 {counts.version_mismatch_deps}
              </Badge>
            )}
            {counts.duplicate > 0 && (
              <Badge tone="border-[#5a4a1e] bg-[#241f10] text-[#e5c158]">重复 {counts.duplicate}</Badge>
            )}
            {counts.unparsed > 0 && (
              <Badge tone="border-[#5c1f1f] bg-[#2a1212] text-[#f0b0b0]">
                无法解析 {counts.unparsed}
              </Badge>
            )}
          </div>
        )}
      </div>

      <div className="p-3 sm:p-4 space-y-3">
        {/* Diagnostics summary: one compact control; problem details live in a
            dialog so a large diagnostic set never becomes a wall of text. */}
        {data && (
          <div className="flex items-center gap-2 flex-wrap">
            {diagnostics.total > 0 ? (
              <button
                type="button"
                data-testid="mods-diagnostics-summary"
                data-severity={diagnostics.severity}
                onClick={() => setDiagOpen(true)}
                title="查看问题诊断"
                className={`inline-flex items-center gap-1.5 border-2 px-3 py-1.5 font-pixel text-[10px] transition-colors ${DIAG_PILL_TONES[diagnostics.severity]}`}
              >
                <ShieldAlert size={13} />
                诊断 {diagnostics.total} 项问题
                <ChevronRight size={13} />
              </button>
            ) : diagnostics.informationalCount > 0 ? (
              <button
                type="button"
                data-testid="mods-diagnostics-info"
                data-severity="info"
                onClick={() => setDiagOpen(true)}
                title="查看禁用说明（非问题）"
                className="inline-flex items-center gap-1.5 border-2 border-[#3b4a59] bg-[#141c24] px-3 py-1.5 font-pixel text-[10px] text-[#7fd8ee] transition-colors hover:bg-[#1a2530]"
              >
                <Info size={13} />
                禁用说明 {diagnostics.informationalCount} 项
                <ChevronRight size={13} />
              </button>
            ) : (
              <span
                data-testid="mods-diagnostics-clear"
                className="inline-flex items-center gap-1.5 border-2 border-[#2b5924] bg-[#14240f] px-3 py-1.5 font-pixel text-[10px] text-[#8fdf76]"
              >
                <CheckCircle2 size={13} />
                未发现问题
              </span>
            )}
          </div>
        )}

        {/* Toolbar: search + filters */}
        <div className="border-2 border-black bg-[#1b1f19] px-3 py-2 flex flex-wrap items-center gap-2">
          <div className="relative flex-1 min-w-[180px]">
            <Search size={12} className="absolute left-2 top-1/2 -translate-y-1/2 text-[#717d6b]" />
            <input
              type="text"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              placeholder="搜索 名称 / mod id / 版本 / 文件名…"
              spellCheck={false}
              aria-label="搜索模组"
              className="mc-input w-full !pl-7 !py-1 text-[11px]"
            />
          </div>
          <select
            value={statusFilter}
            onChange={(event) => setStatusFilter(event.target.value as StatusFilter)}
            aria-label="按状态过滤"
            className="mc-input !py-1 text-[11px]"
          >
            {STATUS_FILTERS.map((option) => (
              <option key={option.id} value={option.id}>
                {option.label}
              </option>
            ))}
          </select>
          <span className="text-[10px] font-mono-code text-[#8e9988]">
            {data ? `显示 ${filtered.length} / ${data.mods.length}` : '—'}
          </span>
        </div>

        {/* Action feedback */}
        {actionError && (
          <div
            data-testid="mods-action-error"
            className="flex items-start gap-2 border-2 border-[#6b2b2b] bg-[#241717] px-3 py-2 text-[11px] font-mono-code text-[#f0b0b0]"
          >
            <AlertCircle size={14} className="shrink-0 mt-0.5 text-[#ff6b6b]" />
            <span className="break-words">{actionError}</span>
          </div>
        )}
        {notice && !actionError && (
          <div className="flex items-center gap-2 border-2 border-[#2f5623] bg-[#16220f] px-3 py-2 text-[11px] font-mono-code text-[#55ff55]">
            <CheckCircle2 size={13} className="shrink-0" />
            {notice}
          </div>
        )}

        {/* Soft refresh error (list still visible) */}
        {softError && (
          <div className="flex items-center gap-2 border-2 border-[#5a4a1e] bg-[#241f10] px-3 py-2 text-[11px] font-mono-code text-[#e5c158]">
            <AlertTriangle size={13} className="shrink-0" />
            刷新失败：{softError}
          </div>
        )}

        {/* Body */}
        {state === 'error' ? (
          <div className="border-2 border-black bg-[#1b1e19] px-3 py-4 flex items-center justify-between gap-2 flex-wrap text-[11px] font-mono-code text-[#f0b0b0]">
            <span className="flex items-center gap-2">
              <AlertTriangle size={14} className="text-[#ff6b6b]" /> 获取模组列表失败：{error}
            </span>
            <button
              type="button"
              onClick={() => void load()}
              className="mc-btn mc-btn-gray text-[9px] py-1 px-2"
            >
              重试
            </button>
          </div>
        ) : state === 'loading' && !data ? (
          <div className="flex items-center gap-2 text-[11px] font-mono-code text-[#8e9988] py-10 justify-center">
            <Loader2 size={14} className="animate-spin" /> 正在获取模组列表…
          </div>
        ) : data && !data.mods_dir_exists ? (
          <div className="border-2 border-black bg-[#1b1e19] px-4 py-8 text-center text-[11px] font-mono-code text-[#8e9988]">
            <PackageOpen size={22} className="mx-auto mb-2 text-[#5f6958]" />
            该实例没有 mods 目录（可能不是模组服或尚未创建）。
          </div>
        ) : data && data.mods.length === 0 && (scanning || cold) ? (
          <div
            className="border-2 border-black bg-[#1b1e19] px-4 py-10 text-center text-[11px] font-mono-code text-[#8fdf76]"
            data-testid="mods-indexing"
          >
            <Loader2 size={20} className="mx-auto mb-2 animate-spin" />
            正在建立模组索引…
            {!scanning && <span className="block mt-1 text-[10px] text-[#8e9988]">首次扫描完成前会保持此状态。</span>}
          </div>
        ) : filtered.length === 0 ? (
          <div
            className="text-center text-[#5f6958] py-12 italic text-xs font-mono-code"
            data-testid="mods-empty"
          >
            {data && data.mods.length > 0 ? '没有匹配的模组' : '暂无模组'}
          </div>
        ) : (
          <ul className="flex flex-col gap-2" data-testid="mods-list">
            {filtered.map((mod) => {
              const status = modStatus(mod);
              const busy = inFlight && pending?.file === mod.file;
              const toggleTitle = locked
                ? '实例正在运行 / 启动 / 停止中，请先停止实例后再启用 / 禁用'
                : !mod.toggleable
                  ? mod.is_bridge
                    ? '平台不允许启用 / 禁用内置 bridge 模组'
                    : '该模组不支持启用 / 禁用'
                  : mod.enabled
                    ? '禁用该模组'
                    : '启用该模组';
              const deleteTitle = !mod.deletable
                ? mod.is_bridge
                  ? '平台禁止删除内置 bridge 模组'
                  : '该模组不可删除'
                : locked
                  ? '实例正在运行 / 启动 / 停止中，请先停止实例后再删除'
                  : '删除该模组文件';
              return (
                <li
                  key={mod.file}
                  data-testid="mod-row"
                  data-file={mod.file}
                  data-status={status}
                  data-disabled-reason={mod.disabled_reason ?? undefined}
                  className="mc-panel-sub border-2 border-black"
                >
                  <div className="flex flex-col sm:flex-row sm:items-start gap-2 px-3 py-2.5">
                    <div className="flex items-start gap-2.5 min-w-0 flex-1">
                      <ModIcon src={mod.icon_url} label={displayName(mod)} />
                      <div className="min-w-0 flex-1">
                        <div className="flex items-center gap-2 flex-wrap">
                          <span
                            title={mod.enabled ? '已启用' : '已禁用'}
                            className={`w-2.5 h-2.5 shrink-0 border border-black ${
                              mod.enabled ? 'bg-[#55ff55]' : 'bg-[#5f6958]'
                            }`}
                          />
                          <span className="text-[12px] text-[#e8ece1] break-all">{displayName(mod)}</span>
                          {providerLabel(mod.provider) && (
                            <Badge tone={providerTone(mod.provider)} title="来自模组平台（按文件哈希匹配）">
                              {providerLabel(mod.provider)}
                            </Badge>
                          )}
                          <Badge
                            tone={STATUS_TONES[status]}
                            title={
                              status === 'disabled_platform'
                                ? disabledReasonLabel(mod) ?? '平台已禁用'
                                : undefined
                            }
                          >
                            {STATUS_LABELS[status]}
                          </Badge>
                          {mod.is_bridge && (
                            <Badge tone="border-[#5a4a1e] bg-[#241f10] text-[#e5c158]" title="平台内置 bridge 模组">
                              <Wrench size={9} /> bridge
                            </Badge>
                          )}
                          {hasMissingDeps(mod) && (
                            <Badge tone="border-[#5c1f1f] bg-[#2a1212] text-[#f0b0b0]" title="存在未满足的前置依赖">
                              缺失依赖
                            </Badge>
                          )}
                        </div>
                        <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-[10px] font-mono-code text-[#8e9988]">
                          {mod.mod_id && <span className="text-[#8fdf76] break-all">{mod.mod_id}</span>}
                          {mod.version && <span>v{mod.version}</span>}
                          <span>{formatBytes(mod.size)}</span>
                          {mod.provider_author && <span>作者 {mod.provider_author}</span>}
                          {mod.downloads !== null && <span>下载 {formatCount(mod.downloads)}</span>}
                          {mod.categories.length > 0 && (
                            <span className="text-[#8e9988]">{mod.categories.slice(0, 3).join(' / ')}</span>
                          )}
                        </div>
                        {mod.parse_error && (
                          <div className="mt-1 text-[10px] font-mono-code text-[#f0b0b0]">
                            无法解析该模组的元数据：{mod.parse_error}
                          </div>
                        )}
                        {!mod.enabled && disabledReasonLabel(mod) && (
                          <div className="mt-1 text-[10px] font-mono-code text-[#a4ad9f] break-words">
                            禁用原因：{disabledReasonLabel(mod)}
                          </div>
                        )}
                        {mod.duplicate_of && (
                          <div className="mt-1 text-[10px] font-mono-code text-[#e5c158] break-words">
                            与 {mod.duplicate_of} 重复
                          </div>
                        )}
                      </div>
                    </div>

                    <div className="flex items-center gap-1.5 shrink-0 flex-wrap sm:justify-end">
                      <button
                        type="button"
                        data-testid="mod-toggle"
                        data-file={mod.file}
                        onClick={() => requestToggle(mod)}
                        disabled={controlsDisabled || !mod.toggleable}
                        title={toggleTitle}
                        className={`mc-btn ${
                          mod.enabled ? 'mc-btn-gray' : 'mc-btn-green'
                        } !text-[9px] !px-2.5 !py-1 flex items-center gap-1 disabled:opacity-50`}
                      >
                        {busy && (pending?.action === 'enable' || pending?.action === 'disable') ? (
                          <Loader2 size={11} className="animate-spin" />
                        ) : mod.enabled ? (
                          <PowerOff size={11} />
                        ) : (
                          <Power size={11} />
                        )}
                        {mod.enabled ? '禁用' : '启用'}
                      </button>
                      <button
                        type="button"
                        data-testid="mod-detail"
                        data-file={mod.file}
                        onClick={() => openDetail(mod)}
                        className="mc-btn mc-btn-gray !text-[9px] !px-2.5 !py-1 flex items-center gap-1"
                        title="查看模组信息"
                      >
                        <Info size={11} /> 查看信息
                      </button>
                      <button
                        type="button"
                        data-testid="mod-delete"
                        data-file={mod.file}
                        onClick={() => requestDelete(mod)}
                        disabled={controlsDisabled || !mod.deletable}
                        title={deleteTitle}
                        className="mc-btn mc-btn-red !text-[9px] !px-2.5 !py-1 flex items-center gap-1 disabled:opacity-50"
                      >
                        {busy && pending?.action === 'delete' ? (
                          <Loader2 size={11} className="animate-spin" />
                        ) : (
                          <Trash2 size={11} />
                        )}
                        删除
                      </button>
                    </div>
                  </div>
                </li>
              );
            })}
          </ul>
        )}
      </div>

      {/* Force-enable confirmation (platform-disabled / incompatible) */}
      {confirm && confirm.kind === 'force-enable' && (
        <div
          data-testid="force-enable-dialog"
          className="fixed inset-0 z-50 bg-black/75 flex items-center justify-center p-4"
        >
          <div className="mc-panel bg-[#242823] p-5 max-w-lg w-full border-4 border-black text-[#e8ece1]">
            <div className="flex items-center gap-2 text-[#e5c158] font-pixel text-sm mb-2">
              <AlertTriangle size={18} />
              <span>强制启用该模组？</span>
            </div>
            <p className="text-xs text-[#b8c2b3] font-mono-code leading-relaxed mb-3">
              <span className="text-[#f0d27a]">{displayName(confirm.mod)}</span> 当前为
              {confirm.mod.disabled_by === 'platform' ? '平台禁用' : '禁用'}或与当前实例不兼容。
              启用前请阅读服务端给出的原始原因：
            </p>
            <div className="space-y-2 mb-3">
              {confirm.mod.disabled_detail && (
                <div className="border border-[#5a4a1e] bg-[#241f10] px-2.5 py-2 text-[11px] font-mono-code text-[#e5c158] break-words">
                  <div className="text-[9px] uppercase tracking-wider text-[#a4ad9f] mb-0.5">
                    服务端禁用详情（verbatim）
                  </div>
                  {confirm.mod.disabled_detail}
                </div>
              )}
              {confirm.mod.incompatible_reason && (
                <div className="border border-[#5a4a1e] bg-[#241f10] px-2.5 py-2 text-[11px] font-mono-code text-[#e5c158] break-words">
                  <div className="text-[9px] uppercase tracking-wider text-[#a4ad9f] mb-0.5">
                    不兼容原因（verbatim）
                  </div>
                  {confirm.mod.incompatible_reason}
                </div>
              )}
              {!confirm.mod.disabled_detail && !confirm.mod.incompatible_reason && (
                <div className="text-[11px] font-mono-code text-[#a4ad9f]">
                  服务端未提供更详细的原因。
                </div>
              )}
            </div>
            <div className="mb-3 flex items-start gap-2 border border-[#6b2b2b] bg-[#241717] px-2.5 py-2 text-[11px] font-mono-code text-[#f0b0b0]">
              <AlertTriangle size={13} className="shrink-0 mt-0.5 text-[#ff6b6b]" />
              <span>强制启用可能与服务端冲突，导致服务器在启动时崩溃。请确认你了解风险。</span>
            </div>
            <div className="flex justify-end gap-2 mt-2">
              <button
                type="button"
                onClick={() => setConfirm(null)}
                disabled={inFlight}
                className="mc-btn mc-btn-gray py-2 px-4 text-xs disabled:opacity-50"
              >
                取消
              </button>
              <button
                type="button"
                data-testid="force-enable-confirm"
                onClick={() => void mutate(confirm.mod, 'enable', { force: true })}
                disabled={inFlight}
                className="mc-btn mc-btn-red py-2 px-4 text-xs flex items-center gap-1.5 disabled:opacity-50"
              >
                {inFlight ? <Loader2 size={12} className="animate-spin" /> : <ShieldAlert size={12} />}
                确认强制启用
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Delete confirmation */}
      {confirm && confirm.kind === 'delete' && (
        <div
          data-testid="delete-mod-dialog"
          className="fixed inset-0 z-50 bg-black/75 flex items-center justify-center p-4"
        >
          <div className="mc-panel bg-[#242823] p-5 max-w-md w-full border-4 border-black text-[#e8ece1]">
            <div className="flex items-center gap-2 text-[#e5c158] font-pixel text-sm mb-2">
              <AlertTriangle size={18} />
              <span>确认删除模组文件？</span>
            </div>
            <p className="text-xs text-[#b8c2b3] font-mono-code leading-relaxed mb-3 break-words">
              将删除 <span className="text-[#f0d27a]">{confirm.mod.file}</span>
              {confirm.mod.name ? `（${confirm.mod.name}）` : ''}。此操作不可撤销。
            </p>
            {confirm.mod.is_bridge && (
              <div className="mb-3 text-[10px] font-mono-code text-[#e5c158]">
                该文件是平台内置 bridge，服务端可能会拒绝删除。
              </div>
            )}
            <div className="flex justify-end gap-2 mt-2">
              <button
                type="button"
                onClick={() => setConfirm(null)}
                disabled={inFlight}
                className="mc-btn mc-btn-gray py-2 px-4 text-xs disabled:opacity-50"
              >
                取消
              </button>
              <button
                type="button"
                data-testid="delete-mod-confirm"
                onClick={() => void mutate(confirm.mod, 'delete')}
                disabled={inFlight}
                className="mc-btn mc-btn-red py-2 px-4 text-xs flex items-center gap-1.5 disabled:opacity-50"
              >
                {inFlight ? <Loader2 size={12} className="animate-spin" /> : <Trash2 size={12} />}
                确认删除
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Diagnostics dialog: grouped, scrollable problem list (read-only). */}
      {diagOpen && (
        <div
          className="fixed inset-0 z-50 bg-black/75 flex items-center justify-center p-4"
          onClick={() => setDiagOpen(false)}
        >
          <div
            ref={diagDialogRef}
            role="dialog"
            aria-modal="true"
            aria-labelledby="mods-diagnostics-title"
            tabIndex={-1}
            onClick={(event) => event.stopPropagation()}
            data-testid="mods-diagnostics-dialog"
            className="mc-panel w-full max-w-2xl max-h-[85vh] flex flex-col bg-[#242823] border-4 border-black text-[#e8ece1] focus:outline-none"
          >
            <div className="bg-[#171a15] px-4 py-3 border-b-2 border-black flex items-start justify-between gap-3 shrink-0">
              <div className="flex items-start gap-2 min-w-0">
                <ShieldAlert
                  size={16}
                  className={`shrink-0 mt-0.5 ${DIAG_HEADER_TEXT[diagnostics.severity]}`}
                />
                <div className="min-w-0">
                  <div id="mods-diagnostics-title" className="font-pixel text-xs text-[#e5c158]">
                    问题诊断
                  </div>
                  <div className="mt-1 text-[10px] font-mono-code text-[#8e9988] break-all">
                    实例 {data?.instance_id || instanceId} · MC {data?.mc_version || '未知'} ·{' '}
                    {data?.loader || 'vanilla'} {data?.loader_version || ''}
                  </div>
                </div>
              </div>
              <button
                type="button"
                onClick={() => setDiagOpen(false)}
                aria-label="关闭问题诊断"
                className="p-1.5 text-[#97a391] hover:text-white hover:bg-[#2b3327] border border-transparent hover:border-black transition-colors shrink-0"
              >
                <X size={16} />
              </button>
            </div>

            <div className="px-4 py-2 border-b-2 border-black bg-[#1b1e19] text-[10px] font-mono-code text-[#a4ad9f] flex items-start gap-1.5 shrink-0">
              <Info size={12} className="shrink-0 mt-0.5 text-[#e5c158]" />
              <span>以下为平台检测到的问题；本 MVP 只做检测与展示，不会自动修复。请停止实例后手动处理。</span>
            </div>

            <div className="flex-1 min-h-0 overflow-y-auto mc-scrollbar p-4 space-y-4">
              {diagnostics.sections.length === 0 ? (
                <div className="flex items-center justify-center gap-2 py-10 text-[11px] font-mono-code text-[#8fdf76]">
                  <CheckCircle2 size={14} /> 未发现问题
                </div>
              ) : (
                diagnostics.sections.map((section) => (
                  <section key={section.id} data-testid={`mods-diag-section-${section.id}`}>
                    <div className="flex items-center gap-2 mb-1.5">
                      <span className={`w-2 h-2 shrink-0 ${DIAG_DOT[section.severity]}`} />
                      <h4 className={`font-pixel text-[10px] ${DIAG_HEADER_TEXT[section.severity]}`}>
                        {section.label}
                      </h4>
                      <span className="text-[9px] font-mono-code text-[#717d6b]">
                        {section.rows.length} {section.countLabel ?? '项'}
                      </span>
                    </div>
                    <ul className="space-y-1.5">
                      {section.rows.map((row) => {
                        const target = row.mod ?? null;
                        return (
                          <li
                            key={row.key}
                            data-testid="mods-diag-row"
                            data-interactive={target ? 'true' : 'false'}
                            data-status={row.depStatus}
                            data-reason={row.reasonCode}
                            role={target ? 'button' : undefined}
                            tabIndex={target ? 0 : undefined}
                            onClick={
                              target
                                ? () => {
                                    jumpToMod(target);
                                  }
                                : undefined
                            }
                            onKeyDown={
                              target
                                ? (event) => {
                                    if (event.key === 'Enter' || event.key === ' ') {
                                      event.preventDefault();
                                      jumpToMod(target);
                                    }
                                  }
                                : undefined
                            }
                            style={{ borderLeft: `4px solid ${DIAG_EDGE[section.severity]}` }}
                            className={`mc-panel-sub flex items-start gap-2 px-3 py-2 ${
                              target ? 'cursor-pointer hover:bg-[#20261d]' : ''
                            }`}
                          >
                            <span
                              className={`shrink-0 mt-1 w-2 h-2 rounded-full ${DIAG_DOT[section.severity]}`}
                            />
                            <div className="min-w-0 flex-1">
                              <div className="text-[11px] font-mono-code text-[#e8ece1] break-words">
                                <span className="font-bold">{row.primary}</span>
                                {row.detail && <span className="text-[#a4ad9f]"> {row.detail}</span>}
                              </div>
                              {row.secondary && (
                                <div className="mt-0.5 text-[10px] font-mono-code text-[#717d6b] break-words">
                                  {row.secondary}
                                </div>
                              )}
                            </div>
                            {target && (
                              <ChevronRight size={12} className="shrink-0 mt-0.5 text-[#5f6958]" />
                            )}
                          </li>
                        );
                      })}
                    </ul>
                  </section>
                ))
              )}
            </div>
          </div>
        </div>
      )}

      {/* Mod info dialog (centered modal) & ModpackDetailModal-style live description modal */}
      {detailFile && (
        <div
          className="fixed inset-0 z-40 flex items-center justify-center bg-black/80 p-0 sm:p-4 backdrop-blur-xs"
          data-testid="mod-detail-drawer"
          onClick={() => {
            if (descriptionProvider) closeDescription();
            else closeDetail();
          }}
        >
          {descriptionProvider && detail ? (
            <div
              role="dialog"
              aria-modal="true"
              aria-labelledby="mod-gameplay-detail-title"
              onClick={(event) => event.stopPropagation()}
              data-testid="mod-description-view"
              className="mc-panel flex h-[100dvh] max-h-[100dvh] w-full max-w-[1440px] flex-col border-4 border-black bg-[#242823] text-[#e8ece1] shadow-2xl sm:h-[calc(100dvh-2rem)]"
            >
              <header className="flex shrink-0 items-center justify-between gap-4 border-b-2 border-black bg-[#1a1e18] px-4 py-3 sm:px-6">
                <div className="flex items-center gap-3 min-w-0">
                  <span className="font-pixel text-xs text-[#e5c158]">模组详情</span>
                  <span className="text-[11px] font-mono-code text-[#8e9988] truncate">
                    介绍与玩法 · {providerLabel(descriptionProvider) ?? descriptionProvider}
                  </span>
                </div>
                <div className="flex items-center gap-2 shrink-0">
                  <button
                    type="button"
                    onClick={closeDescription}
                    data-testid="description-back"
                    className="mc-btn mc-btn-gray !text-[10px] !px-3 !py-1.5 flex items-center gap-1.5"
                  >
                    <ArrowLeft size={12} /> 返回模组信息
                  </button>
                  <button
                    type="button"
                    onClick={closeDetail}
                    aria-label="关闭模组详情"
                    className="border border-transparent p-2 text-[#96a090] hover:border-black hover:bg-[#2e352b] hover:text-white"
                  >
                    <X size={18} />
                  </button>
                </div>
              </header>

              <div className="mc-scrollbar min-h-0 flex-1 overflow-y-auto">
                <section className="border-b-2 border-black bg-[#1d231b] px-5 py-6 sm:px-8 sm:py-8">
                  <div className="flex items-start gap-4 sm:gap-6">
                    <div className="shrink-0">
                      <ModIcon src={detail.icon_url} label={displayName(detail)} large />
                    </div>
                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-mono-code text-[10px] uppercase tracking-wider text-[#8e9988]">
                          {providerLabel(descriptionProvider) ?? descriptionProvider}
                        </span>
                        {description?.format && (
                          <span className="border border-[#3b4f31] bg-[#162212] px-1.5 py-0.5 font-mono-code text-[10px] text-[#8fdf76]">
                            {description.format === 'markdown' ? 'Markdown 文档' : 'HTML 富文本'}
                          </span>
                        )}
                        <Badge tone={STATUS_TONES[modStatus(detail)]}>
                          {STATUS_LABELS[modStatus(detail)]}
                        </Badge>
                      </div>
                      <h2
                        id="mod-gameplay-detail-title"
                        className="mt-2 break-words font-pixel text-base leading-relaxed text-[#e5c158] sm:text-xl"
                      >
                        {description?.title || displayName(detail)}
                      </h2>
                      {(detail.provider_summary || detail.description) && (
                        <p className="mt-3 max-w-3xl break-words text-sm leading-6 text-[#bdc7b7]">
                          {detail.provider_summary || detail.description}
                        </p>
                      )}
                      <div className="mt-4 flex flex-wrap gap-x-4 gap-y-1 font-mono-code text-xs text-[#96a58c]">
                        {(detail.provider_author || detail.authors.length > 0) && (
                          <span>
                            作者 {detail.provider_author || detail.authors.join('、')}
                          </span>
                        )}
                        {detail.version && <span>版本 v{detail.version}</span>}
                        {detail.downloads !== null && (
                          <span>下载 {formatCount(detail.downloads)}</span>
                        )}
                        {detail.categories.length > 0 && (
                          <span>分类 {detail.categories.join(' / ')}</span>
                        )}
                      </div>
                    </div>
                  </div>
                </section>

                <div className="grid items-start gap-6 p-4 sm:p-8 lg:grid-cols-[minmax(0,1fr)_300px] lg:gap-8">
                  <aside className="order-first min-w-0 border-2 border-black bg-[#1a2017] p-4 lg:order-last lg:sticky lg:top-6 sm:p-5">
                    <h3 className="font-pixel text-xs text-[#e5c158]">平台数据源</h3>
                    <p className="mt-2 text-xs leading-5 text-[#8e9988]">
                      根据文件精确哈希关联对应平台，实时拉取玩法介绍与配置说明。
                    </p>
                    <div className="mt-3 flex flex-wrap gap-2">
                      {descriptionProvidersOf(detail).map((ref) => (
                        <button
                          key={ref.provider}
                          type="button"
                          data-testid="description-provider"
                          data-provider={ref.provider}
                          aria-pressed={descriptionProvider === ref.provider}
                          onClick={() => void fetchDescription(detail, ref.provider)}
                          className={`flex-1 min-w-[110px] px-3 py-2 text-xs font-mono-code border-2 transition-colors ${
                            descriptionProvider === ref.provider
                              ? 'border-[#699c50] bg-[#263d20] text-[#c8f5b3]'
                              : 'border-black bg-[#12170f] text-[#9ba893] hover:bg-[#20281c] hover:text-white'
                          }`}
                        >
                          {providerLabel(ref.provider)}
                        </button>
                      ))}
                    </div>
                    {(() => {
                      const ref = descriptionProvidersOf(detail).find(
                        (entry) => entry.provider === descriptionProvider,
                      );
                      const url = ref?.url || detail.provider_url;
                      return url ? (
                        <a
                          data-testid="description-platform-link"
                          href={url}
                          target="_blank"
                          rel="noopener noreferrer"
                          className="mt-3 inline-flex w-full items-center justify-center gap-1 border-2 border-[#3b4f31] bg-[#162212] px-3 py-2 text-xs font-mono-code text-[#8fdf76] hover:border-[#87cf69] hover:text-white"
                        >
                          在 {providerLabel(descriptionProvider)} 查看原页面
                          <ChevronRight size={13} />
                        </a>
                      ) : null;
                    })()}

                    <dl className="mt-5 space-y-2.5 border-t border-[#35402e] pt-4 text-xs font-mono-code">
                      <div className="flex justify-between gap-3">
                        <dt className="shrink-0 text-[#8e9988]">模组文件</dt>
                        <dd className="break-all text-right text-[#e2e8dd]">{detail.file}</dd>
                      </div>
                      <div className="flex justify-between gap-3">
                        <dt className="shrink-0 text-[#8e9988]">Mod ID</dt>
                        <dd className="break-all text-right text-[#8fdf76]">
                          {detail.mod_id ?? '—'}
                        </dd>
                      </div>
                      <div className="flex justify-between gap-3">
                        <dt className="shrink-0 text-[#8e9988]">当前版本</dt>
                        <dd className="break-all text-right text-[#e2e8dd]">
                          {detail.version ?? '—'}
                        </dd>
                      </div>
                      <div className="flex justify-between gap-3">
                        <dt className="shrink-0 text-[#8e9988]">Minecraft</dt>
                        <dd className="text-right text-[#e2e8dd]">
                          {detail.mc_range ?? data?.mc_version ?? '—'}
                        </dd>
                      </div>
                      <div className="flex justify-between gap-3">
                        <dt className="shrink-0 text-[#8e9988]">内容格式</dt>
                        <dd className="text-right text-[#e2e8dd]">
                          {description?.format === 'markdown'
                            ? 'Modrinth Markdown'
                            : description?.format === 'html'
                              ? 'CurseForge HTML'
                              : '—'}
                        </dd>
                      </div>
                      {description?.fetched_at && (
                        <div className="flex justify-between gap-3">
                          <dt className="shrink-0 text-[#8e9988]">拉取时间</dt>
                          <dd className="text-right text-[#9aa68f]">
                            {formatTime(description.fetched_at)}
                          </dd>
                        </div>
                      )}
                    </dl>

                    <button
                      type="button"
                      disabled={descriptionLoading}
                      onClick={() => void fetchDescription(detail, descriptionProvider)}
                      className="mc-btn mc-btn-green mt-5 w-full px-4 py-2.5 text-xs flex items-center justify-center gap-1.5 disabled:opacity-50"
                    >
                      <RefreshCw size={13} className={descriptionLoading ? 'animate-spin' : ''} />
                      重新获取介绍
                    </button>
                    <button
                      type="button"
                      onClick={closeDescription}
                      className="mt-2.5 w-full py-2 text-xs text-[#9aa68f] hover:text-white"
                    >
                      返回模组信息
                    </button>
                  </aside>

                  <main className="min-w-0">
                    <div
                      role="tablist"
                      aria-label="模组详情内容"
                      className="mb-6 flex items-center justify-between gap-2 border-b-2 border-black"
                    >
                      <button
                        type="button"
                        role="tab"
                        aria-selected={true}
                        className="border-b-2 border-[#87cf69] bg-[#2a3524] px-4 py-3 text-xs sm:px-5 sm:text-sm text-[#c8edb6]"
                      >
                        介绍与玩法
                      </button>
                      <span className="px-2 text-[11px] font-mono-code text-[#8e9988]">
                        {descriptionProvider === 'curseforge'
                          ? 'CurseForge 富文本已净化适配'
                          : 'Modrinth Markdown 已排版适配'}
                      </span>
                    </div>

                    {descriptionLoading ? (
                      <div
                        role="status"
                        data-testid="description-loading"
                        className="flex items-center justify-center gap-3 py-16 text-sm text-[#9eac93]"
                      >
                        <Loader2 size={20} className="animate-spin" />
                        正在从 {providerLabel(descriptionProvider)} 实时获取介绍与玩法…
                      </div>
                    ) : descriptionError ? (
                      <div
                        role="alert"
                        data-testid="description-error"
                        className="border-2 border-[#6b3632] bg-[#2a1c19] p-5 space-y-3 text-sm text-[#efbbb1]"
                      >
                        <p>获取介绍失败：{descriptionError}</p>
                        <button
                          type="button"
                          data-testid="description-retry"
                          className="mc-btn mc-btn-gray !text-xs"
                          onClick={() => void fetchDescription(detail, descriptionProvider)}
                        >
                          重试
                        </button>
                      </div>
                    ) : description ? (
                      description.body.trim() ? (
                        <article
                          data-testid="description-body"
                          className="modpack-description break-words text-sm leading-7 text-[#bdc7b7] [&_h1]:text-xl [&_h1]:font-bold [&_h1]:text-white [&_h1]:border-b [&_h1]:border-[#35402e] [&_h1]:pb-2 [&_h2]:text-lg [&_h2]:font-bold [&_h2]:text-[#e5c158] [&_h3]:text-base [&_h3]:font-semibold [&_h3]:text-white [&_h1]:my-5 [&_h2]:my-4 [&_h3]:my-3 [&_p]:my-3 [&_ul]:list-disc [&_ul]:pl-5 [&_ol]:list-decimal [&_ol]:pl-5 [&_li]:my-1 [&_blockquote]:border-l-4 [&_blockquote]:border-[#60884a] [&_blockquote]:bg-[#182015] [&_blockquote]:px-4 [&_blockquote]:py-2 [&_blockquote]:my-3 [&_blockquote]:text-[#a8b89f] [&_code]:font-mono-code [&_code]:bg-[#141812] [&_code]:px-1.5 [&_code]:py-0.5 [&_code]:text-[#8fdf76] [&_pre]:overflow-x-auto [&_pre]:mc-scrollbar [&_pre]:border [&_pre]:border-black [&_pre]:bg-[#141812] [&_pre]:p-3 [&_pre]:my-3 [&_a]:text-[#87cf69] [&_a]:underline hover:[&_a]:text-white [&_img]:max-w-full [&_img]:h-auto [&_img]:my-3 [&_img]:border [&_img]:border-[#35402e] [&_hr]:border-[#35402e] [&_hr]:my-5 [&_details]:border [&_details]:border-[#35402e] [&_details]:bg-[#182015] [&_details]:p-3 [&_details]:my-3 [&_summary]:cursor-pointer [&_summary]:font-semibold [&_summary]:text-[#e5c158] [&_table]:block [&_table]:overflow-x-auto [&_table]:mc-scrollbar [&_table]:my-4 [&_th]:border [&_th]:border-[#35402e] [&_th]:bg-[#171d14] [&_th]:px-3 [&_th]:py-1.5 [&_td]:border [&_td]:border-[#35402e] [&_td]:px-3 [&_td]:py-1.5"
                          dangerouslySetInnerHTML={{
                            __html:
                              description.format === 'markdown'
                                ? renderMarkdownToHtml(description.body)
                                : sanitizeHtmlLinks(description.body),
                          }}
                        />
                      ) : (
                        <p className="py-12 text-[#8e9988]">该模组在平台上暂未提供详细介绍。</p>
                      )
                    ) : null}
                  </main>
                </div>
              </div>
            </div>
          ) : (
            <div
              role="dialog"
              aria-modal="true"
              aria-label="模组信息"
              onClick={(event) => event.stopPropagation()}
              className="mc-panel flex max-h-[88vh] w-full max-w-4xl flex-col border-4 border-black bg-[#242823] text-[#e8ece1] shadow-2xl"
            >
              <header className="bg-[#1a1e18] px-5 py-3 border-b-2 border-black flex items-center justify-between gap-3 shrink-0">
                <div className="min-w-0">
                  <div className="font-pixel text-xs text-[#e5c158] truncate">模组信息</div>
                  <div className="text-[10px] font-mono-code text-[#8e9988] break-all">
                    {detailFile}
                  </div>
                </div>
                <button
                  type="button"
                  onClick={closeDetail}
                  title="关闭模组信息"
                  aria-label="关闭模组信息"
                  className="p-1.5 text-[#97a391] hover:text-white hover:bg-[#2b3327] border border-transparent hover:border-black transition-colors shrink-0"
                >
                  <X size={16} />
                </button>
              </header>

              <div className="flex-1 min-h-0 overflow-y-auto mc-scrollbar">
                {detailState === 'loading' && !detail ? (
                  <div className="flex items-center gap-2 text-[11px] font-mono-code text-[#8e9988] py-16 justify-center">
                    <Loader2 size={14} className="animate-spin" /> 正在读取模组信息…
                  </div>
                ) : detailState === 'error' ? (
                  <div className="m-5 border-2 border-[#6b2b2b] bg-[#241717] px-4 py-3 text-[11px] font-mono-code text-[#f0b0b0]">
                    读取模组信息失败：{detailError}
                  </div>
                ) : detail ? (
                  <>
                    {/* Top hero banner */}
                    <section
                      className="border-b-2 border-black bg-[#1d231b] px-5 py-5 sm:px-6"
                      data-testid="mod-detail-header"
                    >
                      {detailState === 'loading' && (
                        <div className="mb-2 text-[10px] font-mono-code text-[#e5c158] flex items-center gap-1.5">
                          <Loader2 size={12} className="animate-spin" /> 正在同步最新信息…
                        </div>
                      )}
                      <div className="flex flex-col gap-4 sm:flex-row sm:items-start sm:justify-between">
                        <div className="flex items-start gap-4 min-w-0 flex-1">
                          <ModIcon src={detail.icon_url} label={displayName(detail)} large />
                          <div className="min-w-0 flex-1">
                            <div className="flex items-center gap-2 flex-wrap">
                              <h3 className="font-pixel text-sm sm:text-base text-[#e5c158] break-words">
                                {displayName(detail)}
                              </h3>
                              <Badge tone={STATUS_TONES[modStatus(detail)]}>
                                {STATUS_LABELS[modStatus(detail)]}
                              </Badge>
                              {detail.is_bridge && (
                                <Badge tone="border-[#5a4a1e] bg-[#241f10] text-[#e5c158]">
                                  <Wrench size={9} /> bridge
                                </Badge>
                              )}
                              {providerLabel(detail.provider) && (
                                <Badge tone={providerTone(detail.provider)}>
                                  {providerLabel(detail.provider)}
                                </Badge>
                              )}
                            </div>

                            {(detail.provider_summary || detail.description) && (
                              <p className="mt-2 text-xs font-mono-code text-[#cdd6c6] leading-relaxed break-words">
                                {detail.provider_summary || detail.description}
                              </p>
                            )}

                            <div
                              className="mt-2.5 flex flex-wrap items-center gap-x-4 gap-y-1 text-[10px] font-mono-code text-[#96a58c]"
                              data-testid="mod-detail-stats"
                            >
                              {(detail.provider_author || detail.authors.length > 0) && (
                                <span>
                                  作者 {detail.provider_author || detail.authors.join('、')}
                                </span>
                              )}
                              {detail.downloads !== null && (
                                <span>下载 {formatCount(detail.downloads)}</span>
                              )}
                              {detail.categories.length > 0 && (
                                <span>分类 {detail.categories.join('、')}</span>
                              )}
                              {detail.provider_updated_ms !== null && (
                                <span>最近更新 {formatTime(detail.provider_updated_ms)}</span>
                              )}
                              {detail.provider_url && (
                                <a
                                  href={detail.provider_url}
                                  target="_blank"
                                  rel="noreferrer noopener"
                                  className="inline-flex items-center gap-0.5 text-[#7fd8ee] hover:text-white underline"
                                >
                                  在 {providerLabel(detail.provider) ?? '平台页面'} 查看
                                  <ChevronRight size={11} />
                                </a>
                              )}
                            </div>
                          </div>
                        </div>

                        <div className="flex flex-wrap items-center gap-2 shrink-0 sm:flex-col sm:items-stretch">
                          <button
                            type="button"
                            data-testid="mod-description-open"
                            disabled={!preferredDescriptionProvider(detail)}
                            onClick={() => {
                              const provider = preferredDescriptionProvider(detail);
                              if (provider) void fetchDescription(detail, provider);
                            }}
                            title={
                              preferredDescriptionProvider(detail)
                                ? '打开类似整合包详情的模组介绍与玩法页面（实时从关联平台获取）'
                                : '该模组暂无关联平台，仅提供本地元数据'
                            }
                            className="mc-btn mc-btn-green !text-[11px] !px-3.5 !py-2 flex items-center justify-center gap-1.5 disabled:opacity-40"
                          >
                            <BookOpen size={14} /> 模组详情 · 介绍与玩法 <ChevronRight size={12} />
                          </button>
                          <div className="flex items-center gap-1.5">
                            <button
                              type="button"
                              data-testid="mod-refresh"
                              onClick={() => void refreshMod(detail.file)}
                              disabled={refreshBusy || scanning}
                              title={
                                scanning
                                  ? '实例正在扫描 / 刷新中，请稍候'
                                  : '重新拉取该模组的元数据与图标（只读，不修改 jar）'
                              }
                              className="mc-btn mc-btn-gray !text-[10px] !px-2.5 !py-1.5 flex items-center gap-1 disabled:opacity-50"
                            >
                              {refreshBusy ? (
                                <Loader2 size={12} className="animate-spin" />
                              ) : (
                                <RefreshCw size={12} />
                              )}
                              刷新信息与图标
                            </button>
                            <button
                              type="button"
                              onClick={() => requestToggle(detail)}
                              disabled={controlsDisabled || !detail.toggleable}
                              title={
                                locked
                                  ? '实例正在运行 / 启动 / 停止中，请先停止实例后再启用 / 禁用'
                                  : !detail.toggleable
                                    ? detail.is_bridge
                                      ? '平台不允许启用 / 禁用内置 bridge 模组'
                                      : '该模组不支持启用 / 禁用'
                                    : undefined
                              }
                              className={`mc-btn ${
                                detail.enabled ? 'mc-btn-gray' : 'mc-btn-green'
                              } !text-[10px] !px-2.5 !py-1.5 flex items-center gap-1 disabled:opacity-50`}
                            >
                              {detail.enabled ? <PowerOff size={12} /> : <Power size={12} />}
                              {detail.enabled ? '禁用' : '启用'}
                            </button>
                            <button
                              type="button"
                              onClick={() => requestDelete(detail)}
                              disabled={controlsDisabled || !detail.deletable}
                              title={
                                !detail.deletable
                                  ? detail.is_bridge
                                    ? '平台禁止删除内置 bridge 模组'
                                    : '该模组不可删除'
                                  : locked
                                    ? '实例正在运行 / 启动 / 停止中，请先停止实例后再删除'
                                    : undefined
                              }
                              className="mc-btn mc-btn-red !text-[10px] !px-2.5 !py-1.5 flex items-center gap-1 disabled:opacity-50"
                            >
                              <Trash2 size={12} /> 删除
                            </button>
                          </div>
                        </div>
                      </div>
                    </section>

                    {/* Dialog two-column body */}
                    <div className="grid gap-5 p-5 sm:p-6 lg:grid-cols-[minmax(0,1fr)_minmax(0,1.25fr)] items-start">
                      <div className="space-y-4 min-w-0">
                        {detail.parse_error && (
                          <section className="border-2 border-[#6b2b2b] bg-[#241717] px-3 py-2.5 text-[11px] font-mono-code text-[#f0b0b0]">
                            <div className="font-pixel text-[10px] mb-1">无法解析该模组的元数据</div>
                            <div className="break-words">{detail.parse_error}</div>
                          </section>
                        )}

                        {!detail.enabled && (disabledReasonLabel(detail) || detail.disabled_by) && (
                          <section className="border-2 border-black bg-[#241f10] px-3 py-2.5 text-[10px] font-mono-code text-[#e5c158] space-y-1">
                            <div className="font-pixel text-[10px]">禁用信息</div>
                            {disabledByLabel(detail.disabled_by) && (
                              <div className="break-words">
                                禁用方：{disabledByLabel(detail.disabled_by)}
                              </div>
                            )}
                            {disabledReasonLabel(detail) && (
                              <div className="break-words">
                                原因：{disabledReasonLabel(detail)}
                              </div>
                            )}
                            {detail.disabled_at_ms !== null && (
                              <div>时间：{formatTime(detail.disabled_at_ms)}</div>
                            )}
                          </section>
                        )}

                        <section className="border-2 border-black bg-[#1b1f19]">
                          <div className="bg-[#171a15] px-3.5 py-2 border-b-2 border-black flex items-center justify-between">
                            <span className="font-pixel text-[10px] text-[#f0f4ea]">
                              基本信息与版本兼容
                            </span>
                            <span
                              className={`text-[10px] font-mono-code ${
                                detail.compatible ? 'text-[#8fdf76]' : 'text-[#ff8f8f]'
                              }`}
                            >
                              {detail.compatible ? '版本兼容' : '版本不兼容'}
                            </span>
                          </div>
                          <div className="p-3.5 space-y-2 text-[10px] font-mono-code">
                            <DetailField label="作者">
                              {detail.authors.length > 0 ? detail.authors.join('、') : '—'}
                            </DetailField>
                            <DetailField label="mod id">{detail.mod_id ?? '—'}</DetailField>
                            <DetailField label="版本">{detail.version ?? '—'}</DetailField>
                            <DetailField label="环境">{detail.environment ?? '—'}</DetailField>
                            <DetailField label="文件大小">{formatBytes(detail.size)}</DetailField>
                            <DetailField label="文件修改时间">
                              {formatTime(detail.modified_ms)}
                            </DetailField>
                            <DetailField label="声明 MC 范围">
                              <span
                                className={
                                  detail.compatible ? 'text-[#cdd6c6]' : 'text-[#ff8f8f]'
                                }
                              >
                                {detail.mc_range ?? '未声明'}
                              </span>
                              <span className="text-[#717d6b]">
                                {' '}
                                （实例实际：{data?.mc_version || '未知'}）
                              </span>
                            </DetailField>
                            <DetailField label="声明加载器范围">
                              <span
                                className={
                                  detail.compatible ? 'text-[#cdd6c6]' : 'text-[#ff8f8f]'
                                }
                              >
                                {detail.loader_range ?? '未声明'}
                              </span>
                              <span className="text-[#717d6b]">
                                {' '}
                                （实例实际：{data?.loader || 'vanilla'} {data?.loader_version || ''}
                                ）
                              </span>
                            </DetailField>
                            {!detail.compatible && (
                              <div className="pt-1 text-[#ff8f8f] break-words">
                                不兼容原因：{detail.incompatible_reason ?? '服务端未提供'}
                              </div>
                            )}
                            {detail.duplicate_of && (
                              <div className="pt-1 text-[#e5c158] break-words">
                                重复：与 {detail.duplicate_of} 的 mod id 相同
                              </div>
                            )}
                          </div>
                        </section>

                        <section className="border-2 border-black bg-[#1b1f19]">
                          <div className="bg-[#171a15] px-3.5 py-2 border-b-2 border-black">
                            <span className="font-pixel text-[10px] text-[#f0f4ea]">
                              文件与校验信息
                            </span>
                          </div>
                          <div className="p-3.5 space-y-2 text-[10px] font-mono-code">
                            <DetailField label="路径">
                              <span className="break-all select-text">{detail.path || '—'}</span>
                            </DetailField>
                            <DetailField label="SHA-256">
                              <code className="break-all select-text text-[#8fdf76]">
                                {detail.sha256 || '—'}
                              </code>
                            </DetailField>
                          </div>
                        </section>
                      </div>

                      {/* Right column: Dependencies */}
                      <section className="border-2 border-black bg-[#1b1f19] min-w-0">
                        <div className="bg-[#171a15] px-3.5 py-2 border-b-2 border-black flex items-center justify-between gap-2">
                          <span className="font-pixel text-[10px] text-[#f0f4ea]">
                            依赖关系与诊断
                          </span>
                          <span className="text-[9px] font-mono-code text-[#717d6b]">
                            共 {detail.dependencies.length} 项 · 缺失{' '}
                            {detail.dependencies.filter((dep) => dep.status === 'missing').length}{' '}
                            项
                          </span>
                        </div>
                        {detail.dependencies.length === 0 ? (
                          <div className="px-3 py-8 text-center text-[10px] font-mono-code italic text-[#717d6b]">
                            没有声明依赖
                          </div>
                        ) : (
                          <ul className="divide-y divide-[#2a3124] max-h-[420px] overflow-y-auto mc-scrollbar">
                            {detail.dependencies.map((dep, index) => {
                              const severity = depSeverity(dep.status);
                              const isUnknown = depIsUnknown(dep.status);
                              const iconTone =
                                severity === 'red'
                                  ? 'text-[#ff6b6b]'
                                  : severity === 'amber'
                                    ? 'text-[#e5c158]'
                                    : isUnknown
                                      ? 'text-[#8b98a5]'
                                      : 'text-[#55ff55]';
                              const labelTone =
                                severity === 'red'
                                  ? 'text-[#ff6b6b]'
                                  : severity === 'amber'
                                    ? 'text-[#e5c158]'
                                    : isUnknown
                                      ? 'text-[#8b98a5]'
                                      : 'text-[#a4ad9f]';
                              return (
                                <li
                                  key={`${dep.mod_id}-${index}`}
                                  data-testid="mod-detail-dep"
                                  data-status={dep.status}
                                  className="px-3.5 py-2.5 flex items-start gap-2.5 text-[10px] font-mono-code"
                                >
                                  <span className={`shrink-0 mt-0.5 ${iconTone}`}>
                                    {severity === null ? (
                                      isUnknown ? (
                                        <Info size={12} />
                                      ) : (
                                        <Check size={12} />
                                      )
                                    ) : (
                                      <X size={12} />
                                    )}
                                  </span>
                                  <div className="min-w-0 flex-1">
                                    <div className="flex items-center gap-2 flex-wrap">
                                      <span className="text-[#8fdf76] font-bold break-all">
                                        {dep.mod_id}
                                      </span>
                                      <span className={labelTone} data-testid="dep-status-label">
                                        {depStatusLabel(dep)}
                                      </span>
                                      {dep.kind && (
                                        <span className="text-[#717d6b] border border-[#3b4238] px-1 py-0.5 text-[9px]">
                                          {dep.kind}
                                        </span>
                                      )}
                                      {dep.version_range && (
                                        <span className="text-[#a4ad9f]">
                                          范围 {dep.version_range}
                                        </span>
                                      )}
                                    </div>
                                    {(dep.provider_file || dep.satisfied_by) && (
                                      <div className="mt-0.5 text-[#8e9988] break-words">
                                        {dep.provider_file
                                          ? `已找到 ${dep.provider_file}${
                                              dep.provider_version
                                                ? ` v${dep.provider_version}`
                                                : ''
                                            }${dep.provider_enabled === false ? '（已禁用）' : ''}`
                                          : `由 ${dep.satisfied_by} 提供`}
                                      </div>
                                    )}
                                  </div>
                                </li>
                              );
                            })}
                          </ul>
                        )}
                      </section>
                    </div>
                  </>
                ) : null}
              </div>
            </div>
          )}
        </div>
      )}

    </div>
  );
};

function DetailField({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="flex flex-col gap-0.5 sm:flex-row sm:gap-2">
      <span className="shrink-0 text-[9px] uppercase tracking-wider text-[#717d6b] sm:w-32">{label}</span>
      <span className="min-w-0 text-[#e2e8dd] break-words">{children}</span>
    </div>
  );
}
