import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  AlertTriangle,
  ChevronDown,
  ChevronRight,
  HardDrive,
  Loader2,
  RefreshCw,
  Trash2,
} from 'lucide-react';

/**
 * Global backend 数据管理 section.
 *
 * Browses and safely cleans the **global** backend data areas via
 * `GET /api/data`, `GET /api/data/:area/entries` and `POST /api/data/:area/clean`.
 * Never touches per-instance data. A clean always performs a dry run first and
 * shows exactly what would be removed and how much would be freed before the
 * real (irreversible) clean is issued; the authoritative state is always
 * re-read from the server afterwards.
 */

/** One managed area as returned by `GET /api/data`. */
export interface DataArea {
  key: string;
  label: string;
  description: string;
  path: string;
  exists: boolean;
  file_count: number;
  total_bytes: number;
  last_modified_ms: number | null;
  cleanable: boolean;
  clean_hint: string;
  truncated: boolean;
}

interface DataSummary {
  areas: DataArea[];
  total_bytes: number;
  truncated: boolean;
}

/** One top-level entry as returned by `GET /api/data/:area/entries`. */
interface DataEntry {
  name: string;
  path: string;
  is_dir: boolean;
  size: number;
  modified_ms: number | null;
  file_count?: number;
}

interface EntriesView {
  area: string;
  entries: DataEntry[];
  total_entries: number;
  truncated: boolean;
  limit: number;
  offset: number;
}

type LoadState = 'loading' | 'ready' | 'error';
type EntriesState = 'idle' | 'loading' | 'ready' | 'error';

const SUMMARY_ENDPOINT = '/api/data';
const DEFAULT_ENTRIES_LIMIT = 50;
const MAX_ENTRIES_LIMIT = 200;

/** Formats a byte count as B/KB/MB/GB; returns `—` for unusable values. */
function formatSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return '—';
  if (bytes < 1024) return `${bytes} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${kb.toFixed(1)} KB`;
  const mb = kb / 1024;
  if (mb < 1024) return `${mb.toFixed(1)} MB`;
  return `${(mb / 1024).toFixed(2)} GB`;
}

function formatTime(ms: number | null): string {
  if (ms === null || !Number.isFinite(ms)) return '—';
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) return '—';
  return date.toLocaleString('zh-CN', { hour12: false });
}

/** Parse one area defensively; return null when the entry is unusable. */
function parseArea(raw: unknown): DataArea | null {
  if (!raw || typeof raw !== 'object') return null;
  const record = raw as Record<string, unknown>;
  const key = typeof record.key === 'string' ? record.key : '';
  if (!key) return null;
  const toNumber = (value: unknown): number => {
    if (typeof value === 'number' && Number.isFinite(value)) return value;
    const parsed = Number(value);
    return Number.isFinite(parsed) ? parsed : 0;
  };
  const optionalNumber = (value: unknown): number | null =>
    typeof value === 'number' && Number.isFinite(value) ? value : null;
  return {
    key,
    label: typeof record.label === 'string' ? record.label : key,
    description: typeof record.description === 'string' ? record.description : '',
    path: typeof record.path === 'string' ? record.path : '',
    exists: record.exists === true,
    file_count: toNumber(record.file_count),
    total_bytes: toNumber(record.total_bytes),
    last_modified_ms: optionalNumber(record.last_modified_ms),
    cleanable: record.cleanable === true,
    clean_hint: typeof record.clean_hint === 'string' ? record.clean_hint : '',
    truncated: record.truncated === true,
  };
}

function parseEntry(raw: unknown): DataEntry | null {
  if (!raw || typeof raw !== 'object') return null;
  const record = raw as Record<string, unknown>;
  const name = typeof record.name === 'string' ? record.name : '';
  if (!name) return null;
  const toNumber = (value: unknown): number => {
    if (typeof value === 'number' && Number.isFinite(value)) return value;
    const parsed = Number(value);
    return Number.isFinite(parsed) ? parsed : 0;
  };
  return {
    name,
    path: typeof record.path === 'string' ? record.path : '',
    is_dir: record.is_dir === true,
    size: toNumber(record.size),
    modified_ms:
      typeof record.modified_ms === 'number' && Number.isFinite(record.modified_ms)
        ? record.modified_ms
        : null,
    file_count:
      typeof record.file_count === 'number' && Number.isFinite(record.file_count)
        ? record.file_count
        : undefined,
  };
}

