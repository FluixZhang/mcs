import { WorkspaceDialog } from './WorkspaceDialog';
import { BridgeRecommendationList } from './BridgeRecommendationList';
import { groupBridgeArtifacts } from './bridgeArtifactList';
import { LifecycleControls } from './LifecycleControls';
import {
  MIN_SUPPORTED_MC_VERSION,
  evaluateMcVersion,
  type McVersionPolicyEvaluation,
} from '../../utils/mc-version-policy';
import React, { useCallback, useEffect, useState } from 'react';
import {
  Activity,
  AlertCircle,
  AlertTriangle,
  CheckCircle2,
  ChevronRight,
  ListChecks,
  Loader2,
  MemoryStick,
  Package,
  Play,
  RefreshCw,
  Trash2,
  X,
} from 'lucide-react';
import { OnlinePlayers, type MetricsPlayer } from './OnlinePlayers';
import { InstanceBasicInfoEdit } from './InstanceBasicInfoEdit';
import {
  isRealModpack,
  loaderDisplay,
  type InstanceSelectItem,
} from './instanceTypes';
import { instanceLastError, stateVisual } from '../layout/InstanceSelector';
import {
  cleanupLabel,
  prioritizeNonRunSummaries,
  operationKindLabel,
  operationPhaseLabel,
  operationStatusMeta,
  type ActivitySummary,
  type Operation,
} from './operationsTypes';

export type ServerState = 'RUNNING' | 'STOPPED' | 'STARTING' | 'STOPPING' | 'CRASHED';


interface HomePanelProps {
  instance: InstanceSelectItem;
  serverState: ServerState;
  onOpenLogs?: () => void;
  onBasicInfoSaved: (iconChanged: boolean) => void;
  onManageMods?: () => void;
  onStart: () => void;
  onLifecycleAccepted: () => void;
  showToast: (message: string) => void;
  /** Notifies App that an instance was deleted so it can refresh and reselect. */
  onInstanceDeleted?: (id: string) => void;
  activity?: ActivitySummary | null;
  metricsVisible?: boolean;
  actionsUnavailable?: boolean;
  recentOperations?: Operation[];
  lifecycleOperation?: Operation | null;
  onOpenOperations?: () => void;
  onOpenOperation?: (operationId: string) => void;
}


