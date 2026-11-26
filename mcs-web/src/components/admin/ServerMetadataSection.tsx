import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertTriangle,
  CheckCircle2,
  Clock,
  ExternalLink,
  Layers,
  Loader2,
  RefreshCw,
  Search,
  Settings,
  ShieldAlert,
  SlidersHorizontal,
  StopCircle,
} from 'lucide-react';
import type { TaskRecord } from '../tasks/taskTypes';
import { normalizePhase } from '../tasks/taskStatus';
import {
  fetchServerLoaderVersions,
  fetchServerMcVersions,
  type ServerLoaderItem,
  type ServerLoadersPage,
  type ServerMcItem,
} from '../../data/remote-versions';
import {
  MIN_SUPPORTED_MC_VERSION,
  isReleaseMcVersion,
  isSupportedMcVersion,
} from '../../utils/mc-version-policy';

interface GenerationInfo {
  id: number;
  prism_sha?: string | null;
  mojang_fingerprint?: string | null;
  fabric_loader_fingerprint?: string | null;
  fabric_installer_fingerprint?: string | null;
  parser_version: string;
  status: string;
  published_at?: number | null;
  created_at: number;
}

interface SourceState {
  source_name: string;
  etag?: string | null;
  commit_sha?: string | null;
  fingerprint?: string | null;
  last_checked_at?: number | null;
  last_succeeded_at?: number | null;
  retry_after_at?: number | null;
  last_error?: string | null;
}

interface SyncRun {
  run_id: string;
  status: string;
  stage: string;
  trigger: string;
  started_at: number;
  finished_at?: number | null;
  bytes_read: number;
  entries_read: number;
  supplemental_fetched: number;
  prism_not_modified: boolean;
  published_generation_id?: number | null;
  error?: string | null;
}

interface ComponentCount {
  component_uid: string;
  total: number;
  with_release_time: number;
}

interface MetadataStatusResponse {
  active_generation: GenerationInfo | null;
  sources: SourceState[];
  latest_run: SyncRun | null;
  active_run: SyncRun | null;
  active_task_id: string | null;
  component_counts: ComponentCount[];
  mc_detail_stats: { total: number; ok: number; no_server: number; pending: number; fetch_failed: number };
  provider_answer_stats: { total: number; listed: number; empty_or_unsupported: number; fetch_failed: number };
  feature_flags: {
    sync_enabled: boolean;
    use_local_catalog: boolean;
    use_manifest_installer: boolean;
    sync_interval_secs: number;
  };
  recent_tasks?: TaskRecord[];
}

const SOURCE_LABELS: Record<string, string> = {
  prism: 'Prism meta-launcher',
  mojang: 'Mojang 版本总清单',
  fabric_loader: 'Fabric Loader 清单',
  fabric_installer: 'Fabric Installer 清单',
};

const COMPONENT_LABELS: Record<string, string> = {
  'net.minecraft': 'Minecraft',
  'net.minecraftforge': 'Forge',
  'net.neoforged': 'NeoForge',
  'net.fabricmc.fabric-loader': 'Fabric Loader',
  'net.fabricmc.intermediary': 'Fabric Intermediary',
  'net.fabricmc.fabric-installer': 'Fabric Installer',
};

const STATUS_BADGE: Record<string, { label: string; cls: string }> = {
  succeeded: { label: '已完成', cls: 'mc-pill-success' },
  running: { label: '同步中', cls: 'mc-pill-running' },
  cancelling: { label: '正在取消', cls: 'mc-pill-warning' },
  cancelled: { label: '已取消', cls: 'mc-pill-warning' },
  failed: { label: '失败', cls: 'mc-pill-danger' },
  interrupted: { label: '已中断', cls: 'mc-pill-danger' },
};

function formatUnixSecs(secs?: number | null): string {
  if (!secs || !Number.isFinite(secs)) return '—';
  return new Date(secs * 1000).toLocaleString('zh-CN', { hour12: false });
}

function formatDuration(secs: number): string {
  if (secs >= 3600 && secs % 3600 === 0) return `${secs / 3600} 小时`;
  if (secs >= 60 && secs % 60 === 0) return `${secs / 60} 分钟`;
  return `${secs} 秒`;
}

function shortHash(value?: string | null): string {
  if (!value) return '—';
  return value.length > 14 ? `${value.slice(0, 12)}…` : value;
}

function channelBadge(channel: string, nonstandard: boolean): { label: string; cls: string } {
  if (channel === 'release' && !nonstandard) {
    return { label: '正式版', cls: 'bg-[#1a2b16] text-[#8fdf76] border-[#356329]' };
  }
  if (channel === 'preview') {
    return { label: nonstandard ? '预览·非标' : '预览版', cls: 'bg-[#2a2312] text-[#e5c158] border-[#6b5620]' };
  }
  return {
    label: nonstandard ? '非标准' : '类型未知',
    cls: 'bg-[#232620] text-[#b4bdb0] border-[#3e463a]',
  };
}

