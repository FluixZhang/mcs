import type { MetricsPlayer } from '../OnlinePlayers';

export type ServerState = 'RUNNING' | 'STOPPED' | 'STARTING' | 'STOPPING' | 'CRASHED';

export interface MetricsDimension {
  id?: string | null;
  /** Canonical key (`overworld`/`the_nether`/`the_end`) when the backend knew it. */
  key?: string | null;
  /** Human display name (`主世界`/`下界`/`末地`) when known. */
  label?: string | null;
  /** Icon key (`grass_block`/`netherrack`/`end_stone`) when known. */
  icon?: string | null;
  /** Whether the backend recognised this as one of the three vanilla dimensions. */
  known?: boolean | null;
  loaded_chunks?: number | null;
  entities?: number | null;
  players?: number | null;
}

export interface MetricsJvm {
  heap_used_bytes?: number | null;
  heap_committed_bytes?: number | null;
  heap_max_bytes?: number | null;
  nonheap_used_bytes?: number | null;
  threads?: number | null;
  uptime_ms?: number | null;
}

export interface MetricsTelemetry {
  tps?: number | null;
  mspt?: number | null;
  online_players?: number | null;
  players?: MetricsPlayer[] | null;
  players_truncated?: boolean | null;
  dimensions?: MetricsDimension[] | null;
  dimensions_truncated?: boolean | null;
  timestamp?: number | null;
  /** Number of ticks covered by the current TPS sample window, when reported. */
  sample_ticks?: number | null;
  /** Wall-clock seconds covered by the current TPS sample window, when reported. */
  sample_seconds?: number | null;
  /** JVM figures reported by the in-process bridge. */
  jvm?: MetricsJvm | null;
}

export interface MetricsMemory {
  source?: string | null;
  rss_bytes?: number | null;
  vm_size_bytes?: number | null;
}

/** Shape of `GET /api/instances/:id/metrics`; every field is optional/nullable. */
export interface MetricsResponse {
  instance_id?: string;
  state?: string;
  bridge?: { connected: boolean; stale: boolean } | null;
  telemetry?: MetricsTelemetry | null;
  memory?: MetricsMemory | null;
}

export type MetricsHistoryWindow = '15m' | '1h' | '6h' | '24h';

export interface MetricsHistoryPoint {
  timestamp_ms: number;
  state: string;
  bridge_connected: boolean;
  tps: number | null;
  mspt: number | null;
  online_players: number | null;
  heap_used_bytes: number | null;
  heap_max_bytes: number | null;
  rss_bytes: number | null;
  sample_count: number;
}

/** Shape of `GET /api/instances/:id/metrics/history?window=15m|1h|6h|24h`. */
export interface MetricsHistoryResponse {
  instance_id: string;
  window: MetricsHistoryWindow;
  resolution_ms: number;
  from_ms: number;
  to_ms: number;
  points: MetricsHistoryPoint[];
}

/** Shape of `GET /api/instances/:id/bridge` (backend bridge status). */
export interface BridgeStatus {
  installed: boolean;
  enabled: boolean;
  artifact_id: string | null;
  bridge_version: string | null;
  compatible: boolean;
  reason: string | null;
  mc_supported?: boolean;
  bridge_supported?: boolean;
  match_basis?: string | null;
  policy_reason?: string | null;
  policy_reason_code?: string | null;
}

export interface BridgeArtifactItem {
  artifact_id: string;
  bridge_version: string;
  protocol: number;
  loader: string;
  mc_versions: string[];
  loader_versions: string[];
  java_major: number;
  sha256: string;
  size: number;
  file: string;
  verified?: boolean;
  optimistic_verified?: boolean;
  verification_kind?: 'direct' | 'optimistic' | null;
  optimistic_bounds?: { low: string; high: string } | null;
  basis?: string | null;
}