interface MetricsDimension {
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

interface MetricsTelemetry {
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

interface MetricsJvm {
  heap_used_bytes?: number | null;
  heap_committed_bytes?: number | null;
  heap_max_bytes?: number | null;
  nonheap_used_bytes?: number | null;
  threads?: number | null;
  uptime_ms?: number | null;
}

interface MetricsMemory {
  source?: string | null;
  rss_bytes?: number | null;
  vm_size_bytes?: number | null;
}

/** Shape of `GET /api/instances/:id/metrics`; every field is optional/nullable. */
interface MetricsResponse {
  instance_id?: string;
  state?: string;
  bridge?: { connected: boolean; stale: boolean } | null;
  telemetry?: MetricsTelemetry | null;
  memory?: MetricsMemory | null;
}

/** Shape of `GET /api/instances/:id/bridge` (backend bridge status). */
interface BridgeStatus {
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

/**
 * Coerces the raw bridge status payload into a well-typed object. Returns null
 * for non-object payloads so callers can surface an honest error instead of
 * inventing a status.
 */
function normalizeBridgeStatus(raw: unknown): BridgeStatus | null {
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

interface BridgeArtifactItem {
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

function normalizeBridgeArtifact(raw: unknown): BridgeArtifactItem | null {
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

function formatBridgeReason(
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

/** Formats a byte count as MB/GB; returns null when the value is unusable. */
function formatBytes(bytes: number | null | undefined): string | null {
  if (typeof bytes !== 'number' || !Number.isFinite(bytes) || bytes < 0) return null;
  const mb = bytes / (1024 * 1024);
  if (mb >= 1024) return `${(mb / 1024).toFixed(2)} GB`;
  return `${mb.toFixed(1)} MB`;
}

/** Short qualitative reading of TPS, shown only alongside the real number. */
function tpsHint(tps: number): string {
  if (tps >= 19.5) return '流畅';
  if (tps >= 15) return '尚可';
  if (tps >= 10) return '偏慢';
  return '卡顿';
}

/** Canonical display order for the three vanilla dimensions. */
const VANILLA_ORDER = ['overworld', 'the_nether', 'the_end'] as const;
type VanillaKey = (typeof VANILLA_ORDER)[number];

/** Fallback labels/icons in case the backend omitted them for a known key. */
const VANILLA_META: Record<VanillaKey, { label: string; icon: string }> = {
  overworld: { label: '主世界', icon: 'grass_block' },
  the_nether: { label: '下界', icon: 'netherrack' },
  the_end: { label: '末地', icon: 'end_stone' },
};

/**
 * 16x16 pixel-art block textures authored inline as character grids. Each
 * character maps to one palette colour; the grids are converted to SVG paths at
 * module load, so no external images or binary assets are ever needed.
 */
const BLOCK_TEXTURES: Record<string, { rows: string[]; palette: Record<string, string> }> = {
  // Grass block side: green grass on top fading into brown dirt.
  grass_block: {
    palette: { H: '#8fd85f', G: '#5db83f', g: '#4a9c33', D: '#7a5433', d: '#5e3f26' },
    rows: [
      'HHGGGGGGGGGGGGGH',
      'GGGGGGGGGGGGGGGG',
      'GGGGGGGGGGGGGGGG',
      'GgGGGGGGGGGGGGgG',
      'DDGGGDDDDGGGDDDD',
      'DDDDDDDDDDDDDDDD',
      'DDdDDDDDDDDDDdDD',
      'DDDDDDDDdDDDDDDD',
      'DDDDdDDDDDDDDDDD',
      'DdDDDDDDDdDDDDDD',
      'DDDDDDDDDDDDdDDD',
      'DDDdDDDDDDDDDDDD',
      'DDDDDDDdDDDDDDdD',
      'DdDDDDDDDDdDDDDD',
      'DDDDdDDDDDDDDDDD',
      'dDDDDDDDDDDDDDDd',
    ],
  },
  // Netherrack: mottled dark maroon.
  netherrack: {
    palette: { N: '#7a2f2f', n: '#5a2020', m: '#944040' },
    rows: [
      'NNNnNNNNNNmNNNNN',
      'NnNNNNNNNNNNNnNN',
      'NNNNNnNNNNNNNNNN',
      'NNmNNNNNNnNNNNnN',
      'NNNNNNNNNNNNNNNN',
      'nNNNNnNNNNNNmNNN',
      'NNNNNNNNNnNNNNnN',
      'NNnNNNNNNNNNNNNN',
      'NNNNNNmNNNNnNNNN',
      'NnNNNNNNNNNNNNnN',
      'NNNNnNNNNNNNNNNN',
      'NNNNNNNNnNNNNNNN',
      'nNNNNNNNNNNnNNNN',
      'NNnNNNNNNNNNNNNn',
      'NNNNNNNNnNNNNNNN',
      'NNNNmNNNNNNNNNNN',
    ],
  },
  // End stone: pale yellow with faint speckles.
  end_stone: {
    palette: { E: '#e3e6b0', e: '#c6c983', f: '#f2f4cf' },
    rows: [
      'EEEEEEEEEEEEEEEE',
      'EEeEEEEEEEEEEeEE',
      'EEEEEEEEeEEEEEEE',
      'EeEEEEEEEEEEEeEE',
      'EEEEEEfEEEEEEEEE',
      'EEEEEeEEEEEEEEEE',
      'EEeEEEEEEEEeEEEE',
      'EEEEEEEEEEEEEEEE',
      'EEEEEEEEEeEEEEEE',
      'EeEEEEEEEEEEEeEE',
      'EEEEEeEEEEEEEEEE',
      'EEEEEEEEeEEEEEEE',
      'EeEEEEEEEEEEEEEE',
      'EEEEEEfEEEEEEeEE',
      'EEEEEEEEEEEEEEEE',
      'EEeEEEEEEEEEEEEE',
    ],
  },
};

/** Precompiles each texture into one SVG path per colour (unit 1x1 pixels). */
function compileTexture(rows: string[], palette: Record<string, string>) {
  const byColor = new Map<string, string>();
  rows.forEach((row, y) => {
    for (let x = 0; x < row.length; x += 1) {
      const color = palette[row[x]];
      if (!color) continue;
      byColor.set(color, `${byColor.get(color) ?? ''}M${x} ${y}h1v1h-1z`);
    }
  });
  return Array.from(byColor, ([fill, d]) => ({ fill, d }));
}

const BLOCK_PATHS: Record<string, { fill: string; d: string }[]> = Object.fromEntries(
  Object.entries(BLOCK_TEXTURES).map(([kind, texture]) => [
    kind,
    compileTexture(texture.rows, texture.palette),
  ]),
);

/** Inline-SVG pixel-art block icon; renders nothing for an unknown icon key. */
const BlockIcon: React.FC<{ kind: string; size?: number }> = ({ kind, size = 36 }) => {
  const paths = BLOCK_PATHS[kind];
  if (!paths) return null;
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 16 16"
      shapeRendering="crispEdges"
      role="img"
      aria-hidden="true"
      focusable="false"
    >
      {paths.map((path) => (
        <path key={path.fill} d={path.d} fill={path.fill} />
      ))}
    </svg>
  );
};

/** Formats a reported stat, or an honest em dash when the bridge omitted it. */
function dimensionStat(value: number | null | undefined): string {
  return typeof value === 'number' && Number.isFinite(value)
    ? value.toLocaleString('en-US')
    : '—';
}

/** Resolves a display label, falling back to the raw id — never invented. */
function dimensionLabel(dimension: MetricsDimension): string {
  if (dimension.known === true && typeof dimension.label === 'string' && dimension.label) {
    return dimension.label;
  }
  if (dimension.known === true && dimension.key && dimension.key in VANILLA_META) {
    return VANILLA_META[dimension.key as VanillaKey].label;
  }
  return dimension.id || '未知维度';
}

/** Resolves an icon key for a known dimension, else null (no icon). */
function dimensionIcon(dimension: MetricsDimension): string | null {
  if (dimension.known === true && typeof dimension.icon === 'string' && dimension.icon) {
    return dimension.icon;
  }
  if (dimension.known === true && dimension.key && dimension.key in VANILLA_META) {
    return VANILLA_META[dimension.key as VanillaKey].icon;
  }
  return null;
}

/** The 加载区块 / 实体 / 玩家 stat rows shared by every dimension card. */
const DimensionStats: React.FC<{ dimension: MetricsDimension }> = ({ dimension }) => (
  <dl className="grid grid-cols-3 gap-1 text-center">
    <div className="border border-black bg-[#141711] px-1 py-1.5">
      <dt className="text-xs text-[#a4ad9f]">加载区块</dt>
      <dd className="break-all text-sm font-mono-code tabular-nums font-bold text-[#7be068]">
        {dimensionStat(dimension.loaded_chunks)}
      </dd>
    </div>
    <div className="border border-black bg-[#141711] px-1 py-1.5">
      <dt className="text-xs text-[#a4ad9f]">实体</dt>
      <dd className="break-all text-sm font-mono-code tabular-nums font-bold text-[#e2e8dd]">
        {dimensionStat(dimension.entities)}
      </dd>
    </div>
    <div className="border border-black bg-[#141711] px-1 py-1.5">
      <dt className="text-xs text-[#a4ad9f]">玩家</dt>
      <dd className="break-all text-sm font-mono-code tabular-nums font-bold text-[#e5c158]">
        {dimensionStat(dimension.players)}
      </dd>
    </div>
  </dl>
);

export const HomePanel: React.FC<HomePanelProps> = ({
  instance,
  serverState,
  onOpenLogs,
  onBasicInfoSaved,
  onManageMods,
  onStart,
  onLifecycleAccepted,
  showToast,
  onInstanceDeleted,
  activity,
  metricsVisible = true, actionsUnavailable = false, recentOperations = [],
  lifecycleOperation,
  onOpenOperations,
  onOpenOperation,
}) => {
  const [metrics, setMetrics] = useState<MetricsResponse | null>(null);
  const [metricsError, setMetricsError] = useState(false);
  const [bridgeStatus, setBridgeStatus] = useState<BridgeStatus | null>(null);
  // Delete-instance confirmation dialog state.
  // Deletion includes the full instance tree; the dialog explicitly warns about data loss.
  const [deleteDialogOpen, setDeleteDialogOpen] = useState(false);
  const [deleteError, setDeleteError] = useState('');
  const [deleting, setDeleting] = useState(false);
  const [bridgeDialogOpen, setBridgeDialogOpen] = useState(false);
  const [bridgeArtifacts, setBridgeArtifacts] = useState<BridgeArtifactItem[]>([]);
  const [bridgeMcPolicy, setBridgeMcPolicy] = useState<McVersionPolicyEvaluation | null>(null);
  const [bridgeArtifactsLoading, setBridgeArtifactsLoading] = useState(false);
  const [bridgeArtifactsError, setBridgeArtifactsError] = useState('');
  const [bridgeShowAllLoaders, setBridgeShowAllLoaders] = useState(false);
  const [bridgeShowOtherMc, setBridgeShowOtherMc] = useState(false);
  const [bridgeBusy, setBridgeBusy] = useState<string | null>(null);
  const [bridgeActionError, setBridgeActionError] = useState('');
  const recentNonRunOps = prioritizeNonRunSummaries(recentOperations, 4);
  const info = instance.modpack_info ?? null;
  const isModpack = isRealModpack(info);
  const running = serverState === 'RUNNING';
  const visual = stateVisual(serverState);
  const lastError = instanceLastError(instance);

  const displayedIcon = instance.icon_url || (isModpack ? info?.icon_url : null);

  // The bridge requires a mod loader; `null`/empty/`vanilla` all mean no loader.
  const loaderSlug = (instance.loader ?? '').trim().toLowerCase();
  const isVanilla = loaderSlug === '' || loaderSlug === 'vanilla';

  const effectiveBridgePolicy = React.useMemo<McVersionPolicyEvaluation | null>(() => {
    if (bridgeMcPolicy) return bridgeMcPolicy;
    if (bridgeStatus && (typeof bridgeStatus.bridge_supported === 'boolean' || typeof bridgeStatus.mc_supported === 'boolean')) {
      const supported = bridgeStatus.bridge_supported ?? bridgeStatus.mc_supported ?? true;
      return evaluateMcVersion(instance.mc_version || '', {
        supported,
        bridge_supported: supported,
        reason: bridgeStatus.policy_reason ?? null,
        reason_code: bridgeStatus.policy_reason_code ?? null,
      });
    }
    return instance.mc_version ? evaluateMcVersion(instance.mc_version) : null;
  }, [bridgeMcPolicy, bridgeStatus, instance.mc_version]);

  const isLegacyBridgeMc = Boolean(effectiveBridgePolicy && !effectiveBridgePolicy.bridge_supported);

  // A running / transitioning instance must be stopped before it can be deleted.
  const deleteBlocked =
    actionsUnavailable || !!lifecycleOperation || serverState === 'RUNNING' || serverState === 'STARTING' || serverState === 'STOPPING';


  // Metrics are not part of the workspace snapshot. Only sample visible, running modded servers.
  useEffect(() => {
    setMetrics(null); setMetricsError(false);
    if (!running || isVanilla || !metricsVisible) return;
    let timer: number | undefined;
    let controller: AbortController | null = null;
    const stop = () => { clearTimeout(timer); controller?.abort(); };
    const load = async () => {
      if (document.hidden) return;
      controller = new AbortController();
      const { signal } = controller;
      try {
        const response = await fetch(`/api/instances/${encodeURIComponent(instance.id)}/metrics`, { signal, credentials: 'include' });
        if (!response.ok) throw Error();
        const data = await response.json();
        if (!data || typeof data !== 'object') throw Error();
        if (!signal.aborted) { setMetrics(data); setMetricsError(false); }
      } catch { if (!signal.aborted) { setMetrics(null); setMetricsError(true); } }
      finally { if (!signal.aborted && !document.hidden) timer = window.setTimeout(load, 5000); }
    };
    const visibility = () => { stop(); if (!document.hidden) void load(); };
    visibility(); document.addEventListener('visibilitychange', visibility);
    return () => { stop(); document.removeEventListener('visibilitychange', visibility); };
  }, [instance.id, running, isVanilla, metricsVisible]);

  // GET the authoritative bridge status for the current instance.
  const fetchBridgeStatus = useCallback(async (): Promise<BridgeStatus> => {
    const response = await fetch(`/api/instances/${encodeURIComponent(instance.id)}/bridge`, {
      method: 'GET',
      headers: { Accept: 'application/json' },
      credentials: 'include',
    });
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    const data = await response.json().catch(() => null);
    const status = normalizeBridgeStatus(data);
    if (!status) throw new Error('桥接状态响应格式无效');
    return status;
  }, [instance.id]);

  // Drop any previous instance's bridge state when switching instances.
  useEffect(() => {
    setBridgeStatus(null);
  }, [instance.id]);

  // Reset the delete dialog whenever the instance changes.
  useEffect(() => {
    setDeleteDialogOpen(false);
    setDeleteError('');
    setDeleting(false);
  }, [instance.id]);

  // Load the bridge status whenever the instance (or its run state) changes.
  // A failed fetch stays silent: it must never surface a scary warning.
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const status = await fetchBridgeStatus();
        if (!cancelled) setBridgeStatus(status);
      } catch {
        if (!cancelled) setBridgeStatus(null);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [fetchBridgeStatus, serverState]);
  const loadBridgeArtifacts = useCallback(async () => {
    setBridgeArtifactsLoading(true);
    setBridgeArtifactsError('');
    try {
      const response = await fetch(`/api/instances/${encodeURIComponent(instance.id)}/bridge/recommendations`, {
        method: 'GET',
        headers: { Accept: 'application/json' },
        credentials: 'include',
      });
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      const body = await response.json().catch(() => null);
      const rawPolicy =
        body && typeof body === 'object' && body.mc_policy && typeof body.mc_policy === 'object'
          ? (body.mc_policy as McVersionPolicyEvaluation)
          : null;
      setBridgeMcPolicy(rawPolicy);
      const rawList =
        body && typeof body === 'object' && Array.isArray((body as { artifacts?: unknown }).artifacts)
          ? ((body as { artifacts: unknown[] }).artifacts)
          : [];
      const recommended = rawList
        .filter((row) => {
          if (!row || typeof row !== 'object') return false;
          const item = row as {
            verified?: boolean;
            optimistic_verified?: boolean;
            verification_kind?: string | null;
            basis?: string;
          };
          return (
            item.verified === true ||
            item.optimistic_verified === true ||
            item.verification_kind === 'direct' ||
            item.verification_kind === 'optimistic' ||
            item.basis === 'verified' ||
            item.basis === 'optimistic_verified' ||
            item.basis === 'declared' ||
            item.basis === 'optimistic'
          );
        })
        .map(normalizeBridgeArtifact)
        .filter((x): x is BridgeArtifactItem => x !== null);

      const legacyUnsupported = rawPolicy
        ? !rawPolicy.bridge_supported
        : Boolean(instance.mc_version && !evaluateMcVersion(instance.mc_version).bridge_supported);

      if (legacyUnsupported && recommended.length === 0) {
        // Legacy < 1.20.2 instances fall back to the full artifact inventory so manual selection remains available.
        const invRes = await fetch('/api/bridge/artifacts?inventory=true', {
          method: 'GET',
          headers: { Accept: 'application/json' },
          credentials: 'include',
        });
        if (invRes.ok) {
          const invBody = await invRes.json().catch(() => null);
          const invRaw =
            invBody && typeof invBody === 'object' && Array.isArray((invBody as { artifacts?: unknown }).artifacts)
              ? ((invBody as { artifacts: unknown[] }).artifacts)
              : [];
          const manualList = invRaw
            .map(normalizeBridgeArtifact)
            .filter((x): x is BridgeArtifactItem => x !== null);
          setBridgeArtifacts(manualList);
          const sameLoaderManual = manualList.filter((a) => a.loader === loaderSlug);
          const grouped = groupBridgeArtifacts(sameLoaderManual, instance.mc_version || '');
          if (grouped.current.length === 0 && grouped.other.length > 0) {
            setBridgeShowOtherMc(true);
          }
          return;
        }
      }

      setBridgeArtifacts(recommended);
    } catch (err) {
      setBridgeArtifactsError(err instanceof Error ? err.message : '加载桥接工件列表失败');
    } finally {
      setBridgeArtifactsLoading(false);
    }
  }, [instance.id, instance.mc_version, loaderSlug]);

  const openBridgeSelector = useCallback(() => {
    setBridgeActionError('');
    setBridgeShowAllLoaders(false);
    setBridgeShowOtherMc(false);
    setBridgeDialogOpen(true);
    void loadBridgeArtifacts();
  }, [loadBridgeArtifacts]);

  const installBridgeArtifact = useCallback(
    async (artifactId?: string) => {
      if (deleteBlocked || bridgeBusy) return;
      setBridgeBusy(artifactId || 'auto');
      setBridgeActionError('');
      try {
        const response = await fetch(`/api/instances/${encodeURIComponent(instance.id)}/bridge`, {
          method: 'POST',
          headers: {
            Accept: 'application/json',
            'Content-Type': 'application/json',
            Origin: window.location.origin,
            'X-MCS-Request': '1',
          },
          credentials: 'include',
          body: artifactId ? JSON.stringify({ artifact_id: artifactId }) : JSON.stringify({}),
        });
        const body = await response.json().catch(() => null);
        if (!response.ok) {
          const msg =
            body && typeof body === 'object' && typeof (body as { message?: unknown }).message === 'string'
              ? (body as { message: string }).message
              : `安装失败 (HTTP ${response.status})`;
          throw new Error(msg);
        }
        const status = await fetchBridgeStatus();
        setBridgeStatus(status);
        setBridgeDialogOpen(false);
        const installedId =
          (body && typeof body === 'object' && typeof (body as { artifact_id?: unknown }).artifact_id === 'string'
            ? (body as { artifact_id: string }).artifact_id
            : status.artifact_id) || artifactId || 'Bridge';
        showToast(`已安装桥接模组：${installedId}`);
      } catch (err) {
        const message = err instanceof Error ? err.message : '安装桥接模组失败';
        setBridgeActionError(message);
        showToast(`桥接安装失败：${message}`);
      } finally {
        setBridgeBusy(null);
      }
    },
    [bridgeBusy, deleteBlocked, fetchBridgeStatus, instance.id, showToast],
  );

  const uninstallBridge = useCallback(async () => {
    if (deleteBlocked || bridgeBusy) return;
    setBridgeBusy('uninstall');
    setBridgeActionError('');
    try {
      const response = await fetch(`/api/instances/${encodeURIComponent(instance.id)}/bridge`, {
        method: 'DELETE',
        headers: {
          Accept: 'application/json',
          Origin: window.location.origin,
          'X-MCS-Request': '1',
        },
        credentials: 'include',
      });
      const body = await response.json().catch(() => null);
      if (!response.ok) {
        const msg =
          body && typeof body === 'object' && typeof (body as { message?: unknown }).message === 'string'
            ? (body as { message: string }).message
            : `卸载失败 (HTTP ${response.status})`;
        throw new Error(msg);
      }
      const status = await fetchBridgeStatus();
      setBridgeStatus(status);
      showToast('已卸载桥接模组');
    } catch (err) {
      const message = err instanceof Error ? err.message : '卸载桥接模组失败';
      setBridgeActionError(message);
      showToast(`卸载桥接失败：${message}`);
    } finally {
      setBridgeBusy(null);
    }
  }, [bridgeBusy, deleteBlocked, fetchBridgeStatus, instance.id, showToast]);

  useEffect(() => {
    setBridgeDialogOpen(false);
    setBridgeMcPolicy(null);
    setBridgeActionError('');
    setBridgeBusy(null);
  }, [instance.id]);

  // Delete this instance. Record-only by default; wiping the instance directory
  // must be opted into. The dialog only closes (and success is only claimed) on
  // a genuine 204 response; server errors are surfaced honestly.
  const deleteInstance = useCallback(async () => {
    if (deleteBlocked || deleting) return;
    setDeleting(true);
    setDeleteError('');
    try {
      const response = await fetch(
        `/api/instances/${encodeURIComponent(instance.id)}`,
        {
          method: 'DELETE',
          headers: {
            Origin: window.location.origin,
            'X-MCS-Request': '1',
          },
          credentials: 'include',
        },
      );
      if (response.status === 204) {
        setDeleteDialogOpen(false);
        showToast('实例及其完整数据目录已删除');
        onInstanceDeleted?.(instance.id);
        return;
      }
      const body = await response.json().catch(() => null);
      const message =
        body && typeof body === 'object' && typeof (body as { message?: unknown }).message === 'string'
          ? (body as { message: string }).message
          : null;
      if (response.status === 409) {
        setDeleteError('需先停止实例');
        return;
      }
      setDeleteError(message || `删除失败：HTTP ${response.status}`);
    } catch (err) {
      setDeleteError(err instanceof Error ? err.message : '网络异常，删除未执行');
    } finally {
      setDeleting(false);
    }
  }, [deleteBlocked, deleting, instance.id, onInstanceDeleted, showToast]);

  const telemetry = metrics?.telemetry ?? null;

  const dimensions = Array.isArray(telemetry?.dimensions) ? telemetry.dimensions : [];

  // Split the reported dimensions into the recognised vanilla three (in
  // overworld → nether → end order) and everything else. `known`/`key` come
  // from the backend, so an older payload without them degrades to "other".
  const vanillaDimensions = VANILLA_ORDER.map((key) =>
    dimensions.find((dim) => dim.known === true && dim.key === key),
  ).filter((dim): dim is MetricsDimension => Boolean(dim));
  const otherDimensions = dimensions.filter(
    (dim) =>
      !(
        dim.known === true &&
        typeof dim.key === 'string' &&
        (VANILLA_ORDER as readonly string[]).includes(dim.key)
      ),
  );

  const tpsValue = typeof telemetry?.tps === 'number' ? telemetry.tps : null;
  const msptValue = typeof telemetry?.mspt === 'number' ? telemetry.mspt : null;
  const tpsText = tpsValue !== null ? tpsValue.toFixed(2) : null;
  const msptText = msptValue !== null ? `${msptValue.toFixed(1)} ms` : null;

  // JVM heap comes from the in-process bridge only (never RSS). `heap_max` may
  // be absent; fall back to the committed figure for the bar denominator.
  const heapUsedBytes =
    typeof telemetry?.jvm?.heap_used_bytes === 'number' ? telemetry.jvm.heap_used_bytes : null;
  const heapMaxBytes =
    typeof telemetry?.jvm?.heap_max_bytes === 'number'
      ? telemetry.jvm.heap_max_bytes
      : typeof telemetry?.jvm?.heap_committed_bytes === 'number'
        ? telemetry.jvm.heap_committed_bytes
        : null;
  const heapUsedText = formatBytes(heapUsedBytes);
  const heapMaxText = formatBytes(heapMaxBytes);
  const heapPercent =
    heapUsedBytes !== null && heapMaxBytes !== null && heapMaxBytes > 0
      ? Math.max(0, Math.min(100, (heapUsedBytes / heapMaxBytes) * 100))
      : null;


  return (
    <div className="flex flex-col gap-4">
      {/* Hero card */}
      <div className="mc-panel p-4 sm:p-5">
        <div className="flex flex-col sm:flex-row sm:items-start gap-4">
          <div className="shrink-0">
            {displayedIcon ? (
              <img
                src={displayedIcon}
                alt=""
                className="w-20 h-20 object-cover border-2 border-black bg-[#151813]"
              />
            ) : (
              <div className="w-20 h-20 bg-[#26351f] border-2 border-black grid place-items-center">
                <Package size={30} className="text-[#80bf62]" />
              </div>
            )}
          </div>

          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-2 flex-wrap">
              <h2 className="font-pixel text-sm text-[#e5c158] break-words">{instance.name}</h2>
              {instance.syncing_mod_info && <button type="button" onClick={onManageMods} className="inline-flex items-center gap-1.5 rounded border border-[#245c73] bg-[#0f232b] px-2 py-1 text-[10px] text-[#5fd4f0]"><Loader2 size={12} className="animate-spin" />正在同步模组信息</button>}
              <span className={`text-[9px] font-pixel border px-1.5 py-0.5 ${visual.badge}`}>
                {visual.label}
              </span>
            </div>
            <div className="text-[10px] font-mono-code text-[#8e9988] mt-1">实例 ID: {instance.id}</div>

            <div className="flex flex-wrap items-center gap-2 mt-4">

              <InstanceBasicInfoEdit key={instance.id} instance={instance} currentIcon={displayedIcon}
                onSaved={onBasicInfoSaved} />
              {!running && (serverState === 'CRASHED' ? (
                <button
                  type="button"
                  onClick={onStart}
                  disabled={actionsUnavailable || !!lifecycleOperation}
                  className="mc-btn mc-btn-red text-[10px] py-1.5 px-3 flex items-center gap-1.5 disabled:opacity-50"
                  title={actionsUnavailable ? '工作区暂未同步，请稍后重试' : lifecycleOperation ? '已有启停操作进行中' : '先确认崩溃进程已停止，再重新启动实例'}
                >
                  <AlertCircle size={12} /> 确认崩溃并重启
                </button>
              ) : (
                <button
                  type="button"
                  onClick={onStart}
                  disabled={actionsUnavailable || !!lifecycleOperation || serverState === 'STARTING' || serverState === 'STOPPING'}
                  title={
                    actionsUnavailable
                      ? '工作区暂未同步，请稍后重试'
                      : lifecycleOperation
                        ? '已有启停操作进行中'
                        : serverState === 'STARTING'
                          ? '实例正在启动中'
                          : serverState === 'STOPPING'
                            ? '实例正在停止中'
                            : '启动实例'
                  }
                  className="mc-btn mc-btn-green text-[10px] py-1.5 px-3 flex items-center gap-1.5 disabled:opacity-50"
                >
                  <Play size={12} /> 启动
                </button>
              ))}
              <LifecycleControls key={`${instance.id}:${running}`} instanceId={instance.id} name={instance.name}
                operation={lifecycleOperation} snapshotToken={recentOperations} running={running} onAccepted={onLifecycleAccepted} showToast={showToast} />

              {/* 删除实例（危险操作）：运行/过渡中的实例需先停止。置于操作行最右侧。 */}
              <div className="ml-auto flex items-center gap-2 flex-wrap">
                {!isVanilla && (
                  <button type="button" onClick={openBridgeSelector} aria-haspopup="dialog"
                    title={isLegacyBridgeMc ? `MC ${instance.mc_version} (< ${MIN_SUPPORTED_MC_VERSION}) 仅支持手动选择桥接模组` : undefined}
                    className="mc-btn mc-btn-gray text-[10px] py-1.5 px-3 flex items-center gap-1.5">
                    <Package size={12} /> {bridgeStatus?.installed ? '管理已安装桥接模组' : '安装桥接模组'}
                  </button>
                )}
                <button
                  type="button"
                  onClick={() => {
                    setDeleteError('');
                    setDeleteDialogOpen(true);
                  }}
                  disabled={deleteBlocked}
                  title={
                    actionsUnavailable
                      ? '工作区暂未同步，暂不可删除'
                      : lifecycleOperation
                        ? '已有启停操作进行中，请稍候'
                        : deleteBlocked
                          ? '请先停止实例后再删除'
                          : '删除该实例'
                  }
                  className="mc-btn mc-btn-red text-[10px] py-1.5 px-3 flex items-center gap-1.5 disabled:opacity-50"
                >
                  <Trash2 size={12} /> 删除实例
                </button>
              </div>
            </div>

            {serverState === 'CRASHED' && (
              <div className="mt-3 border-2 border-[#5c1f1f] bg-[#2a1212] px-3 py-2 text-[11px] font-mono-code text-[#ffb0b0] flex items-start gap-2">
                <AlertCircle size={14} className="text-[#ff6b6b] mt-0.5 shrink-0" />
                <div className="min-w-0">
                  <div className="font-bold text-[#ff6b6b]">实例已崩溃</div>
                  <div className="mt-0.5 break-words">
                    {lastError ? lastError : '服务端进程异常退出。请确认崩溃进程已停止后重新启动。'}
                    <div className="mt-1 text-[#d2b4a9]">控制台已保留退出前输出。</div>
                    {onOpenLogs && <button type="button" onClick={onOpenLogs} className="mt-1 underline hover:text-white">查看运行日志与异常堆栈</button>}
                  </div>
                </div>
              </div>
            )}
          </div>
        </div>

      </div>

      {/* Instance non-run operation activity alert (counts from the selected workspace snapshot, excluding run) */}
      {((activity && (activity.running > 0 || activity.blocked > 0 || activity.cleanup_pending > 0)) ||
        recentNonRunOps.length > 0) && (
        <section
          data-testid="home-operation-activity"
          className="mc-panel border-2 border-[#46543b] bg-[#1a2017] p-4 space-y-3"
        >
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex flex-wrap items-center gap-2">
              <ListChecks size={15} className="text-[#e5c158] shrink-0" />
              <span className="font-pixel text-[11px] text-[#e5c158]">实例操作活动</span>
              {activity && (
                <div className="flex flex-wrap items-center gap-1.5 text-[10px] font-mono-code">
                  {activity.running > 0 && (
                    <span className="border border-[#245c73] bg-[#0f232b] px-1.5 py-0.5 text-[#5fd4f0]">
                      进行中 {activity.running}
                    </span>
                  )}
                  {activity.blocked > 0 && (
                    <span className="border border-[#7a5a1a] bg-[#2e2410] px-1.5 py-0.5 text-[#e5c158]">
                      阻断待处理 {activity.blocked}
                    </span>
                  )}
                  {activity.cleanup_pending > 0 && (
                    <span className="border border-[#684333] bg-[#2b211a] px-1.5 py-0.5 text-[#edb49a]">
                      待清理 {activity.cleanup_pending}
                    </span>
                  )}
                </div>
              )}
            </div>
            {onOpenOperations && (
              <button
                type="button"
                onClick={onOpenOperations}
                className="mc-btn mc-btn-gray !px-2.5 !py-1 !text-[10px] gap-1"
              >
                <span>查看全部操作</span>
                <ChevronRight size={12} />
              </button>
            )}
          </div>

          {recentNonRunOps.length > 0 ? (
            <div className="space-y-1.5">
              {recentNonRunOps.map((op) => {
                const meta = operationStatusMeta(op.status);
                const cleanupMeta = cleanupLabel(op.cleanup);
                return (
                  <button
                    key={op.id}
                    type="button"
                    data-testid="home-operation-item"
                    data-operation-id={op.id}
                    onClick={() => (onOpenOperation ? onOpenOperation(op.id) : onOpenOperations?.())}
                    className="w-full text-left border border-black bg-[#131711] hover:border-[#87cf69] hover:bg-[#192016] px-3 py-2 flex items-center justify-between gap-3 transition-colors"
                  >
                    <div className="min-w-0 flex items-center gap-2 text-xs font-mono-code">
                      <span className={`w-2 h-2 shrink-0 ${meta.dotClass} ${meta.pulse ? 'animate-pulse' : ''}`} />
                      <span className="font-medium text-[#e8ece1] truncate">
                        {operationKindLabel(op.kind)}
                      </span>
                      <span className="text-[11px] text-[#9cae91] truncate">
                        · {op.cleanup === 'failed' || op.cleanup === 'pending' ? cleanupMeta.label : operationPhaseLabel(op.phase)}
                      </span>
                    </div>
                    <div className="shrink-0 flex items-center gap-2 text-[10px] font-mono-code">
                      <span className={`border px-1.5 py-0.5 font-pixel text-[8px] ${meta.badgeClass}`}>
                        {meta.label}
                      </span>
                      <ChevronRight size={12} className="text-[#8e9988]" />
                    </div>
                  </button>
                );
              })}
            </div>
          ) : (
            <p className="text-[11px] font-mono-code text-[#8e9988]">
              存在未完成或待清理操作统计，点击“查看全部操作”查看详情与进度。
            </p>
          )}
        </section>
      )}
      {/* Runtime metrics — modded instances only, and only while running. */}
      {!isVanilla && running && (
        <section className="mc-panel p-4 sm:p-5">
          <div className="flex items-center justify-between gap-2 flex-wrap">
            <div className="flex items-center gap-2 flex-wrap">
              <h2 className="ui-panel-title"><Activity aria-hidden="true" />服务指标</h2>
            </div>

          </div>
          {metricsError ? (
            <div className="mt-4 flex items-center gap-2 text-sm text-[#f0b0b0]">
              <AlertCircle size={14} className="text-[#ff6b6b]" /> 指标不可用
            </div>
          ) : !metrics ? (
            <div className="mt-4 flex items-center gap-2 text-sm text-[#8e9988]">
              <Loader2 size={14} className="animate-spin" /> 正在获取运行指标…
            </div>
          ) : (
            <>
              {metrics.bridge?.stale && (
                <p className="mt-3 text-sm text-[#e5c158]">遥测数据已过期，以下指标和玩家名单为上次采样。</p>
              )}
              {/* Row 1: TPS readout (left) + JVM heap progress bar (right). */}
              <div className="mt-4 grid grid-cols-1 gap-3 sm:grid-cols-2">
                <div className="mc-stat-card min-w-0">
                  <div className="flex flex-wrap items-baseline gap-2">
                    <span className="text-sm font-semibold text-[#717d6b]">TPS</span>
                    <span className="text-xl font-mono-code tabular-nums font-bold text-[#7be068]">{tpsText ?? '暂无'}</span>
                    {tpsValue !== null && (
                      <span className="text-xs text-[#8e9988]">{tpsHint(tpsValue)}</span>
                    )}
                  </div>
                  <div className="mt-1 text-xs text-[#a4ad9f]">
                    MSPT <span className="font-mono-code tabular-nums text-[#e2e8dd]">{msptText ?? '暂无'}</span>
                  </div>
                </div>

                <div className="mc-stat-card min-w-0">
                  <div className="mb-1.5 flex items-center gap-2 text-sm font-semibold text-[#cdd6c6]">
                    <MemoryStick size={12} className="text-[#8fdf76]" /> JVM 堆内存
                  </div>
                  {heapUsedText && heapMaxText && heapPercent !== null ? (
                    <div>
                      <div className="flex flex-wrap items-baseline justify-between gap-2 text-sm text-[#e2e8dd]">
                        <span>
                          堆 {heapUsedText} / {heapMaxText}
                        </span>
                        <span className="text-[#8e9988]">{heapPercent.toFixed(0)}%</span>
                      </div>
                      <div className="mt-1.5 mc-progress-bar mc-progress-bar-sm w-full" role="progressbar" aria-label="JVM 堆内存使用率" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(heapPercent)}>
                        <div className={heapPercent >= 90 ? 'mc-progress-fill-danger' : heapPercent >= 75 ? 'mc-progress-fill-warning' : 'mc-progress-fill-success'} style={{ width: `${heapPercent}%` }} />
                      </div>
                    </div>
                  ) : (
                    <div className="text-sm text-[#8e9988]">
                      暂无 JVM 数据
                    </div>
                  )}
                </div>
              </div>

              <OnlinePlayers
                instanceId={instance.id}
                count={telemetry?.online_players}
                players={telemetry?.players}
                truncated={telemetry?.players_truncated}
              />

              {/* Row 3: dimension cards, only when the bridge reported any. */}
              {dimensions.length > 0 && (
                <div className="mt-4">
                  <div className="mb-2 flex items-center gap-2 text-sm font-semibold text-[#cdd6c6]">
                    维度
                    {telemetry?.dimensions_truncated && (
                      <span className="text-xs normal-case text-[#e5c158]">（列表已截断）</span>
                    )}
                  </div>

                  {vanillaDimensions.length > 0 && (
                    <div className="grid grid-cols-[repeat(auto-fit,minmax(min(100%,15rem),1fr))] gap-3">
                      {vanillaDimensions.map((dimension) => {
                        const icon = dimensionIcon(dimension);
                        return (
                          <div
                            key={`vanilla-${dimension.key ?? dimension.id}`}
                            className="mc-panel-sub flex flex-col gap-2.5 p-3"
                          >
                            <div className="flex items-center gap-2.5">
                              {icon && (
                                <span className="shrink-0 border-2 border-black bg-[#10120f] p-0.5 leading-none">
                                  <BlockIcon kind={icon} />
                                </span>
                              )}
                              <span className="text-sm font-semibold text-[#e5c158] break-all">
                                {dimensionLabel(dimension)}
                              </span>
                            </div>
                            <DimensionStats dimension={dimension} />
                          </div>
                        );
                      })}
                    </div>
                  )}

                  {otherDimensions.length > 0 && (
                    <div className={vanillaDimensions.length > 0 ? 'mt-4' : ''}>
                      <div className="mb-2 text-xs font-semibold text-[#8e9988]">其他维度</div>
                      <div className="grid grid-cols-[repeat(auto-fit,minmax(min(100%,15rem),1fr))] gap-3">
                        {otherDimensions.map((dimension, index) => (
                          <div
                            key={`other-${dimension.id ?? 'dim'}-${index}`}
                            className="mc-panel-sub flex flex-col gap-2.5 p-3"
                          >
                            <div className="text-sm font-semibold text-[#e2e8dd] break-all">
                              维度：{dimension.id || '未知维度'}
                            </div>
                            <DimensionStats dimension={dimension} />
                          </div>
                        ))}
                      </div>
                    </div>
                  )}
                </div>
              )}
            </>
          )}
        </section>
      )}


      {/* 手动选择 / 更换桥接模组对话框 */}
      {bridgeDialogOpen && (
        <WorkspaceDialog title={bridgeStatus?.installed ? '管理已安装桥接模组' : '安装桥接模组'}
          onClose={() => setBridgeDialogOpen(false)} footer={<>
            {bridgeStatus?.installed ? (
              <button
                type="button"
                className="ui-btn mc-btn-red"
                disabled={deleteBlocked || !!bridgeBusy}
                title={bridgeBusy ? '正在处理桥接操作' : deleteBlocked ? '请先停止实例后再卸载桥接模组' : '卸载当前桥接模组'}
                onClick={() => void uninstallBridge()}
              >
                {bridgeBusy === 'uninstall' ? '正在卸载…' : '卸载桥接模组'}
              </button>
            ) : bridgeStatus?.compatible && (
              <button
                type="button"
                className="ui-btn mc-btn-green"
                disabled={deleteBlocked || !!bridgeBusy}
                title={bridgeBusy ? '正在处理桥接操作' : deleteBlocked ? '请先停止实例后再安装桥接模组' : '安装推荐桥接版本'}
                onClick={() => void installBridgeArtifact()}
              >
                {bridgeBusy === 'auto' ? '正在安装…' : '安装推荐版本'}
              </button>
            )}
            <button type="button" className="ui-btn" onClick={() => setBridgeDialogOpen(false)}>返回</button>
          </>}>
            <div className="space-y-4">
              {/* Instance environment summary */}
              <div className="grid grid-cols-2 sm:grid-cols-4 gap-2 text-[11px] font-mono-code">
                <div className="border border-black bg-[#151813] px-3 py-2">
                  <div className="text-[9px] text-[#717d6b]">当前实例</div>
                  <div className="font-bold text-[#e2e8dd] truncate" title={instance.name}>
                    {instance.name}
                  </div>
                </div>
                <div className="border border-black bg-[#151813] px-3 py-2">
                  <div className="text-[9px] text-[#717d6b]">Minecraft</div>
                  <div className="font-bold text-[#e2e8dd]">{instance.mc_version || '—'}</div>
                </div>
                <div className="border border-black bg-[#151813] px-3 py-2">
                  <div className="text-[9px] text-[#717d6b]">模组加载器</div>
                  <div className="font-bold text-[#e5c158] flex items-center gap-1.5 flex-wrap">
                    <span>{loaderDisplay(instance.loader, instance.loader_version) || 'Vanilla'}</span>
                    {!instance.loader_version && !isVanilla && (
                      <span className="text-[9px] text-[#f0b0b0] font-normal">(未记录版本)</span>
                    )}
                  </div>
                </div>
                <div className="border border-black bg-[#151813] px-3 py-2">
                  <div className="text-[9px] text-[#717d6b]">当前桥接状态</div>
                  <div className="font-bold text-[#8fdf76] break-words flex flex-wrap items-center gap-1.5">
                    <span>
                      {bridgeStatus?.installed
                        ? [bridgeStatus.artifact_id || '已安装', bridgeStatus.bridge_version && `v${bridgeStatus.bridge_version}`].filter(Boolean).join(' · ')
                        : bridgeStatus ? '未安装' : '暂未获取状态'}
                    </span>
                    {bridgeStatus?.match_basis === 'verified' && (
                      <span className="border border-[#2d5a2b] bg-[#142614] px-1 py-0.2 text-[9px] font-normal text-[#7be068]">
                        ✓ 实测
                      </span>
                    )}
                    {bridgeStatus?.match_basis === 'optimistic_verified' && (
                      <span className="border border-dashed border-[#2b6a82] bg-[#10232b] px-1 py-0.2 text-[9px] font-normal text-[#6cdbf0]">
                        ≈ 乐观
                      </span>
                    )}
                  </div>
                </div>
              </div>

              {isLegacyBridgeMc && (
                <div className="border border-[#5a4a1e] bg-[#241f10] px-3 py-2 text-xs font-mono-code text-[#e5c158] flex items-center gap-2">
                  <AlertTriangle size={14} className="shrink-0" />
                  <span>
                    MC {instance.mc_version} 低于 {effectiveBridgePolicy?.min_supported_version || MIN_SUPPORTED_MC_VERSION}，不支持官方 Bridge 自动验证；可手动选择下方工件安装。
                  </span>
                </div>
              )}

              <div className="space-y-1 text-xs text-[#a4ad9f]">
                {!isLegacyBridgeMc && bridgeStatus && !bridgeStatus.compatible && <p>{formatBridgeReason(bridgeStatus.reason, loaderSlug, instance.loader_version)}</p>}
                {bridgeStatus?.installed && running && <p>遥测连接：{metrics?.bridge?.stale ? '数据已过期' : metrics?.bridge?.connected ? '已连接' : '等待连接'}</p>}
                <p>{deleteBlocked ? '请先停止实例，再安装、更换或卸载桥接模组。' : '安装或更换的桥接模组将在实例下次启动时加载。'}</p>
              </div>
              {bridgeActionError && (
                <div className="border-2 border-[#5c1f1f] bg-[#2a1212] px-3 py-2 text-[11px] font-mono-code text-[#ffb0b0] flex items-center gap-2">
                  <AlertCircle size={14} className="text-[#ff6b6b] shrink-0" />
                  <span>{bridgeActionError}</span>
                </div>
              )}

              {!bridgeArtifactsLoading && <BridgeRecommendationList instanceId={instance.id} mcVersion={instance.mc_version} />}
              {/* Filter header */}
              {(() => {
                const matchingArtifacts = bridgeArtifacts.filter((a) => a.loader === loaderSlug);
                const { current, other } = groupBridgeArtifacts(
                  bridgeShowAllLoaders ? bridgeArtifacts : matchingArtifacts, instance.mc_version || '',
                );
                const visibleArtifacts = bridgeShowOtherMc ? [...current, ...other] : current;
                return (
                  <>
                    <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[#2c3329] pb-2.5 text-[11px] font-mono-code">
                      <div className="text-[#cdd6c6]">
                        匹配 MC <span className="text-[#e5c158] font-bold">{instance.mc_version || '未知'}</span>
                        （{bridgeShowAllLoaders ? '全部加载器' : loaderSlug.toUpperCase()}）：<span className="text-[#8fdf76] font-bold">{current.length}</span> 个
                      </div>
                      <div className="flex items-center gap-2">
                        {bridgeArtifacts.length > matchingArtifacts.length && (
                          <button
                            type="button"
                            onClick={() => setBridgeShowAllLoaders((v) => !v)}
                            className="mc-btn mc-btn-gray text-[10px] py-1 px-2.5"
                          >
                            {bridgeShowAllLoaders
                              ? `仅看 ${loaderSlug.toUpperCase()} (${matchingArtifacts.length})`
                              : `显示全部加载器 (${bridgeArtifacts.length})`}
                          </button>
                        )}
                        <button
                          type="button"
                          onClick={() => void loadBridgeArtifacts()}
                          disabled={bridgeArtifactsLoading}
                          className="mc-btn mc-btn-gray text-[10px] py-1 px-2.5 flex items-center gap-1"
                        >
                          <RefreshCw size={11} className={bridgeArtifactsLoading ? 'animate-spin' : ''} /> 刷新列表
                        </button>
                      </div>
                    </div>

                    {!bridgeArtifactsLoading && !bridgeArtifactsError && other.length > 0 && (
                      <button type="button" aria-expanded={bridgeShowOtherMc}
                        onClick={() => setBridgeShowOtherMc(v => !v)} className="mc-btn mc-btn-gray text-[11px] py-1 px-2.5">
                        {bridgeShowOtherMc ? '收起其他' : '显示其他'} MC 版本（{other.length}）
                      </button>
                    )}
                    {bridgeArtifactsLoading ? (
                      <div className="py-10 flex items-center justify-center gap-2 text-xs font-mono-code text-[#8e9988]">
                        <Loader2 size={15} className="animate-spin text-[#8fdf76]" /> 正在加载可用桥接工件…
                      </div>
                    ) : bridgeArtifactsError ? (
                      <div className="border-2 border-[#5c1f1f] bg-[#2a1212] p-3 text-xs font-mono-code text-[#ffb0b0]">
                        加载失败：{bridgeArtifactsError}
                      </div>
                    ) : visibleArtifacts.length === 0 ? (
                      <div className="border border-black bg-[#151813] p-6 text-center text-xs font-mono-code text-[#8e9988]">
                        {isLegacyBridgeMc
                          ? `暂无可用的桥接工件。历史版本（< ${effectiveBridgePolicy?.min_supported_version || MIN_SUPPORTED_MC_VERSION}）不支持自动验证，可先导入桥接文件后手动选择。`
                          : `此实例当前没有可安装的桥接工件。请在「Bridge 兼容性验证」里验证 MC ${instance.mc_version || '未知版本'} 与此加载器的确切组合。`}
                      </div>
                    ) : (
                      <div className="space-y-2.5">
                        {visibleArtifacts.map((art) => {
                          const isCurrent =
                            bridgeStatus?.installed && bridgeStatus.artifact_id === art.artifact_id;
                          const sameLoader = art.loader === loaderSlug;
                          const isInstalling = bridgeBusy === art.artifact_id;
                          const isDirect =
                            art.verified === true ||
                            art.verification_kind === 'direct' ||
                            art.basis === 'verified';
                          const isOptimistic =
                            !isDirect &&
                            (art.optimistic_verified === true ||
                              art.verification_kind === 'optimistic' ||
                              art.basis === 'optimistic_verified');
                          const bounds = art.optimistic_bounds;
                          return (
                            <div
                              key={art.artifact_id}
                              data-testid="bridge-artifact-option"
                              data-artifact-id={art.artifact_id}
                              className={`border-2 p-3.5 transition-colors flex flex-col sm:flex-row sm:items-center justify-between gap-3 font-mono-code ${
                                isCurrent
                                  ? 'border-[#3a7a30] bg-[#162414]'
                                  : 'border-black bg-[#161914] hover:border-[#3b4736]'
                              }`}
                            >
                              <div className="min-w-0 space-y-1.5">
                                <div className="flex flex-wrap items-center gap-2">
                                  <span className="font-bold text-xs text-[#f0f4ea] break-all">
                                    {art.artifact_id}
                                  </span>
                                  <span className="border border-[#3b4238] bg-[#10120e] px-1.5 py-0.5 text-[10px] text-[#8fdf76]">
                                    v{art.bridge_version}
                                  </span>
                                  <span className="border border-[#4d4224] bg-[#231d10] px-1.5 py-0.5 font-pixel text-[8px] text-[#e5c158] uppercase">
                                    {art.loader}
                                  </span>
                                  {isDirect && (
                                    <span className="border border-[#2d5a2b] bg-[#142614] px-1.5 py-0.5 text-[10px] text-[#7be068]">
                                      ✓ 实测
                                    </span>
                                  )}
                                  {isOptimistic && (
                                    <span
                                      className="border border-dashed border-[#2b6a82] bg-[#10232b] px-1.5 py-0.5 text-[10px] text-[#6cdbf0]"
                                      title={
                                        bounds
                                          ? `由边界 ${bounds.low} ↔ ${bounds.high} 实测乐观推断`
                                          : '由同系列首尾版本实测乐观推断'
                                      }
                                    >
                                      ≈ 乐观{bounds ? ` (${bounds.low}↔${bounds.high})` : ''}
                                    </span>
                                  )}
                                  {isCurrent && (
                                    <span className="border border-[#2d5a2b] bg-[#142614] px-1.5 py-0.5 font-pixel text-[8px] text-[#7be068]">
                                      当前已安装
                                    </span>
                                  )}
                                </div>
                                <div className="flex flex-wrap gap-x-4 gap-y-1 text-[11px] text-[#a4ad9f]">
                                  <span>
                                    支持 MC: <strong className="text-[#e2e8dd]">{art.mc_versions.join(' / ')}</strong>
                                  </span>
                                  <span>
                                    加载器范围:{' '}
                                    <strong className="text-[#e2e8dd]">{art.loader_versions.join(' / ')}</strong>
                                  </span>
                                  <span>
                                    最低 Java: <strong className="text-[#8fdf76]">Java {art.java_major}+</strong>
                                  </span>
                                  {art.size > 0 && (
                                    <span>大小: {(art.size / 1024).toFixed(1)} KB</span>
                                  )}
                                </div>
                              </div>

                              <div className="shrink-0 flex items-center gap-2">
                                <button
                                  type="button"
                                  data-testid="bridge-artifact-install-btn"
                                  data-artifact-id={art.artifact_id}
                                  disabled={!bridgeStatus || !sameLoader || deleteBlocked || bridgeBusy !== null}
                                  onClick={() => void installBridgeArtifact(art.artifact_id)}
                                  title={
                                    !sameLoader
                                      ? `加载器不匹配（实例为 ${loaderSlug}，工件为 ${art.loader}）`
                                      : deleteBlocked
                                        ? '请先停止实例后再安装或更换桥接'
                                        : isCurrent
                                          ? '重新安装此桥接版本'
                                          : '选择并安装此桥接版本'
                                  }
                                  className={`mc-btn text-[10px] py-1.5 px-3 flex items-center gap-1.5 disabled:opacity-50 ${
                                    isCurrent ? 'mc-btn-gray' : 'mc-btn-green'
                                  }`}
                                >
                                  {isInstalling ? (
                                    <Loader2 size={12} className="animate-spin" />
                                  ) : (
                                    <CheckCircle2 size={12} />
                                  )}
                                  {isCurrent
                                    ? '重新安装'
                                    : bridgeStatus?.installed
                                      ? '更换为此版本'
                                      : '选择并安装'}
                                </button>
                              </div>
                            </div>
                          );
                        })}
                      </div>
                    )}
                  </>
                );
              })()}
            </div>

        </WorkspaceDialog>
      )}
      {/* 删除实例确认对话框 */}
      {deleteDialogOpen && (
        <div
          className="mc-dialog-overlay"
          onClick={() => {
            if (!deleting) setDeleteDialogOpen(false);
          }}
        >
          <div
            role="dialog"
            aria-modal="true"
            aria-labelledby="delete-instance-title"
            onClick={(event) => event.stopPropagation()}
            className="mc-dialog-surface mc-dialog-compact"
          >
            <div className="mc-dialog-header mc-dialog-header-danger">
              <div className="flex items-center gap-2 min-w-0">
                <AlertTriangle size={16} className="shrink-0 text-[#ff6b6b]" />
                <div id="delete-instance-title" className="mc-dialog-title mc-dialog-title-danger">
                  删除实例
                </div>
              </div>
              <button
                type="button"
                disabled={deleting}
                onClick={() => setDeleteDialogOpen(false)}
                aria-label="关闭"
                className="ui-btn ui-btn-icon shrink-0"
              >
                <X size={16} />
              </button>
            </div>

            <div className="mc-dialog-body space-y-3">
              <p className="text-xs font-mono-code text-[#b8c2b3] leading-relaxed">
                即将删除实例{' '}
                <span className="font-bold text-[#e5c158]">{instance.name}</span>
                <span className="text-[#8e9988]">（ID: {instance.id}）</span>。
                <span className="font-bold text-[#ff6b6b]">此操作不可撤销。</span>
              </p>

              <p className="border border-[#6b2b2b] bg-[#2a1212] p-3 text-[11px] font-mono-code text-[#ffb0b0] leading-relaxed">将永久删除全部存档、模组、配置、日志及实例记录，无法撤销。请先备份。</p>

              {deleteError && (
                <div className="border-2 border-[#5c1f1f] bg-[#2a1212] px-3 py-2 text-[11px] font-mono-code text-[#ffb0b0] flex items-start gap-2">
                  <AlertCircle size={14} className="mt-0.5 shrink-0 text-[#ff6b6b]" />
                  <span>{deleteError}</span>
                </div>
              )}
            </div>

            <div className="mc-dialog-footer">
              <button
                type="button"
                onClick={() => setDeleteDialogOpen(false)}
                disabled={deleting}
                className="ui-btn"
              >
                取消
              </button>
              <button
                type="button"
                onClick={() => void deleteInstance()}
                disabled={deleting || deleteBlocked}
                title={deleting ? '正在删除实例' : deleteBlocked ? '请先停止实例后再删除' : '永久删除此实例'}
                className="ui-btn mc-btn mc-btn-red"
              >
                {deleting ? <Loader2 size={12} className="animate-spin" /> : <Trash2 size={12} />}
                {deleting ? '删除中…' : '确认删除'}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
};