interface ServerMetadataSectionProps {
  tasks?: readonly TaskRecord[];
  onOpenConfig?: (filter?: string) => void;
  onOpenFoundationCache?: () => void;
}

export function ServerMetadataSection({
  tasks = [],
  onOpenConfig,
}: ServerMetadataSectionProps) {
  const [status, setStatus] = useState<MetadataStatusResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [triggering, setTriggering] = useState(false);
  const [cancelling, setCancelling] = useState(false);

  // Interactive local catalog inspector state
  const [inspectorReleaseOnly, setInspectorReleaseOnly] = useState(true);
  const [inspectorShowHistorical, setInspectorShowHistorical] = useState(false);
  const [mcList, setMcList] = useState<ServerMcItem[]>([]);
  const [mcHistoricalCount, setMcHistoricalCount] = useState<number | null>(null);
  const [mcLoading, setMcLoading] = useState(false);
  const [mcError, setMcError] = useState('');
  const [selectedMc, setSelectedMc] = useState('');
  const [selectedLoader, setSelectedLoader] = useState<'all' | 'forge' | 'neoforge' | 'fabric'>('all');
  const [loaderPage, setLoaderPage] = useState<ServerLoadersPage | null>(null);
  const [loaderLoading, setLoaderLoading] = useState(false);
  const [loaderError, setLoaderError] = useState('');
  const [versionFilter, setVersionFilter] = useState('');

  const statusAbort = useRef<AbortController | null>(null);
  const mcAbort = useRef<AbortController | null>(null);
  const loaderAbort = useRef<AbortController | null>(null);

  const liveSyncTask = useMemo(
    () => tasks.find((t) => t.kind === 'server_metadata_sync' && normalizePhase(t.status) === 'running'),
    [tasks],
  );
  const latestSyncTask = useMemo(
    () => tasks.find((t) => t.kind === 'server_metadata_sync'),
    [tasks],
  );

  const loadStatus = useCallback(async () => {
    statusAbort.current?.abort();
    const ctrl = new AbortController();
    statusAbort.current = ctrl;
    setLoading(true);
    setError('');
    try {
      const res = await fetch('/api/system/server-metadata/status', {
        credentials: 'include',
        cache: 'no-store',
        signal: ctrl.signal,
      });
      if (!res.ok) {
        const body = await res.json().catch(() => null);
        throw new Error(body?.message || `HTTP ${res.status}`);
      }
      const data: MetadataStatusResponse = await res.json();
      if (!ctrl.signal.aborted) setStatus(data);
    } catch (e) {
      if (!ctrl.signal.aborted) setError((e as Error).message || '读取元数据状态失败');
    } finally {
      if (!ctrl.signal.aborted) setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadStatus();
    return () => statusAbort.current?.abort();
  }, [loadStatus]);

  // Refresh status automatically when a live metadata sync finishes in the task stream.
  const prevTaskStatusRef = useRef<string | undefined>(undefined);
  useEffect(() => {
    const cur = latestSyncTask ? `${latestSyncTask.id}:${latestSyncTask.status}` : undefined;
    if (prevTaskStatusRef.current && prevTaskStatusRef.current !== cur) {
      const phase = latestSyncTask ? normalizePhase(latestSyncTask.status) : 'unknown';
      if (phase === 'succeeded' || phase === 'failed' || phase === 'cancelled') {
        void loadStatus();
      }
    }
    prevTaskStatusRef.current = cur;
  }, [latestSyncTask, loadStatus]);

  // Poll status every 2.5s while a sync is running and no task stream update is attached.
  useEffect(() => {
    const running = Boolean(status?.active_run || liveSyncTask);
    if (!running) return;
    const timer = window.setInterval(() => {
      void loadStatus();
    }, 2500);
    return () => window.clearInterval(timer);
  }, [status?.active_run, liveSyncTask, loadStatus]);

  const activeGenId = status?.active_generation?.id ?? null;

  // Load Minecraft versions for the inspector whenever catalog generation or filter toggles change.
  useEffect(() => {
    if (!activeGenId) {
      setMcList([]);
      setMcHistoricalCount(null);
      setSelectedMc('');
      return;
    }
    mcAbort.current?.abort();
    const ctrl = new AbortController();
    mcAbort.current = ctrl;
    setMcLoading(true);
    setMcError('');
    fetchServerMcVersions({
      releaseOnly: inspectorReleaseOnly,
      includeHistorical: inspectorShowHistorical,
      limit: 100,
      signal: ctrl.signal,
    })
      .then((page) => {
        if (ctrl.signal.aborted) return;
        const isHist = (item: ServerMcItem) =>
          typeof item.supported === 'boolean'
            ? !item.supported
            : item.support_tier === 'historical_unsupported'
              ? true
              : isReleaseMcVersion(item.version) && !isSupportedMcVersion(item.version);
        const filtered = inspectorShowHistorical
          ? page.items
          : page.items.filter((item) => !isHist(item));
        const clientHidden = page.items.length - filtered.length;
        setMcList(filtered);
        setMcHistoricalCount(
          typeof page.historical_count === 'number'
            ? Math.max(page.historical_count, clientHidden)
            : clientHidden > 0
              ? clientHidden
              : null,
        );
        setSelectedMc((prev) =>
          prev && filtered.some((i) => i.version === prev) ? prev : filtered[0]?.version ?? '',
        );
      })
      .catch((e) => {
        if (!ctrl.signal.aborted) {
          setMcList([]);
          setMcError((e as Error).message || '读取本地 MC 版本目录失败');
        }
      })
      .finally(() => {
        if (!ctrl.signal.aborted) setMcLoading(false);
      });
    return () => ctrl.abort();
  }, [activeGenId, inspectorReleaseOnly, inspectorShowHistorical]);

  // Load Loader candidates for selected MC in the inspector.
  useEffect(() => {
    if (!selectedMc) {
      setLoaderPage(null);
      setLoaderError('');
      return;
    }
    loaderAbort.current?.abort();
    const ctrl = new AbortController();
    loaderAbort.current = ctrl;
    setLoaderLoading(true);
    setLoaderError('');
    fetchServerLoaderVersions({
      mc: selectedMc,
      loader: selectedLoader === 'all' ? undefined : selectedLoader,
      releaseOnly: inspectorReleaseOnly,
      limit: 100,
      signal: ctrl.signal,
    })
      .then((page) => {
        if (!ctrl.signal.aborted) setLoaderPage(page);
      })
      .catch((e) => {
        if (!ctrl.signal.aborted) {
          setLoaderPage(null);
          setLoaderError((e as Error).message || '读取 Loader 候选失败');
        }
      })
      .finally(() => {
        if (!ctrl.signal.aborted) setLoaderLoading(false);
      });
    return () => ctrl.abort();
  }, [selectedMc, selectedLoader, inspectorReleaseOnly, activeGenId]);

  async function triggerSync() {
    if (triggering) return;
    setTriggering(true);
    setError('');
    setNotice('');
    try {
      const res = await fetch('/api/system/server-metadata/sync', {
        method: 'POST',
        credentials: 'include',
        headers: {
          Origin: window.location.origin,
          'X-MCS-Request': '1',
        },
      });
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        throw new Error(body?.message || `触发同步失败（HTTP ${res.status}）`);
      }
      setNotice(
        body?.joined
          ? `已复用正在进行的同步任务（${body.task_id}）。`
          : `已启动服务端版本元数据同步任务（${body?.task_id ?? ''}），可在右上角任务抽屉查看实时日志。`,
      );
      await loadStatus();
    } catch (e) {
      setError((e as Error).message || '触发同步失败');
    } finally {
      setTriggering(false);
    }
  }

  async function cancelSync() {
    const taskId = status?.active_task_id || liveSyncTask?.id;
    if (!taskId || cancelling) return;
    setCancelling(true);
    setError('');
    setNotice('');
    try {
      const res = await fetch(`/api/system/server-metadata/sync/${encodeURIComponent(taskId)}/cancel`, {
        method: 'POST',
        credentials: 'include',
        headers: {
          Origin: window.location.origin,
          'X-MCS-Request': '1',
        },
      });
      const body = await res.json().catch(() => null);
      if (res.status === 409) {
        setNotice(body?.message || '目录已提交或同步已结束，无需取消。');
      } else if (!res.ok) {
        throw new Error(body?.message || `取消失败（HTTP ${res.status}）`);
      } else {
        setNotice('已发送取消同步请求（将在提交新目录前中止）。');
      }
      await loadStatus();
    } catch (e) {
      setError((e as Error).message || '取消同步失败');
    } finally {
      setCancelling(false);
    }
  }

  const activeTaskId = status?.active_task_id || liveSyncTask?.id || null;
  const isSyncing = Boolean(status?.active_run || liveSyncTask);
  const filteredLoaders = useMemo<ServerLoaderItem[]>(() => {
    const items = loaderPage?.items ?? [];
    const q = versionFilter.trim().toLowerCase();
    if (!q) return items;
    return items.filter(
      (it) =>
        it.version.toLowerCase().includes(q) ||
        it.loader.toLowerCase().includes(q) ||
        it.reason.toLowerCase().includes(q),
    );
  }, [loaderPage, versionFilter]);

  const latestRun = status?.latest_run;
  const latestBadge = latestRun ? STATUS_BADGE[latestRun.status] : null;
  const flags = status?.feature_flags;

  return (
    <section
      data-testid="server-metadata-panel"
      aria-labelledby="server-metadata-title"
      className="flex flex-col bg-[#242823] text-[#e8ece1] min-h-full"
    >
      {/* Header */}
      <div className="mc-section-header px-4 py-3 flex-wrap gap-3">
        <div className="flex items-start gap-2.5 min-w-0">
          <Layers size={18} className="shrink-0 text-[#e5c158] mt-0.5" />
          <div className="min-w-0">
            <h2 id="server-metadata-title" className="ui-panel-title">
              服务端版本元数据
            </h2>
            <p className="mt-0.5 text-xs font-mono-code text-[#8e9988]">
              维护本地版本目录同步与上游数据源状态。
            </p>
          </div>
        </div>
        <div className="flex flex-wrap items-center gap-2 ml-auto">
          {onOpenConfig && (
            <button
              type="button"
              onClick={() => onOpenConfig('server_metadata')}
              className="mc-btn mc-btn-gray ui-btn ui-btn-sm flex items-center gap-1"
            >
              <Settings size={12} /> 配置开关与源
            </button>
          )}
          <button
            type="button"
            onClick={() => void loadStatus()}
            disabled={loading}
            title={loading ? '正在刷新状态…' : '刷新元数据目录状态'}
            className="mc-btn mc-btn-gray ui-btn ui-btn-sm flex items-center gap-1"
          >
            <RefreshCw size={12} className={loading ? 'animate-spin' : ''} /> 刷新状态
          </button>
          {isSyncing && activeTaskId && (
            <button
              type="button"
              onClick={() => void cancelSync()}
              disabled={cancelling}
              title={cancelling ? '正在取消同步…' : '取消当前同步任务'}
              className="mc-btn mc-btn-red ui-btn ui-btn-sm flex items-center gap-1"
            >
              {cancelling ? <Loader2 size={12} className="animate-spin" /> : <StopCircle size={12} />}
              取消同步
            </button>
          )}
          <button
            type="button"
            onClick={() => void triggerSync()}
            disabled={triggering || isSyncing || (flags ? !flags.sync_enabled : false)}
            title={
              flags && !flags.sync_enabled
                ? '自动同步已在系统配置中关闭，请先开启后再同步'
                : isSyncing
                  ? '同步任务正在运行中'
                  : triggering
                    ? '正在提交同步请求…'
                    : '立即从上游拉取最新服务端版本元数据'
            }
            className="mc-btn mc-btn-cyan ui-btn ui-btn-sm flex items-center gap-1 disabled:opacity-50"
          >
            {triggering || isSyncing ? (
              <Loader2 size={12} className="animate-spin" />
            ) : (
              <RefreshCw size={12} />
            )}
            {isSyncing ? '同步进行中…' : '立即同步'}
          </button>
        </div>
      </div>

      <div className="p-4 space-y-4">
        {notice && (
          <div
            role="status"
            className="border-2 border-black bg-[#142614] px-3 py-2 flex items-center gap-2 text-xs font-mono-code text-[#7be068]"
          >
            <CheckCircle2 size={14} className="shrink-0 text-[#7be068]" />
            <span>{notice}</span>
          </div>
        )}
        {error && (
          <div
            role="alert"
            className="border-2 border-[#6b2828] bg-[#2a1414] px-3 py-2 flex items-center gap-2 text-xs font-mono-code text-[#ff7373]"
          >
            <AlertTriangle size={14} className="shrink-0 text-[#ff7373]" />
            <span>{error}</span>
          </div>
        )}

        {/* Active sync progress banner */}
        {liveSyncTask && (
          <div className="border-2 border-[#245c73] bg-[#0f232b] p-3 space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-2 text-xs font-mono-code">
              <span className="flex items-center gap-2 text-[#5fd4f0] font-semibold">
                <Loader2 size={14} className="animate-spin" />
                正在同步服务端版本元数据 · 阶段：{liveSyncTask.stage || 'running'}
              </span>
              <span className="text-[#a4ad9f]">
                {typeof liveSyncTask.progress === 'number' ? `${Math.round(liveSyncTask.progress)}%` : '进行中'}
              </span>
            </div>
            <div className="mc-progress-bar">
              <div
                className="mc-progress-fill-running"
                style={{ width: `${Math.max(5, Math.min(100, Math.round(liveSyncTask.progress ?? 15)))}%` }}
              />
            </div>
            {liveSyncTask.logs && liveSyncTask.logs.length > 0 && (
              <div className="text-xs font-mono-code text-[#b8c4b2] truncate">
                {liveSyncTask.logs[liveSyncTask.logs.length - 1]?.message}
              </div>
            )}
          </div>
        )}

        {/* KPI Cards */}
        {loading && !status ? (
          <div className="flex items-center justify-center gap-2 py-12 text-xs font-mono-code text-[#a4ad9f]">
            <Loader2 size={15} className="animate-spin" /> 正在读取服务端元数据目录状态…
          </div>
        ) : (
          status && (
            <>
              <div className="grid grid-cols-1 sm:grid-cols-2 xl:grid-cols-4 gap-3">
                {/* Generation Card */}
                <div className="border-2 border-black bg-[#1b1f19] p-3 space-y-1.5">
                  <div className="text-[11px] font-mono-code text-[#8e9988] uppercase">当前活跃目录</div>
                  <div className="text-lg font-bold font-mono-code text-[#7be068]">
                    {status.active_generation ? `Generation #${status.active_generation.id}` : '尚未同步'}
                  </div>
                  <div className="text-xs font-mono-code text-[#a4ad9f] space-y-0.5">
                    <div>发布：{formatUnixSecs(status.active_generation?.published_at)}</div>
                    <div>Prism SHA：{shortHash(status.active_generation?.prism_sha)}</div>
                  </div>
                </div>

                {/* Latest Run Card */}
                <div className="border-2 border-black bg-[#1b1f19] p-3 space-y-1.5">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-[11px] font-mono-code text-[#8e9988] uppercase">最近同步记录</span>
                    {latestBadge && (
                      <span className={`px-1.5 py-0.5 border text-[11px] font-mono-code ${latestBadge.cls}`}>
                        {latestBadge.label}
                      </span>
                    )}
                  </div>
                  <div className="text-sm font-semibold font-mono-code text-[#e8ece1]">
                    {latestRun
                      ? latestRun.prism_not_modified && latestRun.status === 'succeeded'
                        ? '上游无变更（304 核对）'
                        : latestRun.published_generation_id
                          ? `已发布 Generation #${latestRun.published_generation_id}`
                          : latestRun.stage
                      : '暂无同步记录'}
                  </div>
                  <div className="text-xs font-mono-code text-[#a4ad9f] space-y-0.5">
                    <div>时间：{formatUnixSecs(latestRun?.finished_at ?? latestRun?.started_at)}</div>
                    <div>
                      触发：{latestRun?.trigger ?? '—'} · 补查：{latestRun?.supplemental_fetched ?? 0} 次
                    </div>
                  </div>
                </div>

                {/* Feature Flags Card */}
                <div className="border-2 border-black bg-[#1b1f19] p-3 space-y-2">
                  <div className="flex items-center justify-between text-[11px] font-mono-code text-[#8e9988] uppercase">
                    <span>灰度开关与周期</span>
                    <Clock size={12} />
                  </div>
                  <div className="flex flex-wrap gap-1.5 text-[11px] font-mono-code">
                    <span
                      className={`px-1.5 py-0.5 border ${
                        flags?.sync_enabled
                          ? 'bg-[#1a2b16] text-[#8fdf76] border-[#356329]'
                          : 'bg-[#2a1717] text-[#ff8585] border-[#6b2b2b]'
                      }`}
                    >
                      自动同步：{flags?.sync_enabled ? '开' : '关'}
                    </span>
                    <span
                      className={`px-1.5 py-0.5 border ${
                        flags?.use_local_catalog
                          ? 'bg-[#1a2b16] text-[#8fdf76] border-[#356329]'
                          : 'bg-[#2a2312] text-[#e5c158] border-[#6b5620]'
                      }`}
                    >
                      本地目录：{flags?.use_local_catalog ? '开' : '关'}
                    </span>
                    <span
                      className={`px-1.5 py-0.5 border ${
                        flags?.use_manifest_installer
                          ? 'bg-[#1a2b16] text-[#8fdf76] border-[#356329]'
                          : 'bg-[#2a2312] text-[#e5c158] border-[#6b5620]'
                      }`}
                    >
                      清单安装：{flags?.use_manifest_installer ? '开' : '关'}
                    </span>
                  </div>
                  <div className="text-xs font-mono-code text-[#a4ad9f]">
                    巡检间隔：{flags ? formatDuration(flags.sync_interval_secs) : '—'}（含随机抖动）
                  </div>
                </div>

                {/* Coverage Card */}
                <div className="border-2 border-black bg-[#1b1f19] p-3 space-y-1.5">
                  <div className="text-[11px] font-mono-code text-[#8e9988] uppercase">目录覆盖与按需缓存</div>
                  <div className="text-sm font-mono-code text-[#e8ece1]">
                    Mojang 详情：<span className="text-[#7be068]">{status.mc_detail_stats.ok}</span> /{' '}
                    {status.mc_detail_stats.total}
                    {status.mc_detail_stats.pending > 0 && (
                      <span className="text-[#a4ad9f]">（待按需 {status.mc_detail_stats.pending}）</span>
                    )}
                  </div>
                  <div className="text-xs font-mono-code text-[#a4ad9f] space-y-0.5">
                    <div>
                      Fabric 按需答复：{status.provider_answer_stats.total} 条（已列{' '}
                      {status.provider_answer_stats.listed}）
                    </div>
                    <div>
                      组件总数：
                      {status.component_counts.reduce((sum, c) => sum + c.total, 0).toLocaleString('zh-CN')} 条记录
                    </div>
                  </div>
                </div>
              </div>

              {/* Component Inventory + Upstream Health Grid */}
              <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
                {/* Upstream Health Table */}
                <div className="border-2 border-black bg-[#1b1f19]">
                  <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black flex items-center justify-between">
                    <span className="font-semibold text-[13px] text-[#f0f4ea]">上游数据源状态</span>
                  </div>
                  {status.sources.length === 0 ? (
                    <div className="p-4 text-xs font-mono-code text-[#8e9988]">
                      尚未执行过同步，点击右上角「立即同步」即可拉取官方元数据目录。
                    </div>
                  ) : (
                    <div className="overflow-x-auto">
                      <table className="w-full text-left text-xs font-mono-code">
                        <thead className="bg-[#14170f] text-[#a4ad9f] border-b border-[#2a3124]">
                          <tr>
                            <th className="px-3 py-2">来源</th>
                            <th className="px-3 py-2">提交 / 指纹</th>
                            <th className="px-3 py-2">最近成功</th>
                            <th className="px-3 py-2">状态</th>
                          </tr>
                        </thead>
                        <tbody className="divide-y divide-[#2a3124]">
                          {status.sources.map((src) => (
                            <tr key={src.source_name}>
                              <td className="px-3 py-2 text-[#e8ece1]">
                                {SOURCE_LABELS[src.source_name] ?? src.source_name}
                              </td>
                              <td className="px-3 py-2 text-[#a4ad9f]" title={src.commit_sha || src.fingerprint || ''}>
                                {shortHash(src.commit_sha || src.fingerprint)}
                              </td>
                              <td className="px-3 py-2 text-[#a4ad9f]">{formatUnixSecs(src.last_succeeded_at)}</td>
                              <td className="px-3 py-2">
                                {src.last_error ? (
                                  <span className="text-[#ff8585] break-words" title={src.last_error}>
                                    异常：{src.last_error.slice(0, 40)}
                                  </span>
                                ) : (
                                  <span className="text-[#8fdf76]">正常</span>
                                )}
                              </td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    </div>
                  )}
                </div>

                {/* Component Breakdown */}
                <div className="border-2 border-black bg-[#1b1f19]">
                  <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black flex items-center justify-between">
                    <span className="font-semibold text-[13px] text-[#f0f4ea]">目录组件统计</span>
                    <span className="text-xs font-mono-code text-[#717d6b]">
                      {status.active_generation ? `Generation #${status.active_generation.id}` : '未就绪'}
                    </span>
                  </div>
                  {status.component_counts.length === 0 ? (
                    <div className="p-4 text-xs font-mono-code text-[#8e9988]">暂无组件统计。</div>
                  ) : (
                    <div className="overflow-x-auto">
                      <table className="w-full text-left text-xs font-mono-code">
                        <thead className="bg-[#14170f] text-[#a4ad9f] border-b border-[#2a3124]">
                          <tr>
                            <th className="px-3 py-2">组件</th>
                            <th className="px-3 py-2">UID</th>
                            <th className="px-3 py-2 text-right">总版本数</th>
                            <th className="px-3 py-2 text-right">含发布时间</th>
                          </tr>
                        </thead>
                        <tbody className="divide-y divide-[#2a3124]">
                          {status.component_counts.map((c) => (
                            <tr key={c.component_uid}>
                              <td className="px-3 py-2 text-[#e8ece1]">
                                {COMPONENT_LABELS[c.component_uid] ?? c.component_uid}
                              </td>
                              <td className="px-3 py-2 text-[#8e9988]">{c.component_uid}</td>
                              <td className="px-3 py-2 text-right text-[#e8ece1] tabular-nums">
                                {c.total.toLocaleString('zh-CN')}
                              </td>
                              <td className="px-3 py-2 text-right text-[#c7cec2]">
                                {c.with_release_time.toLocaleString('zh-CN')}
                              </td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    </div>
                  )}
                </div>
              </div>

              {/* Local Catalog Read-Only Diagnostic Inspector */}
              <div className="border-2 border-black bg-[#1b1f19]">
                <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black flex flex-wrap items-center justify-between gap-2">
                  <div className="flex items-center gap-2">
                    <SlidersHorizontal size={14} className="text-[#e5c158]" />
                    <span className="font-semibold text-[13px] text-[#f0f4ea]">
                      本地目录排障检视器（只读）
                    </span>
                    <span className="text-xs font-mono-code text-[#8e9988]">
                      实时验证正式版规则、MC 精确依赖与 Fabric 120 小时截止计算
                    </span>
                  </div>
                  <div className="flex flex-wrap items-center gap-3">
                    <label className="flex items-center gap-1.5 text-xs font-mono-code text-[#d4dcd0] cursor-pointer select-none">
                      <input
                        type="checkbox"
                        checked={inspectorReleaseOnly}
                        onChange={(e) => setInspectorReleaseOnly(e.target.checked)}
                        className="accent-[#38a8c9]"
                      />
                      只显示正式版（后端筛选）
                    </label>
                    <label
                      className="flex items-center gap-1.5 text-xs font-mono-code text-[#d4dcd0] cursor-pointer select-none"
                      title={`默认仅显示 >= ${MIN_SUPPORTED_MC_VERSION} / 26.x+ 版本`}
                    >
                      <input
                        type="checkbox"
                        checked={inspectorShowHistorical}
                        onChange={(e) => setInspectorShowHistorical(e.target.checked)}
                        className="accent-[#e5c158]"
                      />
                      <span>显示历史版本</span>
                      {!inspectorShowHistorical && (mcHistoricalCount ?? 0) > 0 && (
                        <span className="text-[10px] text-[#e5c158]">+{mcHistoricalCount}</span>
                      )}
                    </label>
                  </div>
                </div>

                {!status.active_generation ? (
                  <div className="p-4 text-xs font-mono-code text-[#8e9988]">
                    当前尚无活跃目录，请先完成首次元数据同步后使用排障检视器。
                  </div>
                ) : (
                  <div className="p-3 space-y-3">
                    <div className="flex flex-wrap items-end gap-3">
                      <label className="flex flex-col gap-1 text-xs font-mono-code text-[#a4ad9f] min-w-[180px]">
                        <span>Minecraft 版本（{mcList.length}）</span>
                        <select
                          aria-label="检视 Minecraft 版本"
                          className="mc-select !py-1"
                          value={selectedMc}
                          disabled={mcLoading || mcList.length === 0}
                          onChange={(e) => setSelectedMc(e.target.value)}
                        >
                          {mcList.length === 0 && <option value="">暂无匹配版本</option>}
                          {mcList.map((item) => {
                            const historical =
                              typeof item.supported === 'boolean'
                                ? !item.supported
                                : item.support_tier === 'historical_unsupported' ||
                                  (isReleaseMcVersion(item.version) && !isSupportedMcVersion(item.version));
                            return (
                              <option key={item.version} value={item.version}>
                                {item.version}
                                {historical ? ' [历史]' : ''}
                                {item.channel !== 'release' || item.nonstandard ? ` [${item.raw_type ?? item.channel}]` : ''}
                                {item.java_major ? ` · Java ${item.java_major}` : ''}
                              </option>
                            );
                          })}
                        </select>
                      </label>

                      <div className="flex flex-col gap-1 text-xs font-mono-code text-[#a4ad9f]">
                        <span>Loader 类型</span>
                        <div className="flex gap-1">
                          {(['all', 'forge', 'neoforge', 'fabric'] as const).map((lk) => (
                            <button
                              key={lk}
                              type="button"
                              onClick={() => setSelectedLoader(lk)}
                              className={`px-2.5 py-1 border text-xs font-mono-code transition-colors ${
                                selectedLoader === lk
                                  ? 'border-[#5fd4f0] bg-[#0f232b] text-[#5fd4f0]'
                                  : 'border-black bg-[#14170f] text-[#a4ad9f] hover:text-white'
                              }`}
                            >
                              {lk === 'all' ? '全部' : lk === 'neoforge' ? 'NeoForge' : lk === 'forge' ? 'Forge' : 'Fabric'}
                            </button>
                          ))}
                        </div>
                      </div>

                      <div className="relative flex-1 min-w-[180px]">
                        <Search size={12} className="absolute left-2 top-1/2 -translate-y-1/2 text-[#717d6b]" />
                        <input
                          type="text"
                          value={versionFilter}
                          onChange={(e) => setVersionFilter(e.target.value)}
                          placeholder="筛选版本号或判定原因…"
                          className="mc-input w-full !pl-7 !py-1 text-xs"
                        />
                      </div>
                    </div>

                    {mcError && (
                      <div role="alert" className="text-xs font-mono-code text-[#ff8585]">
                        {mcError}
                      </div>
                    )}

                    {/* Fabric cutoff & diagnostic metadata */}
                    {loaderPage?.meta && (
                      <div className="flex flex-wrap items-center gap-x-4 gap-y-1 bg-[#14170f] border border-[#2a3124] px-3 py-2 text-xs font-mono-code text-[#a4ad9f]">
                        {loaderPage.meta.mc_policy && !loaderPage.meta.mc_policy.supported && (
                          <span
                            className="px-1.5 py-0.5 border border-[#5a4a1e] bg-[#241f10] text-[10px] text-[#e5c158]"
                            title={loaderPage.meta.mc_policy.reason ?? `低于 ${MIN_SUPPORTED_MC_VERSION}`}
                          >
                            历史版本 · 不支持 Bridge 验证
                          </span>
                        )}
                        <span>MC 发布时间：{loaderPage.meta.mc_release_time ?? '未知'}</span>
                        {loaderPage.meta.fabric_cutoff_utc && (
                          <span>
                            Fabric +120h 截止：<strong className="text-[#e5c158]">{loaderPage.meta.fabric_cutoff_utc}</strong>
                          </span>
                        )}
                        {loaderPage.meta.excluded_before_cutoff_count > 0 && (
                          <span>截止前排除：{loaderPage.meta.excluded_before_cutoff_count} 条</span>
                        )}
                        {loaderPage.meta.excluded_missing_time_count > 0 && (
                          <span>缺时间排除：{loaderPage.meta.excluded_missing_time_count} 条</span>
                        )}
                        <span>命中候选：{loaderPage.total} 条</span>
                      </div>
                    )}

                    {loaderLoading ? (
                      <div className="flex items-center gap-2 py-6 justify-center text-xs font-mono-code text-[#a4ad9f]">
                        <Loader2 size={14} className="animate-spin" /> 正在查询候选 Loader…
                      </div>
                    ) : loaderError ? (
                      <div
                        role="alert"
                        className="border border-[#6b2b2b] bg-[#2a1717] px-3 py-2 text-xs font-mono-code text-[#f5b4b4] flex items-center gap-2"
                      >
                        <ShieldAlert size={14} className="shrink-0 text-[#ff6b6b]" />
                        <span>{loaderError}</span>
                      </div>
                    ) : filteredLoaders.length === 0 ? (
                      <div className="py-6 text-center text-xs font-mono-code text-[#8e9988]">
                        当前筛选条件下无匹配 Loader 候选。
                        {selectedLoader === 'fabric' &&
                          '（若该 MC 刚发布未满 5 天，安装页规则要求仅列出发布 120 小时后的 Fabric Loader）'}
                      </div>
                    ) : (
                      <div className="max-h-72 overflow-y-auto mc-scrollbar border border-[#2a3124]">
                        <table className="w-full text-left text-xs font-mono-code">
                          <thead className="bg-[#14170f] text-[#a4ad9f] sticky top-0 border-b border-[#2a3124]">
                            <tr>
                              <th className="px-3 py-1.5">Loader</th>
                              <th className="px-3 py-1.5">版本号</th>
                              <th className="px-3 py-1.5">分类</th>
                              <th className="px-3 py-1.5">发布时间 (UTC)</th>
                              <th className="px-3 py-1.5">可安装</th>
                              <th className="px-3 py-1.5">判定依据</th>
                            </tr>
                          </thead>
                          <tbody className="divide-y divide-[#252b20]">
                            {filteredLoaders.map((item) => {
                              const badge = channelBadge(item.channel, item.nonstandard);
                              return (
                                <tr key={`${item.loader}:${item.version}`} className="hover:bg-[#20261e]">
                                  <td className="px-3 py-1.5 uppercase text-[#c7cec2]">{item.loader}</td>
                                  <td className="px-3 py-1.5 text-[#f0f4ea] font-semibold">{item.version}</td>
                                  <td className="px-3 py-1.5">
                                    <span className={`px-1.5 py-0.5 border text-[10px] ${badge.cls}`}>
                                      {badge.label}
                                    </span>
                                  </td>
                                  <td className="px-3 py-1.5 text-[#9ca696]">{item.release_time ?? '—'}</td>
                                  <td className="px-3 py-1.5">
                                    {item.installable ? (
                                      <span className="text-[#8fdf76]">是</span>
                                    ) : (
                                      <span className="text-[#ff8585]" title={item.uninstallable_reason ?? ''}>
                                        否
                                      </span>
                                    )}
                                  </td>
                                  <td className="px-3 py-1.5 text-[#9ca696] break-words">
                                    {item.uninstallable_reason ? `${item.reason}（${item.uninstallable_reason}）` : item.reason}
                                  </td>
                                </tr>
                              );
                            })}
                          </tbody>
                        </table>
                      </div>
                    )}
                  </div>
                )}
              </div>

              {onOpenConfig && (
                <div className="text-xs font-mono-code text-[#7f8a78] flex items-center gap-1.5">
                  <ExternalLink size={12} />
                  <span>
                    如需调整同步周期、上游镜像基址或临时切回旧在线流程，可在「系统配置」中修改 <code>server_metadata</code> 分组（无需重启）。
                  </span>
                </div>
              )}
            </>
          )
        )}
      </div>
    </section>
  );
}