/** Read the server's error message when present, else a status fallback. */
async function readErrorMessage(response: Response): Promise<string> {
  const body = (await response.json().catch(() => null)) as { message?: unknown } | null;
  if (body && typeof body.message === 'string' && body.message.trim()) return body.message.trim();
  if (response.status === 409) return '当前应用状态不允许清理（HTTP 409）。';
  if (response.status === 400) return '该区域不允许清理（HTTP 400）。';
  return `请求失败：HTTP ${response.status}`;
}

interface CleanPreview {
  area: string;
  entries: number;
  bytes: number;
  truncated: boolean;
}

export function DataAdminSection({
  onOpenSection,
}: {
  onOpenSection?: (section: 'config' | 'metadata' | 'bridge' | 'foundation' | 'data') => void;
} = {}) {
  const [summary, setSummary] = useState<DataSummary | null>(null);
  const [loadState, setLoadState] = useState<LoadState>('loading');
  const [loadError, setLoadError] = useState('');

  const [busyArea, setBusyArea] = useState<string | null>(null);
  const [preview, setPreview] = useState<CleanPreview | null>(null);
  const [actionError, setActionError] = useState('');
  const [notice, setNotice] = useState('');

  const [entriesArea, setEntriesArea] = useState<string | null>(null);
  const [entriesView, setEntriesView] = useState<EntriesView | null>(null);
  const [entriesState, setEntriesState] = useState<EntriesState>('idle');
  const [entriesError, setEntriesError] = useState('');
  const [entriesLimit, setEntriesLimit] = useState(DEFAULT_ENTRIES_LIMIT);

  // Always re-read the authoritative summary from the server.
  const loadSummary = useCallback(async () => {
    setLoadState('loading');
    setLoadError('');
    try {
      const response = await fetch(SUMMARY_ENDPOINT, { credentials: 'include' });
      if (!response.ok) {
        setLoadState('error');
        setLoadError(await readErrorMessage(response));
        return;
      }
      const body = (await response.json().catch(() => null)) as { areas?: unknown } | null;
      const list = Array.isArray(body?.areas) ? body!.areas : [];
      const areas = list.map(parseArea).filter((area): area is DataArea => area !== null);
      setSummary({ areas, total_bytes: 0, truncated: false });
      setLoadState('ready');
    } catch (error) {
      setLoadState('error');
      setLoadError(error instanceof Error ? error.message : '网络异常');
    }
  }, []);

  useEffect(() => {
    void loadSummary();
  }, [loadSummary]);

  const loadEntries = useCallback(async (area: string, limit: number) => {
    setEntriesState('loading');
    setEntriesError('');
    try {
      const response = await fetch(
        `/api/data/${encodeURIComponent(area)}/entries?limit=${limit}&offset=0`,
        { credentials: 'include' },
      );
      if (!response.ok) {
        setEntriesState('error');
        setEntriesError(await readErrorMessage(response));
        return;
      }
      const body = (await response.json().catch(() => null)) as { entries?: unknown } | null;
      const list = Array.isArray(body?.entries) ? body!.entries : [];
      const entries = list.map(parseEntry).filter((entry): entry is DataEntry => entry !== null);
      const record = (body ?? {}) as Record<string, unknown>;
      setEntriesView({
        area,
        entries,
        total_entries: typeof record.total_entries === 'number' ? record.total_entries : entries.length,
        truncated: record.truncated === true,
        limit,
        offset: 0,
      });
      setEntriesState('ready');
    } catch (error) {
      setEntriesState('error');
      setEntriesError(error instanceof Error ? error.message : '网络异常');
    }
  }, []);

  const openEntries = useCallback(
    (area: string) => {
      setEntriesArea(area);
      setEntriesLimit(DEFAULT_ENTRIES_LIMIT);
      void loadEntries(area, DEFAULT_ENTRIES_LIMIT);
    },
    [loadEntries],
  );

  const showMore = useCallback(() => {
    if (!entriesArea) return;
    const next = Math.min(entriesLimit + DEFAULT_ENTRIES_LIMIT, MAX_ENTRIES_LIMIT);
    setEntriesLimit(next);
    void loadEntries(entriesArea, next);
  }, [entriesArea, entriesLimit, loadEntries]);

  // Step 1 of a clean: dry run. Nothing is deleted.
  const requestDryRun = useCallback(async (area: string) => {
    setBusyArea(area);
    setActionError('');
    setNotice('');
    setPreview(null);
    try {
      const response = await fetch(`/api/data/${encodeURIComponent(area)}/clean`, {
        method: 'POST',
        headers: {
          Origin: window.location.origin,
          'X-MCS-Request': '1',
          'Content-Type': 'application/json',
        },
        credentials: 'include',
        body: JSON.stringify({ dry_run: true }),
      });
      if (!response.ok) {
        setActionError(await readErrorMessage(response));
        return;
      }
      const body = (await response.json().catch(() => null)) as Record<string, unknown> | null;
      const toNumber = (value: unknown): number =>
        typeof value === 'number' && Number.isFinite(value) ? value : 0;
      setPreview({
        area,
        entries: toNumber(body?.would_remove_entries),
        bytes: toNumber(body?.would_free_bytes),
        truncated: body?.truncated === true,
      });
    } catch (error) {
      setActionError(error instanceof Error ? error.message : '网络异常，未执行清理');
    } finally {
      setBusyArea(null);
    }
  }, []);

  // Step 2 of a clean: the real, irreversible clean. Never assume success.
  const confirmClean = useCallback(
    async (area: string) => {
      setBusyArea(area);
      setActionError('');
      setNotice('');
      try {
        const response = await fetch(`/api/data/${encodeURIComponent(area)}/clean`, {
          method: 'POST',
          headers: {
            Origin: window.location.origin,
            'X-MCS-Request': '1',
            'Content-Type': 'application/json',
          },
          credentials: 'include',
          body: JSON.stringify({ dry_run: false }),
        });
        if (!response.ok) {
          setActionError(await readErrorMessage(response));
          return;
        }
        const body = (await response.json().catch(() => null)) as Record<string, unknown> | null;
        const freed = typeof body?.freed_bytes === 'number' ? body.freed_bytes : 0;
        const removed = typeof body?.removed_entries === 'number' ? body.removed_entries : 0;
        setPreview(null);
        setNotice(`清理完成：删除 ${removed} 个条目，释放约 ${formatSize(freed)}。正在重新加载…`);
        // Re-read the authoritative summary instead of trusting local state.
        await loadSummary();
        if (entriesArea === area) {
          await loadEntries(area, entriesLimit);
        }
      } catch (error) {
        setActionError(error instanceof Error ? error.message : '网络异常，清理结果未知');
      } finally {
        setBusyArea(null);
      }
    },
    [entriesArea, entriesLimit, loadEntries, loadSummary],
  );

  const totalBytes = useMemo(
    () => (summary ? summary.areas.reduce((sum, area) => sum + area.total_bytes, 0) : 0),
    [summary],
  );
  const cleanableBytes = useMemo(
    () =>
      summary
        ? summary.areas
            .filter((area) => area.cleanable)
            .reduce((sum, area) => sum + area.total_bytes, 0)
        : 0,
    [summary],
  );
  const truncated = useMemo(
    () => (summary ? summary.areas.some((area) => area.truncated) : false),
    [summary],
  );
  const anyBusy = busyArea !== null;

  const renderInlineEntriesPanel = (areaKey: string, areaLabel: string) => (
    <div className="border-t-2 border-black bg-[#161914]" data-testid="data-entries-panel">
      <div className="flex items-center justify-between gap-2 px-3 py-2 bg-[#1b1e19] border-b border-[#2a3124]">
        <div className="flex items-center gap-2 min-w-0">
          <button
            type="button"
            onClick={() => setEntriesArea(null)}
            className="text-[#9aa495] hover:text-white"
            aria-label="收起条目"
          >
            <ChevronDown size={14} />
          </button>
          <span className="font-pixel text-[13px] text-[#e5c158]">
            最大条目 · {areaLabel}
          </span>
          {entriesView && entriesView.area === areaKey && (
            <span className="text-xs font-mono-code text-[#717d6b]">
              共 {entriesView.total_entries} 个顶层条目，按大小降序
              {entriesView.truncated ? '（统计已截断）' : ''}
            </span>
          )}
        </div>
        <button
          type="button"
          onClick={() => setEntriesArea(null)}
          className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
        >
          关闭
        </button>
      </div>

      {entriesState === 'error' ? (
        <div className="px-3 py-3 flex items-center justify-between gap-2 flex-wrap text-[13px] font-mono-code text-[#f0b0b0]">
          <span className="flex items-center gap-2">
            <AlertTriangle size={14} className="text-[#ff6b6b]" /> 获取条目失败：{entriesError}
          </span>
          <button
            type="button"
            onClick={() => void loadEntries(areaKey, entriesLimit)}
            className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
          >
            重试
          </button>
        </div>
      ) : entriesState === 'loading' && (!entriesView || entriesView.area !== areaKey) ? (
        <div className="flex items-center gap-2 text-[13px] font-mono-code text-[#8e9988] py-8 justify-center">
          <Loader2 size={14} className="animate-spin" /> 正在读取最大条目…
        </div>
      ) : entriesView && entriesView.area === areaKey && entriesView.entries.length === 0 ? (
        <div className="text-center text-[#5f6958] py-8 italic text-xs font-mono-code">
          该区域暂无条目。
        </div>
      ) : entriesView && entriesView.area === areaKey ? (
        <div>
          <ul className="divide-y divide-[#10120f] max-h-72 overflow-y-auto mc-scrollbar">
            {entriesView.entries.map((entry) => (
              <li
                key={entry.path}
                className="px-3 py-1.5 flex items-center gap-2 text-xs font-mono-code hover:bg-[#1f241c]"
              >
                {entry.is_dir ? (
                  <ChevronRight size={11} className="text-[#7d8679] shrink-0" />
                ) : (
                  <span className="w-[11px] shrink-0" />
                )}
                <span className="flex-1 min-w-0 truncate text-[#e2e8dd]" title={entry.path}>
                  {entry.name}
                  {entry.is_dir ? '/' : ''}
                </span>
                {entry.is_dir && entry.file_count !== undefined && (
                  <span className="text-[#717d6b] shrink-0">{entry.file_count} 文件</span>
                )}
                <span className="text-[#717d6b] shrink-0 w-36 text-right">
                  {formatTime(entry.modified_ms)}
                </span>
                <span className="text-[#cad8c2] shrink-0 w-20 text-right tabular-nums">
                  {formatSize(entry.size)}
                </span>
              </li>
            ))}
          </ul>
          <div className="px-3 py-2 border-t border-[#2a3124] flex items-center justify-between gap-2">
            <span className="text-xs font-mono-code text-[#717d6b]">
              显示 {entriesView.entries.length} / 上限 {MAX_ENTRIES_LIMIT}
            </span>
            <button
              type="button"
              onClick={showMore}
              disabled={entriesState === 'loading' || entriesLimit >= MAX_ENTRIES_LIMIT || entriesView.entries.length < entriesLimit}
              title={
                entriesState === 'loading'
                  ? '正在加载条目…'
                  : entriesLimit >= MAX_ENTRIES_LIMIT
                    ? `已达到最大展示上限（${MAX_ENTRIES_LIMIT} 条）`
                    : entriesView.entries.length < entriesLimit
                      ? '已加载全部条目'
                      : '加载更多条目'
              }
              className="mc-btn mc-btn-gray ui-btn ui-btn-sm disabled:opacity-50"
            >
              {entriesState === 'loading' ? (
                <Loader2 size={11} className="animate-spin" />
              ) : (
                '显示更多'
              )}
            </button>
          </div>
        </div>
      ) : null}
    </div>
  );

  return (
    <div data-testid="data-admin-panel" className="flex flex-col bg-[#242823] text-[#e8ece1] min-h-full">
      {/* Header */}
      <div className="mc-section-header px-4 py-3 flex-wrap gap-3">
        <div className="flex items-start gap-2.5 min-w-0 flex-1">
          <HardDrive size={18} className="shrink-0 text-[#e5c158] mt-0.5" />
          <div className="min-w-0">
            <h2 id="data-admin-title" className="ui-panel-title">
              数据管理
            </h2>
            <p className="mt-0.5 text-xs font-mono-code text-[#8e9988]">
              管理后端全局下载、上传与安装暂存缓存；实例级数据请在实例管理中处理。
            </p>
          </div>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={() => void loadSummary()}
            disabled={loadState === 'loading' || anyBusy}
            title={loadState === 'loading' || anyBusy ? '正在统计或清理数据，请稍候' : '刷新全局数据统计'}
            className="mc-btn mc-btn-gray ui-btn ui-btn-sm flex items-center gap-1.5 disabled:opacity-50"
          >
            {loadState === 'loading' ? (
              <Loader2 size={12} className="animate-spin" />
            ) : (
              <RefreshCw size={12} />
            )}
            刷新
          </button>
        </div>
      </div>

      {/* KPI Summary Strip */}
      <div className="px-4 pt-3 grid grid-cols-1 sm:grid-cols-3 gap-3">
        <div className="border-2 border-black bg-[#1b1f19] p-3">
          <div className="text-[11px] font-mono-code text-[#8e9988]">受管区域合计</div>
          <div className="mt-1 text-lg font-bold font-mono-code text-[#e8ece1] tabular-nums">{formatSize(totalBytes)}</div>
          {truncated && (
            <div className="text-[11px] font-mono-code text-[#e8c252]">部分统计已截断</div>
          )}
        </div>
        <div className="border-2 border-black bg-[#1b1f19] p-3">
          <div className="text-[11px] font-mono-code text-[#8e9988]">可清理区域占用</div>
          <div className="mt-1 text-lg font-bold font-mono-code text-[#e5c158] tabular-nums">{formatSize(cleanableBytes)}</div>
        </div>
        <div className="border-2 border-black bg-[#1b1f19] p-3">
          <div className="text-[11px] font-mono-code text-[#8e9988]">受管目录数</div>
          <div className="mt-1 text-lg font-bold font-mono-code text-[#e8ece1] tabular-nums">
            {summary?.areas.length ?? 0} 个区域
          </div>
        </div>
      </div>

      <div className="p-4 space-y-3">
        {actionError && (
          <div className="border-2 border-black bg-[#2a1a1a] px-3 py-2 flex items-start gap-2 text-[13px] font-mono-code text-[#f0b0b0]">
            <AlertTriangle size={14} className="text-[#ff6b6b] shrink-0 mt-0.5" />
            <span className="break-words">{actionError}</span>
          </div>
        )}
        {notice && !actionError && (
          <div className="border-2 border-black bg-[#1b2417] px-3 py-2 text-[13px] font-mono-code text-[#9fdf86]">
            {notice}
          </div>
        )}

        {loadState === 'error' ? (
          <div className="border-2 border-black bg-[#1b1e19] px-3 py-3 flex items-center justify-between gap-2 flex-wrap text-[13px] font-mono-code text-[#f0b0b0]">
            <span className="flex items-center gap-2">
              <AlertTriangle size={14} className="text-[#ff6b6b]" /> 获取数据区域失败：{loadError}
            </span>
            <button
              type="button"
              onClick={() => void loadSummary()}
              className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
            >
              重试
            </button>
          </div>
        ) : loadState === 'loading' && !summary ? (
          <div className="flex items-center gap-2 text-[13px] font-mono-code text-[#8e9988] py-10 justify-center">
            <Loader2 size={14} className="animate-spin" /> 正在统计后端数据区域…
          </div>
        ) : !summary || summary.areas.length === 0 ? (
          <div className="mc-empty-state py-12" data-testid="data-areas-empty">
            暂无受管的数据区域。
          </div>
        ) : (
          <ul className="flex flex-col gap-2.5">
            {summary.areas.map((area) => {
              const isPreviewing = preview?.area === area.key;
              const isBusy = busyArea === area.key;
              const isEntriesOpen = entriesArea === area.key;
              const pct = totalBytes > 0 ? Math.min(100, Math.round((area.total_bytes / totalBytes) * 100)) : 0;
              return (
                <li
                  key={area.key}
                  className="mc-panel-sub border-2 border-black bg-[#1b1f19]"
                  data-testid="data-area-row"
                  data-area-key={area.key}
                >
                  <div className="px-3.5 py-3">
                    <div className="flex items-start justify-between gap-2 flex-wrap">
                      <div className="min-w-0">
                        <div className="flex items-center gap-2 flex-wrap">
                          <span className="font-pixel text-[13px] text-[#e8ece1]">{area.label}</span>
                          <span
                            className={`px-1.5 py-0.5 border text-xs font-pixel ${
                              area.cleanable
                                ? 'bg-[#1c2a19] text-[#9fdf86] border-[#3f6b34]'
                                : 'bg-[#20241e] text-[#a4ad9f] border-[#3b4238]'
                            }`}
                          >
                            {area.cleanable ? '可清理' : '仅查看'}
                          </span>
                          {!area.exists && (
                            <span className="text-xs font-mono-code text-[#717d6b]">（目录不存在）</span>
                          )}
                        </div>
                        <p className="mt-1 text-xs font-mono-code text-[#8e9988] leading-relaxed">
                          {area.description}
                        </p>
                      </div>
                      <div className="flex items-center gap-2 shrink-0 flex-wrap">
                        {onOpenSection && area.key === 'server_metadata' && (
                          <button
                            type="button"
                            onClick={() => onOpenSection('metadata')}
                            className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                          >
                            前往管理
                          </button>
                        )}
                        {onOpenSection && area.key === 'bridge_artifacts' && (
                          <button
                            type="button"
                            onClick={() => onOpenSection('bridge')}
                            className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                          >
                            前往管理
                          </button>
                        )}
                        <button
                          type="button"
                          onClick={() => (isEntriesOpen ? setEntriesArea(null) : openEntries(area.key))}
                          className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                        >
                          {isEntriesOpen ? '收起最大条目' : '查看最大条目'}
                        </button>
                        {area.cleanable && (
                          <button
                            type="button"
                            onClick={() => void requestDryRun(area.key)}
                            disabled={anyBusy || !area.exists || (area.total_bytes === 0 && area.file_count === 0)}
                            className="mc-btn mc-btn-red ui-btn ui-btn-sm flex items-center gap-1 disabled:opacity-50"
                            title={
                              anyBusy
                                ? '正在执行其他清理操作，请稍候'
                                : !area.exists
                                  ? '目录不存在，无可清理内容'
                                  : area.total_bytes === 0 && area.file_count === 0
                                    ? '该区域当前为空，无可清理内容'
                                    : '试运行预览并清理该区域'
                            }
                          >
                            {isBusy && !isPreviewing ? (
                              <Loader2 size={11} className="animate-spin" />
                            ) : (
                              <Trash2 size={11} />
                            )}
                            清理
                          </button>
                        )}
                      </div>
                    </div>

                    {totalBytes > 0 && area.total_bytes > 0 && (
                      <div className="mt-2 mc-progress-bar mc-progress-bar-sm w-full">
                        <div
                          className={area.cleanable ? 'mc-progress-fill-warning' : 'mc-progress-fill-success'}
                          style={{ width: `${Math.max(2, pct)}%` }}
                        />
                      </div>
                    )}

                    <div className="mt-2 grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-x-4 gap-y-1 text-xs font-mono-code">
                      <div className="min-w-0">
                        <span className="text-[#717d6b]">路径 </span>
                        <span className="text-[#c7cec2] break-all select-text">{area.path}</span>
                      </div>
                      <div>
                        <span className="text-[#717d6b]">大小 </span>
                        <span className="text-[#e8ece1] tabular-nums">{formatSize(area.total_bytes)}</span>
                      </div>
                      <div>
                        <span className="text-[#717d6b]">文件数 </span>
                        <span className="text-[#e2e8dd]">
                          {area.file_count}
                          {area.truncated ? '+' : ''}
                        </span>
                      </div>
                      <div>
                        <span className="text-[#717d6b]">最后修改 </span>
                        <span className="text-[#e2e8dd]">{formatTime(area.last_modified_ms)}</span>
                      </div>
                    </div>

                    <p className="mt-1.5 text-xs font-mono-code text-[#7d8679]">{area.clean_hint}</p>
                  </div>

                  {isPreviewing && preview && (
                    <div className="border-t-2 border-black bg-[#2a1a1a] px-3.5 py-2.5">
                      <div className="flex items-start gap-2 text-[13px] font-mono-code text-[#f0b0b0]">
                        <AlertTriangle size={14} className="text-[#ff6b6b] shrink-0 mt-0.5" />
                        <span className="break-words">
                          将删除 <span className="text-[#e5c158]">{preview.entries}</span> 个条目，释放约{' '}
                          <span className="text-[#e5c158]">{formatSize(preview.bytes)}</span>
                          （来自服务端试运行）。此操作不可撤销，将清空该区域内容（保留区域根目录）。
                          {preview.truncated && ' 试运行统计已截断，实际释放可能更多。'}
                        </span>
                      </div>
                      <div className="mt-2 flex justify-end gap-2">
                        <button
                          type="button"
                          onClick={() => setPreview(null)}
                          disabled={isBusy}
                          className="mc-btn mc-btn-gray ui-btn ui-btn-sm disabled:opacity-50"
                        >
                          取消
                        </button>
                        <button
                          type="button"
                          onClick={() => void confirmClean(area.key)}
                          disabled={isBusy}
                          className="mc-btn mc-btn-red ui-btn ui-btn-sm flex items-center gap-1 disabled:opacity-50"
                        >
                          {isBusy ? (
                            <Loader2 size={11} className="animate-spin" />
                          ) : (
                            <Trash2 size={11} />
                          )}
                          {isBusy ? '清理中…' : '确认清理'}
                        </button>
                      </div>
                    </div>
                  )}

                  {isEntriesOpen && renderInlineEntriesPanel(area.key, area.label)}
                </li>
              );
            })}
          </ul>
        )}
      </div>
    </div>
  );
}
