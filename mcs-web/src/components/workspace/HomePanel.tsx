import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  Activity,
  AlertCircle,
  AlertTriangle,
  Box,
  CheckCircle2,
  ExternalLink,
  Loader2,
  MemoryStick,
  Package,
  Play,
  RefreshCw,
  SlidersHorizontal,
  Square,
  Trash2,
  Users,
  Wifi,
  WifiOff,
  X,
} from 'lucide-react';
import type { ModpackItem } from '../../types/installer';
import {
  fetchJavaRuntime,
  isRealModpack,
  loaderDisplay,
  modpackItemFromInfo,
  normalizeProvider,
  providerLabel,
  providerProjectUrl,
  type InstanceSelectItem,
} from './instanceTypes';
import { instanceLastError, stateVisual } from '../layout/InstanceSelector';

export type ServerState = 'RUNNING' | 'STOPPED' | 'STARTING' | 'STOPPING' | 'CRASHED';

/** Structured JVM options (backend `InstanceJvmOptions`) when the parent exposes it. */
interface LaunchJvmOptions {
  java_path?: string | null;
  xms?: string | null;
  xmx?: string | null;
  custom_flags?: string[] | null;
  game_args?: string[] | null;
  env?: Record<string, string> | null;
}

interface UpdateNotice {
  has_update?: boolean;
  current_version_name?: string;
  latest_version_name?: string;
  release_channel?: string;
}

interface HomePanelProps {
  instance: InstanceSelectItem;
  serverState: ServerState;
  onStart: () => void;
  onStop: () => void;
  onOpenModpackDetail: (modpack: ModpackItem & { raw_id: string }) => void;
  showToast: (message: string) => void;
  /** Notifies App that an instance was deleted so it can refresh and reselect. */
  onInstanceDeleted?: (id: string) => void;
}

type UpdateState = 'idle' | 'loading' | 'none' | 'available' | 'not-modpack' | 'error';

interface MetricsPlayer {
  name?: string | null;
  uuid?: string | null;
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
interface MetricsBridge {
  connected?: boolean | null;
  stale?: boolean | null;
  received_at_ms?: number | null;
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
  bridge?: MetricsBridge | null;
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
  };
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
      <dt className="text-[8px] font-mono-code text-[#717d6b]">加载区块</dt>
      <dd className="text-[11px] font-mono-code font-bold text-[#55ff55]">
        {dimensionStat(dimension.loaded_chunks)}
      </dd>
    </div>
    <div className="border border-black bg-[#141711] px-1 py-1.5">
      <dt className="text-[8px] font-mono-code text-[#717d6b]">实体</dt>
      <dd className="text-[11px] font-mono-code font-bold text-[#e2e8dd]">
        {dimensionStat(dimension.entities)}
      </dd>
    </div>
    <div className="border border-black bg-[#141711] px-1 py-1.5">
      <dt className="text-[8px] font-mono-code text-[#717d6b]">玩家</dt>
      <dd className="text-[11px] font-mono-code font-bold text-[#e5c158]">
        {dimensionStat(dimension.players)}
      </dd>
    </div>
  </dl>
);