function asNullableNumber(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

const VALID_WINDOWS = new Set<MetricsHistoryWindow>(['15m', '1h', '6h', '24h']);

/**
 * Coerces a raw `GET /api/instances/:id/metrics/history` payload into a typed
 * `MetricsHistoryResponse`. Returns null for invalid payloads.
 */
export function normalizeMetricsHistory(raw: unknown): MetricsHistoryResponse | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  const instance_id = typeof r.instance_id === 'string' ? r.instance_id : '';
  const windowRaw = typeof r.window === 'string' ? (r.window as MetricsHistoryWindow) : '1h';
  const window: MetricsHistoryWindow = VALID_WINDOWS.has(windowRaw) ? windowRaw : '1h';
  const resolution_ms = asNullableNumber(r.resolution_ms);
  const from_ms = asNullableNumber(r.from_ms);
  const to_ms = asNullableNumber(r.to_ms);
  if (!instance_id || resolution_ms === null || from_ms === null || to_ms === null || !Array.isArray(r.points)) {
    return null;
  }

  const points: MetricsHistoryPoint[] = [];
  for (const item of r.points) {
    if (!item || typeof item !== 'object') continue;
    const p = item as Record<string, unknown>;
    const timestamp_ms = asNullableNumber(p.timestamp_ms);
    if (timestamp_ms === null) continue;
    const sample_count = asNullableNumber(p.sample_count);
    points.push({
      timestamp_ms,
      state: typeof p.state === 'string' ? p.state : 'unknown',
      bridge_connected: p.bridge_connected === true,
      tps: asNullableNumber(p.tps),
      mspt: asNullableNumber(p.mspt),
      online_players: asNullableNumber(p.online_players),
      heap_used_bytes: asNullableNumber(p.heap_used_bytes),
      heap_max_bytes: asNullableNumber(p.heap_max_bytes),
      rss_bytes: asNullableNumber(p.rss_bytes),
      sample_count: sample_count !== null && sample_count >= 1 ? Math.round(sample_count) : 1,
    });
  }

  points.sort((a, b) => a.timestamp_ms - b.timestamp_ms);

  return {
    instance_id,
    window,
    resolution_ms,
    from_ms,
    to_ms,
    points,
  };
}

/**
 * Coerces the raw bridge status payload into a well-typed object. Returns null
 * for non-object payloads so callers can surface an honest error instead of
 * inventing a status.
 */
export function normalizeBridgeStatus(raw: unknown): BridgeStatus | null {
  if (!raw || typeof raw !== 'object') return null;
  const record = raw as Record<string, unknown>;
  const asString = (value: unknown): string | null =>
    typeof value === 'string' && value.trim() ? value.trim() : null;
  return {
    installed: record.installed === true,
    enabled: record.enabled === true,
    artifact_id: asString(record.artifact_id),
    bridge_version: asString(record.bridge_version),
    compatible: record.compatible === true,
    reason: asString(record.reason),
    mc_supported: typeof record.mc_supported === 'boolean' ? record.mc_supported : undefined,
    bridge_supported: typeof record.bridge_supported === 'boolean' ? record.bridge_supported : undefined,
    match_basis: asString(record.match_basis),
    policy_reason: asString(record.policy_reason),
    policy_reason_code: asString(record.policy_reason_code),
  };
}

export function normalizeBridgeArtifact(raw: unknown): BridgeArtifactItem | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  const artifact_id = typeof r.artifact_id === 'string' ? r.artifact_id.trim() : '';
  const bridge_version = typeof r.bridge_version === 'string' ? r.bridge_version.trim() : '';
  const loader = typeof r.loader === 'string' ? r.loader.trim().toLowerCase() : '';
  if (!artifact_id || !bridge_version || !loader) return null;
  const asStrArray = (v: unknown): string[] =>
    Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string' && x.trim().length > 0) : [];
  const rawBounds = r.optimistic_bounds;
  const optimistic_bounds =
    rawBounds &&
    typeof rawBounds === 'object' &&
    typeof (rawBounds as Record<string, unknown>).low === 'string' &&
    typeof (rawBounds as Record<string, unknown>).high === 'string'
      ? {
          low: (rawBounds as { low: string }).low,
          high: (rawBounds as { high: string }).high,
        }
      : null;
  const verification_kind =
    r.verification_kind === 'direct' || r.verification_kind === 'optimistic'
      ? r.verification_kind
      : null;
  return {
    artifact_id,
    bridge_version,
    protocol: typeof r.protocol === 'number' ? r.protocol : 1,
    loader,
    mc_versions: asStrArray(r.mc_versions),
    loader_versions: asStrArray(r.loader_versions),
    java_major: typeof r.java_major === 'number' ? r.java_major : 17,
    sha256: typeof r.sha256 === 'string' ? r.sha256 : '',
    size: typeof r.size === 'number' ? r.size : 0,
    file: typeof r.file === 'string' ? r.file : '',
    verified: r.verified === true,
    optimistic_verified: r.optimistic_verified === true,
    verification_kind,
    optimistic_bounds,
    basis: typeof r.basis === 'string' ? r.basis : null,
  };
}

export function formatBridgeReason(
  reason: string | null | undefined,
  loaderSlug: string,
  loaderVersion: string | null | undefined,
): string {
  if (!loaderVersion || !loaderVersion.trim()) {
    const loaderName = loaderSlug ? loaderSlug.toUpperCase() : '模组';
    return `当前实例未记录 ${loaderName} 加载器具体版本号，无法自动匹配桥接模组（可手动选择下方可用桥接版本安装）`;
  }
  if (!reason) return '未找到自动匹配的桥接构建';
  if (reason.includes('Managed bridge operation failed')) {
    return '未能自动识别加载器版本或运行环境，可手动选择可用桥接版本安装';
  }
  return reason;
}
