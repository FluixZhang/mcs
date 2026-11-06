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

export function DataAdminSection() {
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
  const truncated = useMemo(
    () => (summary ? summary.areas.some((area) => area.truncated) : false),
    [summary],
  );
  const anyBusy = busyArea !== null;

  return (
    <div data-testid="data-admin-panel" className="flex flex-col bg-[#242823] text-[#e8ece1]">
      {/* Header */}
      <div className="bg-[#1b1e19] px-3 py-2.5 border-b-2 border-black flex items-start justify-between gap-3">
        <div className="flex items-start gap-2.5 min-w-0">
          <HardDrive size={18} className="shrink-0 text-[#8fdf76] mt-0.5" />
          <div className="min-w-0">
            <h2 id="data-admin-title" className="font-pixel text-xs text-[#e5c158]">
              数据管理
            </h2>
            <p className="mt-1 text-[10px] font-mono-code text-[#8e9988] leading-relaxed">
              浏览并安全清理后端<b>全局</b>数据区域（下载缓存、上传缓存、安装暂存、桥接运行时、日志等）。
              实例级数据不在此清理，请在实例管理中处理。所有统计均为有界扫描，超出上限会如实标注“已截断”。
            </p>
          </div>
        </div>
      </div>

      {/* Toolbar: total + refresh */}
      <div className="px-3 py-2 border-b-2 border-black bg-[#20241e] flex flex-wrap items-center justify-between gap-2">
        <div className="text-[10px] font-mono-code text-[#a4ad9f]">
          <span className="text-[#717d6b]">受管区域合计</span>{' '}
          <span className="text-[#55ff55] text-[12px]">{formatSize(totalBytes)}</span>
          <span className="text-[#5f6958] ml-1">（仅统计下列区域，不含未列出的其他数据）</span>
          {truncated && <span className="text-[#e5c158] ml-2">部分区域统计已截断</span>}
        </div>
        <button
          type="button"
          onClick={() => void loadSummary()}
          disabled={loadState === 'loading'}
          className="mc-btn mc-btn-gray text-[9px] py-1.5 px-3 flex items-center gap-1.5 disabled:opacity-50"
        >
          {loadState === 'loading' ? (
            <Loader2 size={12} className="animate-spin" />
          ) : (
            <RefreshCw size={12} />
          )}
          刷新
        </button>
      </div>

      <div className="p-3 space-y-3">
        {actionError && (
          <div className="border-2 border-black bg-[#2a1a1a] px-3 py-2 flex items-start gap-2 text-[11px] font-mono-code text-[#f0b0b0]">
            <AlertTriangle size={14} className="text-[#ff6b6b] shrink-0 mt-0.5" />
            <span className="break-words">{actionError}</span>
          </div>
        )}
        {notice && !actionError && (
          <div className="border-2 border-black bg-[#1b2417] px-3 py-2 text-[11px] font-mono-code text-[#9fdf86]">
            {notice}
          </div>
        )}

        {loadState === 'error' ? (
          <div className="border-2 border-black bg-[#1b1e19] px-3 py-3 flex items-center justify-between gap-2 flex-wrap text-[11px] font-mono-code text-[#f0b0b0]">
            <span className="flex items-center gap-2">
              <AlertTriangle size={14} className="text-[#ff6b6b]" /> 获取数据区域失败：{loadError}
            </span>
            <button
              type="button"
              onClick={() => void loadSummary()}
              className="mc-btn mc-btn-gray text-[9px] py-1 px-2"
            >
              重试
            </button>
          </div>
        ) : loadState === 'loading' && !summary ? (
          <div className="flex items-center gap-2 text-[11px] font-mono-code text-[#8e9988] py-10 justify-center">
            <Loader2 size={14} className="animate-spin" /> 正在统计后端数据区域…
          </div>
        ) : !summary || summary.areas.length === 0 ? (
          <div className="text-center text-[#5f6958] py-12 italic text-xs font-mono-code">
            暂无受管的数据区域。
          </div>
        ) : (
          <ul className="flex flex-col gap-2">
            {summary.areas.map((area) => {
              const isPreviewing = preview?.area === area.key;
              const isBusy = busyArea === area.key;
              return (
                <li
                  key={area.key}
                  className="mc-panel-sub border-2 border-black"
                  data-testid="data-area-row"
                  data-area-key={area.key}
                >
                  <div className="px-3 py-2.5">
                    <div className="flex items-start justify-between gap-2 flex-wrap">
                      <div className="min-w-0">
                        <div className="flex items-center gap-2 flex-wrap">
                          <span className="font-pixel text-[11px] text-[#e8ece1]">{area.label}</span>
                          <span
                            className={`px-1.5 py-0.5 border text-[9px] font-pixel ${
                              area.cleanable
                                ? 'bg-[#1c2a19] text-[#9fdf86] border-[#3f6b34]'
                                : 'bg-[#20241e] text-[#a4ad9f] border-[#3b4238]'
                            }`}
                          >
                            {area.cleanable ? '可清理' : '仅查看'}
                          </span>
                          {!area.exists && (
                            <span className="text-[9px] font-mono-code text-[#717d6b]">（目录不存在）</span>
                          )}
                        </div>
                        <p className="mt-1 text-[10px] font-mono-code text-[#8e9988] leading-relaxed">
                          {area.description}
                        </p>
                      </div>
                      <div className="flex items-center gap-2 shrink-0">
                        <button
                          type="button"
                          onClick={() => openEntries(area.key)}
                          className="mc-btn mc-btn-gray text-[9px] py-1 px-2"
                        >
                          查看最大条目
                        </button>
                        {area.cleanable && (
                          <button
                            type="button"
                            onClick={() => void requestDryRun(area.key)}
                            disabled={anyBusy || !area.exists}
                            className="mc-btn mc-btn-red text-[9px] py-1 px-2 flex items-center gap-1 disabled:opacity-50"
                            title={area.exists ? undefined : '目录不存在，无可清理内容'}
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

                    <div className="mt-2 grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-x-4 gap-y-1 text-[10px] font-mono-code">
                      <div className="min-w-0">
                        <span className="text-[#717d6b]">路径 </span>
                        <span className="text-[#c7cec2] break-all select-text">{area.path}</span>
                      </div>
                      <div>
                        <span className="text-[#717d6b]">大小 </span>
                        <span className="text-[#55ff55]">{formatSize(area.total_bytes)}</span>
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

                    <p className="mt-1.5 text-[9px] font-mono-code text-[#7d8679]">{area.clean_hint}</p>
                  </div>

                  {isPreviewing && preview && (
                    <div className="border-t-2 border-black bg-[#2a1a1a] px-3 py-2.5">
                      <div className="flex items-start gap-2 text-[11px] font-mono-code text-[#f0b0b0]">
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
                          className="mc-btn mc-btn-gray text-[9px] py-1 px-3 disabled:opacity-50"
                        >
                          取消
                        </button>
                        <button
                          type="button"
                          onClick={() => void confirmClean(area.key)}
                          disabled={isBusy}
                          className="mc-btn mc-btn-red text-[9px] py-1 px-3 flex items-center gap-1 disabled:opacity-50"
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
                </li>
              );
            })}
          </ul>
        )}

        {/* Bounded entries view for one area */}
        {entriesArea && (
          <div className="mc-panel-sub border-2 border-black" data-testid="data-entries-panel">
            <div className="flex items-center justify-between gap-2 px-3 py-2 bg-[#1b1e19] border-b-2 border-black">
              <div className="flex items-center gap-2 min-w-0">
                <button
                  type="button"
                  onClick={() => setEntriesArea(null)}
                  className="text-[#9aa495] hover:text-white"
                  aria-label="收起条目"
                >
                  <ChevronDown size={14} />
                </button>
                <span className="font-pixel text-[11px] text-[#e5c158]">
                  最大条目 · {summary?.areas.find((area) => area.key === entriesArea)?.label ?? entriesArea}
                </span>
                {entriesView && (
                  <span className="text-[9px] font-mono-code text-[#717d6b]">
                    共 {entriesView.total_entries} 个顶层条目，按大小降序
                    {entriesView.truncated ? '（统计已截断）' : ''}
                  </span>
                )}
              </div>
              <button
                type="button"
                onClick={() => setEntriesArea(null)}
                className="mc-btn mc-btn-gray text-[9px] py-1 px-2"
              >
                关闭
              </button>
            </div>

            {entriesState === 'error' ? (
              <div className="px-3 py-3 flex items-center justify-between gap-2 flex-wrap text-[11px] font-mono-code text-[#f0b0b0]">
                <span className="flex items-center gap-2">
                  <AlertTriangle size={14} className="text-[#ff6b6b]" /> 获取条目失败：{entriesError}
                </span>
                <button
                  type="button"
                  onClick={() => void loadEntries(entriesArea, entriesLimit)}
                  className="mc-btn mc-btn-gray text-[9px] py-1 px-2"
                >
                  重试
                </button>
              </div>
            ) : entriesState === 'loading' && !entriesView ? (
              <div className="flex items-center gap-2 text-[11px] font-mono-code text-[#8e9988] py-8 justify-center">
                <Loader2 size={14} className="animate-spin" /> 正在读取最大条目…
              </div>
            ) : entriesView && entriesView.entries.length === 0 ? (
              <div className="text-center text-[#5f6958] py-8 italic text-xs font-mono-code">
                该区域暂无条目。
              </div>
            ) : entriesView ? (
              <div>
                <ul className="divide-y divide-[#10120f]">
                  {entriesView.entries.map((entry) => (
                    <li
                      key={entry.path}
                      className="px-3 py-1.5 flex items-center gap-2 text-[10px] font-mono-code"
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
                      <span className="text-[#55ff55] shrink-0 w-20 text-right">
                        {formatSize(entry.size)}
                      </span>
                    </li>
                  ))}
                </ul>
                <div className="px-3 py-2 border-t-2 border-black flex items-center justify-between gap-2">
                  <span className="text-[9px] font-mono-code text-[#717d6b]">
                    显示 {entriesView.entries.length} / 上限 {MAX_ENTRIES_LIMIT}
                  </span>
                  <button
                    type="button"
                    onClick={showMore}
                    disabled={entriesState === 'loading' || entriesLimit >= MAX_ENTRIES_LIMIT}
                    className="mc-btn mc-btn-gray text-[9px] py-1 px-2 disabled:opacity-50"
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
        )}
      </div>
    </div>
  );
}