export const HomePanel: React.FC<HomePanelProps> = ({
  instance,
  serverState,
  onStart,
  onStop,
  onOpenModpackDetail,
  showToast,
  onInstanceDeleted,
}) => {
  const [javaVersion, setJavaVersion] = useState<string | null>(null);
  const [updateState, setUpdateState] = useState<UpdateState>('idle');
  const [updateNotice, setUpdateNotice] = useState<UpdateNotice | null>(null);
  const [updateError, setUpdateError] = useState('');
  const [metrics, setMetrics] = useState<MetricsResponse | null>(null);
  const [metricsError, setMetricsError] = useState(false);
  const [bridgeStatus, setBridgeStatus] = useState<BridgeStatus | null>(null);
  // Read-only launch-parameters dialog. Never edits; only previews real data.
  const [launchDialogOpen, setLaunchDialogOpen] = useState(false);
  // Delete-instance confirmation dialog state. Record-only deletion is the
  // default; wiping the instance directory must be opted into explicitly.
  const [deleteDialogOpen, setDeleteDialogOpen] = useState(false);
  const [deleteFiles, setDeleteFiles] = useState(false);
  const [deleteError, setDeleteError] = useState('');
  const [deleting, setDeleting] = useState(false);
  const launchButtonRef = useRef<HTMLButtonElement | null>(null);
  const launchDialogRef = useRef<HTMLDivElement | null>(null);

  const info = instance.modpack_info ?? null;
  const isModpack = isRealModpack(info);
  const providerSlug = normalizeProvider(info?.provider);
  const loader = loaderDisplay(instance.loader, instance.loader_version);
  const projectUrl = isModpack && info ? providerProjectUrl(info) || info.website_url || null : null;
  const running = serverState === 'RUNNING';
  const visual = stateVisual(serverState);
  const lastError = instanceLastError(instance);

  // Real launch configuration only — absent data stays absent (never invented).
  const launchSpec = instance.launch_spec ?? null;
  const jvmOptions =
    (instance as InstanceSelectItem & { jvm_options?: LaunchJvmOptions | null }).jvm_options ?? null;

  // The bridge requires a mod loader; `null`/empty/`vanilla` all mean no loader.
  const loaderSlug = (instance.loader ?? '').trim().toLowerCase();
  const isVanilla = loaderSlug === '' || loaderSlug === 'vanilla';

  // A running / transitioning instance must be stopped before it can be deleted.
  const deleteBlocked =
    serverState === 'RUNNING' || serverState === 'STARTING' || serverState === 'STOPPING';

  // Java runtime from preflight; only shown when the ACTUAL runtime is
  // reported. Omitted entirely when unavailable — never a recommendation.
  useEffect(() => {
    let cancelled = false;
    setJavaVersion(null);
    const controller = new AbortController();
    (async () => {
      const version = await fetchJavaRuntime(instance.id, controller.signal);
      if (!cancelled) setJavaVersion(version);
    })();
    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [instance.id]);

  // Reset update state whenever the instance changes.
  useEffect(() => {
    setUpdateState('idle');
    setUpdateNotice(null);
    setUpdateError('');
  }, [instance.id]);

  const checkUpdate = useCallback(async () => {
    setUpdateState('loading');
    setUpdateError('');
    try {
      const response = await fetch(`/api/instances/${encodeURIComponent(instance.id)}/update`, {
        method: 'GET',
        headers: { Accept: 'application/json' },
        credentials: 'include',
      });
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      const data: UpdateNotice | null = await response.json().catch(() => null);
      setUpdateNotice(data);
      if (data === null) setUpdateState('not-modpack');
      else setUpdateState(data.has_update ? 'available' : 'none');
    } catch (err) {
      setUpdateNotice(null);
      setUpdateError(err instanceof Error ? err.message : '检查更新失败');
      setUpdateState('error');
    }
  }, [instance.id]);

  // Runtime metrics: fetch once per instance, then poll every 5s while running.
  useEffect(() => {
    let cancelled = false;
    let timer: ReturnType<typeof setInterval> | null = null;

    const load = async () => {
      try {
        const response = await fetch(`/api/instances/${encodeURIComponent(instance.id)}/metrics`, {
          method: 'GET',
          headers: { Accept: 'application/json' },
          credentials: 'include',
        });
        if (!response.ok) throw new Error(`HTTP ${response.status}`);
        const data = await response.json().catch(() => null);
        if (cancelled) return;
        if (!data || typeof data !== 'object') {
          setMetrics(null);
          setMetricsError(true);
          return;
        }
        setMetrics(data as MetricsResponse);
        setMetricsError(false);
      } catch {
        if (cancelled) return;
        setMetrics(null);
        setMetricsError(true);
      }
    };

    setMetrics(null);
    setMetricsError(false);
    void load();

    if (running) {
      timer = setInterval(() => {
        void load();
      }, 5000);
    }

    return () => {
      cancelled = true;
      if (timer) clearInterval(timer);
    };
  }, [instance.id, running]);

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
    setDeleteFiles(false);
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

  // Close the launch-params dialog when the selected instance changes.
  useEffect(() => {
    setLaunchDialogOpen(false);
  }, [instance.id]);

  // Launch-params dialog: focus on open, trap Tab, close on Escape, restore
  // focus on close, and lock background scrolling while it is open.
  useEffect(() => {
    if (!launchDialogOpen) return;
    const previouslyFocused = document.activeElement as HTMLElement | null;
    const previousOverflow = document.body.style.overflow;
    document.body.style.overflow = 'hidden';
    launchDialogRef.current?.focus();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        setLaunchDialogOpen(false);
        return;
      }
      if (event.key !== 'Tab' || !launchDialogRef.current) return;
      const focusables = launchDialogRef.current.querySelectorAll<HTMLElement>(
        'button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])',
      );
      if (focusables.length === 0) {
        event.preventDefault();
        return;
      }
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      if (event.shiftKey && document.activeElement === first) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first.focus();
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
  }, [launchDialogOpen]);

  // Delete this instance. Record-only by default; wiping the instance directory
  // must be opted into. The dialog only closes (and success is only claimed) on
  // a genuine 204 response; server errors are surfaced honestly.
  const deleteInstance = useCallback(async () => {
    if (deleteBlocked || deleting) return;
    setDeleting(true);
    setDeleteError('');
    try {
      const response = await fetch(
        `/api/instances/${encodeURIComponent(instance.id)}?delete_files=${deleteFiles ? 'true' : 'false'}`,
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
        showToast(deleteFiles ? '实例及实例目录已删除' : '实例记录已删除（磁盘文件已保留）');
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
  }, [deleteBlocked, deleteFiles, deleting, instance.id, onInstanceDeleted, showToast]);

  const bridge = metrics?.bridge ?? null;
  const telemetry = metrics?.telemetry ?? null;

  const onlineCount = typeof telemetry?.online_players === 'number' ? telemetry.online_players : 0;

  const playerNames: { key: string; name: string }[] = [];
  if (Array.isArray(telemetry?.players)) {
    telemetry.players.forEach((player, index) => {
      const name = typeof player?.name === 'string' ? player.name.trim() : '';
      if (name) playerNames.push({ key: `${player?.uuid || name}-${index}`, name });
    });
  }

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
  const bridgeConnected = bridge?.connected === true;

  const bridgeBadge = bridge?.stale
    ? { label: '数据陈旧', className: 'border-[#7a5a1a] bg-[#2e2410] text-[#e5c158]' }
    : bridge?.connected
      ? { label: '已连接', className: 'border-[#2b5924] bg-[#183014] text-[#55ff55]' }
      : { label: '未连接', className: 'border-[#252a21] bg-[#151813] text-[#8e9988]' };

  return (
    <div className="flex flex-col gap-4">
      {/* Hero card */}
      <div className="mc-panel p-4 sm:p-5">
        <div className="flex flex-col sm:flex-row sm:items-start gap-4">
          <div className="shrink-0">
            {isModpack && info?.icon_url ? (
              <img
                src={info.icon_url}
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
              {isModpack && providerSlug && (
                <span className="text-[9px] font-pixel border border-[#3b4238] bg-[#121411] px-1.5 py-0.5 text-[#8fdf76]">
                  {providerLabel(info?.provider)}
                </span>
              )}
              <span className={`text-[9px] font-pixel border px-1.5 py-0.5 ${visual.badge}`}>
                {visual.label}
              </span>
            </div>
            <div className="text-[10px] font-mono-code text-[#8e9988] mt-1">实例 ID: {instance.id}</div>
            {isModpack && info && (info.project_name || info.project_slug || info.project_id) && (
              <div className="mt-1 flex items-center gap-1.5 text-[10px] font-mono-code text-[#8e9988]">
                <Package size={11} className="text-[#80bf62] shrink-0" />
                <span className="shrink-0">整合包来源:</span>
                {projectUrl ? (
                  <a
                    href={projectUrl}
                    target="_blank"
                    rel="noreferrer"
                    className="text-[#8fdf76] hover:underline break-all"
                  >
                    {info.project_name || info.project_slug || info.project_id}
                  </a>
                ) : (
                  <span className="text-[#cdd6c6] break-all">
                    {info.project_name || info.project_slug || info.project_id}
                  </span>
                )}
                {providerSlug && <span className="text-[#7d8777]">· {providerLabel(info.provider)}</span>}
              </div>
            )}
            {isModpack && info?.summary && (
              <p className="text-[11px] font-mono-code text-[#a4ad9f] mt-2 leading-relaxed break-words">
                {info.summary}
              </p>
            )}

            <dl className="grid grid-cols-2 sm:grid-cols-4 gap-2 mt-3 text-[11px] font-mono-code">
              <div className="border border-black bg-[#171a15] px-2.5 py-2">
                <dt className="text-[9px] text-[#717d6b]">Minecraft</dt>
                <dd className="text-[#e2e8dd] font-bold">{instance.mc_version || '—'}</dd>
              </div>
              <div className="border border-black bg-[#171a15] px-2.5 py-2">
                <dt className="text-[9px] text-[#717d6b]">加载器</dt>
                <dd className="text-[#e5c158] font-bold">{loader || 'Vanilla'}</dd>
              </div>
              {javaVersion && (
                <div className="border border-black bg-[#171a15] px-2.5 py-2">
                  <dt className="text-[9px] text-[#717d6b]">Java 运行时</dt>
                  <dd className="text-[#8fdf76] font-bold">Java {javaVersion}</dd>
                </div>
              )}
              {isModpack && info?.version_name && (
                <div className="border border-black bg-[#171a15] px-2.5 py-2">
                  <dt className="text-[9px] text-[#717d6b]">整合包版本</dt>
                  <dd className="text-[#e2e8dd] font-bold truncate" title={info.version_name}>
                    {info.version_name}
                  </dd>
                </div>
              )}
            </dl>

            <div className="flex flex-wrap items-center gap-2 mt-4">
              {isModpack && info && (providerSlug === 'curseforge' || providerSlug === 'modrinth') && info.project_id && (
                <button
                  type="button"
                  onClick={() => {
                    const item = modpackItemFromInfo(info, {
                      mcVersion: instance.mc_version,
                      loader: instance.loader,
                    });
                    if (item) onOpenModpackDetail(item);
                    else showToast('该整合包缺少可用的平台信息，无法打开详情。');
                  }}
                  className="mc-btn mc-btn-gray text-[10px] py-1.5 px-3 flex items-center gap-1.5"
                >
                  <ExternalLink size={12} /> 查看整合包详情
                </button>
              )}
              {/* Update checks only make sense for a provider-linked modpack. */}
              {isModpack && (providerSlug === 'curseforge' || providerSlug === 'modrinth') && (
                <button
                  type="button"
                  onClick={() => void checkUpdate()}
                  disabled={updateState === 'loading'}
                  className="mc-btn mc-btn-gray text-[10px] py-1.5 px-3 flex items-center gap-1.5 disabled:opacity-50"
                >
                  {updateState === 'loading' ? <Loader2 size={12} className="animate-spin" /> : <RefreshCw size={12} />}
                  检查更新
                </button>
              )}

              {running ? (
                <button
                  type="button"
                  onClick={onStop}
                  className="mc-btn mc-btn-red text-[10px] py-1.5 px-3 flex items-center gap-1.5"
                >
                  <Square size={12} /> 关停
                </button>
              ) : serverState === 'CRASHED' ? (
                <button
                  type="button"
                  onClick={onStart}
                  className="mc-btn mc-btn-red text-[10px] py-1.5 px-3 flex items-center gap-1.5"
                  title="先确认崩溃进程已停止，再重新启动实例"
                >
                  <AlertCircle size={12} /> 确认崩溃并重启
                </button>
              ) : (
                <button
                  type="button"
                  onClick={onStart}
                  disabled={serverState === 'STARTING' || serverState === 'STOPPING'}
                  className="mc-btn mc-btn-green text-[10px] py-1.5 px-3 flex items-center gap-1.5 disabled:opacity-50"
                >
                  <Play size={12} /> 启动
                </button>
              )}

              {/* 启动参数（只读）：图标按钮，紧邻启动/关停按钮。 */}
              <button
                type="button"
                ref={launchButtonRef}
                onClick={() => setLaunchDialogOpen(true)}
                title="启动参数"
                aria-label="查看启动参数"
                aria-haspopup="dialog"
                className="mc-btn mc-btn-gray text-[10px] py-1.5 px-3 flex items-center gap-1.5"
              >
                <SlidersHorizontal size={12} />
              </button>

              {/* 删除实例（危险操作）：运行/过渡中的实例需先停止。置于操作行最右侧。 */}
              <div className="ml-auto flex items-center gap-2 flex-wrap">
                {deleteBlocked && (
                  <span className="text-[10px] font-mono-code text-[#e5c158] flex items-center gap-1">
                    <AlertCircle size={12} /> 需先停止实例才能删除
                  </span>
                )}
                <button
                  type="button"
                  onClick={() => {
                    setDeleteError('');
                    setDeleteFiles(false);
                    setDeleteDialogOpen(true);
                  }}
                  disabled={deleteBlocked}
                  title={deleteBlocked ? '请先停止实例后再删除' : '删除该实例'}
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
                  </div>
                </div>
              </div>
            )}
          </div>
        </div>

        {/* Update notice */}
        {updateState !== 'idle' && updateState !== 'loading' && (
          <div className="mt-4 border-2 border-black bg-[#151913] p-3 text-[11px] font-mono-code">
            {updateState === 'none' && (
              <div className="flex items-center gap-2 text-[#8fdf76]">
                <CheckCircle2 size={14} /> 已是最新版本
                {updateNotice?.current_version_name && <span className="text-[#8e9988]">（当前 {updateNotice.current_version_name}）</span>}
              </div>
            )}
            {updateState === 'available' && (
              <div className="flex items-start gap-2 text-[#e5c158]">
                <AlertCircle size={14} className="mt-0.5 shrink-0" />
                <div>
                  <div>
                    发现新版本：
                    <span className="text-[#8e9988]">{updateNotice?.current_version_name || '当前版本'}</span>
                    <span className="mx-1">→</span>
                    <span className="text-[#f0f4ea]">{updateNotice?.latest_version_name || '最新版本'}</span>
                  </div>
                  {updateNotice?.release_channel && (
                    <div className="text-[10px] text-[#8e9988] mt-0.5">发布通道：{updateNotice.release_channel}</div>
                  )}
                </div>
              </div>
            )}
            {updateState === 'not-modpack' && (
              <div className="flex items-center gap-2 text-[#8e9988]">
                <Box size={14} /> 该实例不是整合包实例，无更新信息。
              </div>
            )}
            {updateState === 'error' && (
              <div className="flex items-center gap-2 text-[#f0b0b0]">
                <AlertCircle size={14} className="text-[#ff6b6b]" /> 检查更新失败：{updateError}
              </div>
            )}
          </div>
        )}
      </div>

      {/* Runtime metrics — modded instances only, and only while running. */}
      {!isVanilla && (
        <section className="mc-panel p-4 sm:p-5">
          <div className="flex items-center justify-between gap-2 flex-wrap">
            <div className="flex items-center gap-2">
              <Activity size={14} className="text-[#8fdf76]" />
              <span className="font-pixel text-[10px] text-[#cdd6c6]">核心指标</span>
            </div>
            {running && metrics && (
              <span
                className={`text-[9px] font-pixel border px-1.5 py-0.5 flex items-center gap-1 ${bridgeBadge.className}`}
              >
                {bridge?.connected ? <Wifi size={10} /> : <WifiOff size={10} />}
                {bridgeBadge.label}
              </span>
            )}
          </div>

          {!running ? (
            <div className="mt-4 text-[11px] font-mono-code text-[#8e9988]">实例未运行，运行后显示实时指标</div>
          ) : metricsError ? (
            <div className="mt-4 flex items-center gap-2 text-[11px] font-mono-code text-[#f0b0b0]">
              <AlertCircle size={14} className="text-[#ff6b6b]" /> 指标不可用
            </div>
          ) : !metrics ? (
            <div className="mt-4 flex items-center gap-2 text-[11px] font-mono-code text-[#8e9988]">
              <Loader2 size={14} className="animate-spin" /> 正在获取运行指标…
            </div>
          ) : (
            <>
              {/* Row 1: TPS readout (left) + JVM heap progress bar (right). */}
              <div className="mt-4 grid grid-cols-1 gap-6 sm:grid-cols-2">
                <div className="min-w-0">
                  <div className="flex items-baseline gap-2">
                    <span className="text-[9px] font-pixel text-[#717d6b]">TPS</span>
                    <span className="text-xl font-bold text-[#55ff55]">{tpsText ?? '暂无'}</span>
                    {tpsValue !== null && (
                      <span className="text-[10px] font-mono-code text-[#8e9988]">{tpsHint(tpsValue)}</span>
                    )}
                  </div>
                  <div className="mt-1 text-[10px] font-mono-code text-[#a4ad9f]">
                    MSPT <span className="text-[#e2e8dd]">{msptText ?? '暂无'}</span>
                  </div>
                </div>

                <div className="min-w-0">
                  <div className="mb-1.5 flex items-center gap-2 text-[9px] font-pixel text-[#cdd6c6]">
                    <MemoryStick size={12} className="text-[#8fdf76]" /> JVM 内存（桥上报）
                  </div>
                  {heapUsedText && heapMaxText && heapPercent !== null ? (
                    <div>
                      <div className="flex items-baseline justify-between gap-2 text-[11px] font-mono-code text-[#e2e8dd]">
                        <span>
                          堆 {heapUsedText} / {heapMaxText}
                        </span>
                        <span className="text-[#8e9988]">{heapPercent.toFixed(0)}%</span>
                      </div>
                      <div className="mt-1.5 h-2 w-full border border-black bg-[#12140f]">
                        <div className="h-full bg-[#55ff55]" style={{ width: `${heapPercent}%` }} />
                      </div>
                    </div>
                  ) : (
                    <div className="text-[11px] font-mono-code text-[#8e9988]">
                      {bridgeConnected ? '暂无 JVM 数据' : '桥未连接，暂无 JVM 数据'}
                    </div>
                  )}
                </div>
              </div>

              {/* Row 2: online players together with the inline name list. */}
              <div className="mt-5">
                <div className="mb-1.5 flex items-center gap-2 text-[9px] font-pixel text-[#cdd6c6]">
                  <Users size={12} className="text-[#8fdf76]" /> 在线玩家
                  {telemetry?.players_truncated && (
                    <span className="font-mono-code text-[9px] normal-case text-[#e5c158]">（列表已截断）</span>
                  )}
                </div>
                {playerNames.length > 0 ? (
                  <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5 text-[11px] font-mono-code">
                    <span className="font-bold text-[#e5c158]">在线 {onlineCount} 人</span>
                    {playerNames.map((player) => (
                      <span key={player.key} className="text-[#e2e8dd]">
                        {player.name}
                      </span>
                    ))}
                  </div>
                ) : onlineCount > 0 ? (
                  <div className="flex flex-wrap items-center gap-2 text-[11px] font-mono-code">
                    <span className="font-bold text-[#e5c158]">在线 {onlineCount} 人</span>
                    <span className="text-[#a4ad9f]">（玩家名单暂不可用）</span>
                  </div>
                ) : (
                  <div className="text-[11px] font-mono-code italic text-[#5f6958]">暂无在线玩家</div>
                )}
              </div>

              {/* Row 3: dimension cards, only when the bridge reported any. */}
              {dimensions.length > 0 && (
                <div className="mt-5">
                  <div className="mb-2 flex items-center gap-2 text-[9px] font-pixel text-[#cdd6c6]">
                    维度
                    {telemetry?.dimensions_truncated && (
                      <span className="font-mono-code text-[9px] normal-case text-[#e5c158]">（列表已截断）</span>
                    )}
                  </div>

                  {vanillaDimensions.length > 0 && (
                    <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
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
                              <span className="font-pixel text-[10px] text-[#55ff55] break-all">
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
                      <div className="mb-2 font-pixel text-[9px] text-[#8e9988]">其他维度</div>
                      <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
                        {otherDimensions.map((dimension, index) => (
                          <div
                            key={`other-${dimension.id ?? 'dim'}-${index}`}
                            className="mc-panel-sub flex flex-col gap-2.5 p-3"
                          >
                            <div className="font-pixel text-[10px] text-[#e2e8dd] break-all">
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

      {/* Compact warning: only when the instance genuinely cannot run the bridge. */}
      {bridgeStatus?.compatible === false && (
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1 border border-[#5a4a1a] bg-[#1d1a0f] px-3 py-2 text-[11px] font-mono-code text-[#e5c158]">
          <AlertTriangle size={14} className="shrink-0 text-[#e5c158]" />
          <span className="font-bold shrink-0">桥接模组不可用</span>
          {bridgeStatus.reason && (
            <span className="text-[#a4ad9f] min-w-0 break-words">· {bridgeStatus.reason}</span>
          )}
          <span className="text-[#a4ad9f]">
            · 无法获取 TPS / 在线玩家 / JVM 内存等运行指标，控制台 Tab 补全也不可用
          </span>
        </div>
      )}

      {/* 启动参数（只读）对话框 */}
      {launchDialogOpen && (
        <div
          className="fixed inset-0 z-50 bg-black/75 flex items-start justify-center p-4 overflow-y-auto mc-scrollbar"
          onClick={() => setLaunchDialogOpen(false)}
        >
          <div
            ref={launchDialogRef}
            role="dialog"
            aria-modal="true"
            aria-labelledby="launch-params-title"
            tabIndex={-1}
            onClick={(event) => event.stopPropagation()}
            className="mc-panel w-full max-w-2xl my-6 bg-[#242823] border-4 border-black text-[#e8ece1] focus:outline-none"
          >
            <div className="bg-[#171a15] px-4 py-3 border-b-2 border-black flex items-center justify-between gap-3">
              <div className="flex items-center gap-2 min-w-0">
                <SlidersHorizontal size={16} className="shrink-0 text-[#8fdf76]" />
                <div className="min-w-0">
                  <div id="launch-params-title" className="font-pixel text-xs text-[#e5c158]">
                    启动参数
                  </div>
                  <div className="mt-0.5 text-[10px] font-mono-code text-[#8e9988]">
                    只读预览，暂不支持编辑
                  </div>
                </div>
              </div>
              <button
                type="button"
                onClick={() => setLaunchDialogOpen(false)}
                aria-label="关闭启动参数"
                className="p-1.5 text-[#97a391] hover:text-white hover:bg-[#2b3327] border border-transparent hover:border-black transition-colors"
              >
                <X size={16} />
              </button>
            </div>

            <div className="p-4 space-y-4">
              {/* Context: MC version + loader/loader-version, when available. */}
              <div className="flex flex-wrap gap-2 text-[11px] font-mono-code">
                <div className="border border-black bg-[#171a15] px-2.5 py-2">
                  <div className="text-[9px] text-[#717d6b]">实例</div>
                  <div className="font-bold text-[#e2e8dd] break-all">{instance.name}</div>
                </div>
                <div className="border border-black bg-[#171a15] px-2.5 py-2">
                  <div className="text-[9px] text-[#717d6b]">Minecraft</div>
                  <div className="font-bold text-[#e2e8dd]">{instance.mc_version || '—'}</div>
                </div>
                <div className="border border-black bg-[#171a15] px-2.5 py-2">
                  <div className="text-[9px] text-[#717d6b]">加载器</div>
                  <div className="font-bold text-[#e5c158]">{loader || 'Vanilla'}</div>
                </div>
              </div>

              {!launchSpec && !jvmOptions ? (
                <div className="border-2 border-black bg-[#1b1e19] px-3 py-4 text-[11px] font-mono-code text-[#8e9988] flex items-center gap-2">
                  <AlertCircle size={14} className="text-[#e5c158]" /> 暂无启动参数数据
                </div>
              ) : (
                <>
                  {launchSpec && (
                    <>
                      {(launchSpec.working_dir || launchSpec.java_path) && (
                        <div className="grid grid-cols-1 gap-2 text-[11px] font-mono-code sm:grid-cols-2">
                          {launchSpec.working_dir && (
                            <div className="border-2 border-black bg-[#1b1e19] px-2.5 py-2">
                              <div className="text-[9px] text-[#717d6b]">工作目录</div>
                              <div className="text-[#e2e8dd] break-all">{launchSpec.working_dir}</div>
                            </div>
                          )}
                          {launchSpec.java_path && (
                            <div className="border-2 border-black bg-[#1b1e19] px-2.5 py-2">
                              <div className="text-[9px] text-[#717d6b]">Java 路径</div>
                              <div className="text-[#e2e8dd] break-all">{launchSpec.java_path}</div>
                            </div>
                          )}
                        </div>
                      )}

                      <div>
                        <div className="mb-1.5 text-[9px] font-pixel text-[#cdd6c6]">
                          JVM 参数
                          {Array.isArray(launchSpec.jvm_args) && launchSpec.jvm_args.length > 0
                            ? `（${launchSpec.jvm_args.length} 项）`
                            : ''}
                        </div>
                        {Array.isArray(launchSpec.jvm_args) && launchSpec.jvm_args.length > 0 ? (
                          <pre className="max-h-64 overflow-auto mc-scrollbar border-2 border-black bg-[#121411] px-3 py-2 text-[11px] font-mono-code leading-relaxed text-[#8fdf76] whitespace-pre-wrap break-all">
                            {launchSpec.jvm_args.join('\n')}
                          </pre>
                        ) : (
                          <div className="text-[11px] font-mono-code text-[#8e9988]">无</div>
                        )}
                      </div>

                      {launchSpec.env && Object.keys(launchSpec.env).length > 0 && (
                        <div>
                          <div className="mb-1.5 text-[9px] font-pixel text-[#cdd6c6]">环境变量</div>
                          <div className="max-h-40 overflow-auto mc-scrollbar border-2 border-black bg-[#121411] px-3 py-2 space-y-1 text-[11px] font-mono-code">
                            {Object.entries(launchSpec.env).map(([key, value]) => (
                              <div key={key} className="break-all">
                                <span className="text-[#8e9988]">{key}</span>
                                <span className="text-[#717d6b]"> = </span>
                                <span className="text-[#e2e8dd]">{value}</span>
                              </div>
                            ))}
                          </div>
                        </div>
                      )}
                    </>
                  )}

                  {jvmOptions && (
                    <div className="space-y-3">
                      <div className="text-[9px] font-pixel text-[#cdd6c6]">结构化 JVM 配置</div>
                      <div className="grid grid-cols-1 gap-2 text-[11px] font-mono-code sm:grid-cols-2">
                        {jvmOptions.java_path && (
                          <div className="border-2 border-black bg-[#1b1e19] px-2.5 py-2">
                            <div className="text-[9px] text-[#717d6b]">Java 路径</div>
                            <div className="text-[#e2e8dd] break-all">{jvmOptions.java_path}</div>
                          </div>
                        )}
                        {jvmOptions.xms && (
                          <div className="border-2 border-black bg-[#1b1e19] px-2.5 py-2">
                            <div className="text-[9px] text-[#717d6b]">初始堆 (-Xms)</div>
                            <div className="text-[#e2e8dd]">{jvmOptions.xms}</div>
                          </div>
                        )}
                        {jvmOptions.xmx && (
                          <div className="border-2 border-black bg-[#1b1e19] px-2.5 py-2">
                            <div className="text-[9px] text-[#717d6b]">最大堆 (-Xmx)</div>
                            <div className="text-[#e2e8dd]">{jvmOptions.xmx}</div>
                          </div>
                        )}
                      </div>
                      {Array.isArray(jvmOptions.custom_flags) && jvmOptions.custom_flags.length > 0 && (
                        <div>
                          <div className="mb-1.5 text-[9px] font-pixel text-[#cdd6c6]">自定义 JVM Flags</div>
                          <pre className="max-h-40 overflow-auto mc-scrollbar border-2 border-black bg-[#121411] px-3 py-2 text-[11px] font-mono-code text-[#8fdf76] whitespace-pre-wrap break-all">
                            {jvmOptions.custom_flags.join('\n')}
                          </pre>
                        </div>
                      )}
                      {Array.isArray(jvmOptions.game_args) && jvmOptions.game_args.length > 0 && (
                        <div>
                          <div className="mb-1.5 text-[9px] font-pixel text-[#cdd6c6]">游戏参数</div>
                          <pre className="max-h-40 overflow-auto mc-scrollbar border-2 border-black bg-[#121411] px-3 py-2 text-[11px] font-mono-code text-[#8fdf76] whitespace-pre-wrap break-all">
                            {jvmOptions.game_args.join('\n')}
                          </pre>
                        </div>
                      )}
                    </div>
                  )}
                </>
              )}
            </div>
          </div>
        </div>
      )}

      {/* 删除实例确认对话框 */}
      {deleteDialogOpen && (
        <div
          className="fixed inset-0 z-50 bg-black/75 flex items-center justify-center p-4"
          onClick={() => {
            if (!deleting) setDeleteDialogOpen(false);
          }}
        >
          <div
            role="dialog"
            aria-modal="true"
            aria-labelledby="delete-instance-title"
            onClick={(event) => event.stopPropagation()}
            className="mc-panel w-full max-w-md bg-[#242823] border-4 border-black text-[#e8ece1]"
          >
            <div className="bg-[#171a15] px-4 py-3 border-b-2 border-black flex items-center gap-2">
              <AlertTriangle size={16} className="shrink-0 text-[#ff6b6b]" />
              <div id="delete-instance-title" className="font-pixel text-xs text-[#ff6b6b]">
                删除实例
              </div>
            </div>

            <div className="p-4 space-y-3">
              <p className="text-xs font-mono-code text-[#b8c2b3] leading-relaxed">
                即将删除实例{' '}
                <span className="font-bold text-[#e5c158]">{instance.name}</span>
                <span className="text-[#8e9988]">（ID: {instance.id}）</span>。
                <span className="font-bold text-[#ff6b6b]">此操作不可撤销。</span>
              </p>

              <label className="flex items-start gap-2 text-[11px] font-mono-code text-[#e2e8dd] cursor-pointer">
                <input
                  type="checkbox"
                  checked={deleteFiles}
                  disabled={deleting}
                  onChange={(event) => setDeleteFiles(event.target.checked)}
                  className="mt-0.5 accent-[#ff6b6b]"
                />
                <span>同时删除实例目录及所有文件（世界数据、配置、日志）</span>
              </label>

              {!deleteFiles && (
                <p className="text-[10px] font-mono-code text-[#8e9988] leading-relaxed">
                  默认仅删除实例记录，磁盘上的实例目录、世界数据与日志会被保留。
                </p>
              )}

              {deleteError && (
                <div className="border-2 border-[#5c1f1f] bg-[#2a1212] px-3 py-2 text-[11px] font-mono-code text-[#ffb0b0] flex items-start gap-2">
                  <AlertCircle size={14} className="mt-0.5 shrink-0 text-[#ff6b6b]" />
                  <span>{deleteError}</span>
                </div>
              )}
            </div>

            <div className="flex justify-end gap-2 px-4 py-3 border-t-2 border-black bg-[#1b1e19]">
              <button
                type="button"
                onClick={() => setDeleteDialogOpen(false)}
                disabled={deleting}
                className="mc-btn mc-btn-gray py-2 px-4 text-xs disabled:opacity-50"
              >
                取消
              </button>
              <button
                type="button"
                onClick={() => void deleteInstance()}
                disabled={deleting}
                className="mc-btn mc-btn-red py-2 px-4 text-xs flex items-center gap-1.5 disabled:opacity-50"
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
