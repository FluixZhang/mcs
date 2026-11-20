import React, { useCallback, useEffect, useEffectEvent, useRef, useState } from 'react';
import {
  AlertTriangle,
  ChevronRight,
  Clock,
  Download,
  Trash2,
  FileClock,
  FileText,
  HardDrive,
  Loader2,
  RefreshCw,
  ScrollText,
} from 'lucide-react';
import { LogFullscreen } from './LogFullscreen';
import { ConfirmHistoryDelete } from './ConfirmHistoryDelete';
import { WorkspaceDialog } from './WorkspaceDialog';

/** One run-log entry from `GET /api/instances/:id/logs`. */
export interface LogRun {
  id: string;
  started_at_ms: number;
  size_bytes: number;
  current: boolean;
}

interface LogsPanelProps {
  /** Selected instance id; changing it reloads the log list. */
  instanceId: string;
  /** Backend run state; a change (start/stop/crash) reloads the list. */
  serverState: string;
  /** Log id requested by another panel (e.g. an event's `查看该次日志`). */
  focusedLogId: string | null;
  /** Called once a requested `focusedLogId` has been selected. */
  onLogFocusHandled?: () => void;
  /** Event selections use the right-hand pane rather than a modal. */
  embedded?: boolean;
  manageRuns?: boolean;
  refreshRevision?: number;
}

/** Formats a millisecond timestamp as `YYYY-MM-DD HH:mm:ss`; passes through if invalid. */
function formatStartTime(ms: number): string {
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) return '时间未知';
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(
    date.getHours(),
  )}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

/** Formats a byte count as KB/MB/GB; returns `—` for unusable values. */
function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return '—';
  if (bytes < 1024) return `${bytes} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${kb.toFixed(1)} KB`;
  const mb = kb / 1024;
  if (mb < 1024) return `${mb.toFixed(1)} MB`;
  return `${(mb / 1024).toFixed(2)} GB`;
}

type LogLevel = 'ERROR' | 'WARN' | 'INFO';

/** Coarse level inference from common Minecraft/Log4j prefixes. */
function inferLevel(line: string): LogLevel {
  const upper = line.toUpperCase();
  if (/\b(FATAL|ERROR|SEVERE)\b/.test(upper)) return 'ERROR';
  if (/\b(WARN|WARNING)\b/.test(upper)) return 'WARN';
  return 'INFO';
}

const LEVEL_STYLES: Record<LogLevel, string> = {
  ERROR: 'text-[#ff6b6b] font-bold',
  WARN: 'text-[#e5c158]',
  INFO: 'text-[#b9c2b4]',
};

/** Defensively coerces one raw log row; returns null when it has no usable id. */
function normalizeRun(raw: unknown): LogRun | null {
  if (!raw || typeof raw !== 'object') return null;
  const record = raw as Record<string, unknown>;
  const id = typeof record.id === 'string' ? record.id : record.id != null ? String(record.id) : '';
  if (!id) return null;
  const started = record.started_at_ms == null || record.started_at_ms === '' ? NaN : Number(record.started_at_ms);
  const size = record.size_bytes == null || record.size_bytes === '' ? NaN : Number(record.size_bytes);
  return {
    id,
    started_at_ms: Number.isFinite(started) ? started : NaN,
    size_bytes: Number.isFinite(size) ? size : NaN,
    current: record.current === true,
  };
}

/**
 * Run-log browser (`GET /api/instances/:id/logs` + `.../logs/:log_id`). Lists past
 * runs and opens an inline monospace viewer. Only backend data is rendered.
 */
const RunLogFrame: React.FC<{ embedded: boolean; onClose: () => void; children: React.ReactNode }> = ({ embedded, onClose, children }) => embedded
  ? <>{children}</>
  : <WorkspaceDialog title="运行日志" wide onClose={onClose}>{children}</WorkspaceDialog>;

export const LogsPanel: React.FC<LogsPanelProps> = ({
  instanceId,
  serverState,
  focusedLogId,
  onLogFocusHandled,
  embedded = false,
  manageRuns = false,
  refreshRevision = 0,
}) => {
  const [runs, setRuns] = useState<LogRun[] | null>(null);
  const [retention, setRetention] = useState<number | null>(null);
  const [listLoading, setListLoading] = useState(false);
  const [listError, setListError] = useState<string | null>(null);
  const [listNonce, setListNonce] = useState(0);

  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [lines, setLines] = useState<string[] | null>(null);
  const [truncated, setTruncated] = useState(false);
  const [viewLoading, setViewLoading] = useState(false);
  const [viewError, setViewError] = useState<string | null>(null);
  const [viewNonce, setViewNonce] = useState(0);

  const [deleteRun, setDeleteRun] = useState<LogRun | null>(null);
  const viewer = useRef<HTMLDivElement>(null);
  const following = useRef(true);
  const base = `/api/instances/${encodeURIComponent(instanceId)}/logs`;
  const viewerEndRef = useRef<HTMLDivElement>(null);

  const refreshList = useCallback(() => setListNonce((n) => n + 1), []);
  const refreshView = useCallback(() => setViewNonce((n) => n + 1), []);

  // Closing the modal clears the selection (and any previously loaded lines).
  const closeViewer = useCallback(() => {
    setSelectedId(null);
    setLines(null);
  }, []);

  // Load the run-log list on instance change, run-state change and on demand.
  useEffect(() => {
    if (!instanceId) {
      setRuns(null);
      setListError(null);
      return;
    }
    let cancelled = false;
    setListLoading(true);
    setListError(null);
    (async () => {
      try {
        const res = await fetch(`/api/instances/${encodeURIComponent(instanceId)}/logs`, {
          credentials: 'include',
        });
        if (!res.ok) {
          const body = await res.json().catch(() => null);
          const message =
            body && typeof body === 'object' && typeof (body as { message?: unknown }).message === 'string'
              ? (body as { message: string }).message
              : `HTTP ${res.status}`;
          throw new Error(message);
        }
        const data = await res.json().catch(() => null);
        if (cancelled) return;
        const rows = (data as { logs?: unknown })?.logs;
        if (!Array.isArray(rows)) throw new Error('日志列表格式无法识别，请重试');
        setRuns(rows.map(normalizeRun).filter((run): run is LogRun => run !== null));
        const ret = (data as { retention?: unknown })?.retention;
        setRetention(typeof ret === 'number' && Number.isFinite(ret) ? ret : null);
      } catch (err) {
        if (cancelled) return;
        setRuns(null);
        setListError(err instanceof Error ? err.message : '获取日志列表失败');
      } finally {
        if (!cancelled) setListLoading(false);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [instanceId, serverState, listNonce, refreshRevision]);

  // Drop any previous instance's selection when switching instances.
  useEffect(() => {
    setSelectedId(null);
    setLines(null);
    setTruncated(false);
    setViewError(null);
  }, [instanceId]);

  const acknowledgeFocus = useEffectEvent(() => onLogFocusHandled?.());
  // A `focusedLogId` from another panel (crash → log jump): select it and fetch.
  useEffect(() => {
    if (!focusedLogId) return;
    following.current = true;
    setLines(null);
    setSelectedId(focusedLogId);
    setViewNonce((n) => n + 1);
    acknowledgeFocus();
  }, [focusedLogId]);

  // Fetch the selected log's lines.
  useEffect(() => {
    if (!instanceId || !selectedId) {
      setLines(null);
      setTruncated(false);
      setViewError(null);
      return;
    }
    let cancelled = false;
    setViewLoading(true);
    setViewError(null);
    (async () => {
      try {
        const res = await fetch(
          `/api/instances/${encodeURIComponent(instanceId)}/logs/${encodeURIComponent(selectedId)}`,
          { credentials: 'include' },
        );
        if (!res.ok) {
          const body = await res.json().catch(() => null);
          const message =
            body && typeof body === 'object' && typeof (body as { message?: unknown }).message === 'string'
              ? (body as { message: string }).message
              : `HTTP ${res.status}`;
          throw new Error(message);
        }
        const data = await res.json().catch(() => null);
        if (cancelled) return;
        const rawLines = (data as { lines?: unknown })?.lines;
        if (!Array.isArray(rawLines)) throw new Error('日志内容格式无法识别，请重试');
        setLines(rawLines.map((line) => String(line)));
        setTruncated((data as { truncated?: unknown })?.truncated === true);
      } catch (err) {
        if (cancelled) return;
        setLines(null);
        setViewError(err instanceof Error ? err.message : '获取日志内容失败');
      } finally {
        if (!cancelled) setViewLoading(false);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [instanceId, selectedId, viewNonce, refreshRevision]);

  // Refresh the tail without pulling someone reading older lines to the bottom.
  useEffect(() => {
    const viewport = viewerEndRef.current?.parentElement;
    if (following.current && viewport && !window.getSelection()?.toString()) viewport.scrollTop = viewport.scrollHeight;
  }, [lines]);

  const viewerOpen = selectedId !== null;

  const selectedRun = runs?.find((run) => run.id === selectedId) ?? null;

  return (
    <div className="flex flex-col gap-4" data-testid="logs-panel">
      {(!embedded || !viewerOpen) && (
      <div className="mc-panel-sub p-4 sm:p-5">
        <div className="flex items-center justify-between gap-2 flex-wrap mb-4">
          <div className="flex items-center gap-2">
            <ScrollText size={16} className="text-[#8fdf76]" />
            <h3 className="font-pixel text-xs text-[#e5c158]">运行日志</h3>
            {runs && (
              <span className="text-[9px] font-pixel bg-[#121411] text-[#717d6b] px-1.5 py-0.5 border border-black">
                {runs.length} 次运行
              </span>
            )}
            {retention !== null && (
              <span className="text-[9px] font-mono-code text-[#717d6b]">保留 {retention} 份</span>
            )}
          </div>
          <button
            type="button"
            onClick={refreshList}
            disabled={listLoading}
            className="mc-btn mc-btn-gray text-[9px] py-1.5 px-3 flex items-center gap-1.5 disabled:opacity-50"
          >
            {listLoading ? <Loader2 size={12} className="animate-spin" /> : <RefreshCw size={12} />}
            刷新
          </button>
        </div>

        {listError ? (
          <div className="border-2 border-black bg-[#1b1e19] px-3 py-3 flex items-center justify-between gap-2 flex-wrap text-[11px] font-mono-code text-[#f0b0b0]">
            <span className="flex items-center gap-2">
              <AlertTriangle size={14} className="text-[#ff6b6b]" /> 获取日志列表失败：{listError}
            </span>
            <button
              type="button"
              onClick={refreshList}
              disabled={listLoading}
              className="mc-btn mc-btn-gray text-[9px] py-1 px-2 disabled:opacity-50"
            >
              重试
            </button>
          </div>
        ) : listLoading && !runs ? (
          <div className="flex items-center gap-2 text-[11px] font-mono-code text-[#8e9988] py-8 justify-center">
            <Loader2 size={14} className="animate-spin" /> 正在获取日志列表…
          </div>
        ) : runs && runs.length > 0 ? (
          <ul className="flex flex-col gap-1.5" data-testid="logs-list">
            {runs.map((run) => {
              const isSelected = run.id === selectedId;
              return (
                <li key={run.id} className="flex flex-wrap items-center gap-1">
                  <button
                    type="button"
                    onClick={() => {
                      if (run.id === selectedId) return;
                      setLines(null);
                      following.current = true;
                      setSelectedId(run.id);
                    }}
                    className={`flex-1 min-w-0 text-left mc-panel-sub border-2 px-3 py-2 flex items-center justify-between gap-3 transition-colors ${
                      isSelected
                        ? 'border-[#55ff55] bg-[#273521]'
                        : 'border-black hover:border-[#384234] hover:bg-[#252b22]'
                    }`}
                  >
                    <div className="flex items-center gap-2 min-w-0">
                      <FileText size={13} className={isSelected ? 'text-[#55ff55]' : 'text-[#7d8679]'} />
                      <span className="text-[11px] font-mono-code text-[#e2e8dd] flex items-center gap-1">
                        <Clock size={10} className="text-[#717d6b]" />
                        {formatStartTime(run.started_at_ms)}
                      </span>
                      {run.current && (
                        <span className="text-[9px] font-pixel border border-[#2b5924] bg-[#183014] text-[#55ff55] px-1.5 py-0.5">
                          当前
                        </span>
                      )}
                    </div>
                    <div className="flex items-center gap-2 shrink-0 text-[10px] font-mono-code text-[#8e9988]">
                      <HardDrive size={11} className="text-[#717d6b]" />
                      {formatBytes(run.size_bytes)}
                      <ChevronRight size={12} className={isSelected ? 'text-[#55ff55]' : 'text-[#5a6355]'} />
                    </div>
                  </button>
                  {manageRuns && <>
                    <a href={`${base}/${encodeURIComponent(run.id)}/download`} download={`${run.id}.log`} aria-label={`下载运行日志 ${run.id}`} title="下载完整日志" className="mc-btn mc-btn-gray !p-2"><Download size={14} /></a>
                    <button type="button" disabled={run.current || listLoading} aria-label={`删除运行日志 ${run.id}`} title={run.current ? '不能删除当前运行日志' : '删除运行日志'} className="mc-btn mc-btn-gray !p-2 disabled:opacity-40" onClick={() => setDeleteRun(run)}><Trash2 size={14} /></button>
                  </>}
                </li>
              );
            })}
          </ul>
        ) : (
          <div className="text-center text-[#5f6958] py-12 italic text-xs font-mono-code" data-testid="logs-empty">
            尚无历史日志
          </div>
        )}
      </div>
      )}

      {deleteRun && <ConfirmHistoryDelete title="删除运行日志" url={`${base}/${encodeURIComponent(deleteRun.id)}`} onClose={() => setDeleteRun(null)} onDone={() => {
        if (selectedId === deleteRun.id) closeViewer();
        setRuns(previous => previous?.filter(run => run.id !== deleteRun.id) ?? null);
        setDeleteRun(null); refreshList();
      }}>永久删除 {formatStartTime(deleteRun.started_at_ms)} 的运行日志（{deleteRun.id}）？此操作无法撤销。</ConfirmHistoryDelete>}

      {/* Modal log viewer */}
      {viewerOpen && (
        <RunLogFrame embedded={embedded} onClose={closeViewer}>
          <div ref={viewer} data-testid="log-viewer" className="flex h-[70dvh] min-h-0 flex-col border-2 border-black bg-[#242823]">
            <div className="bg-[#1b1e19] px-3 py-2 border-b-2 border-black flex items-center justify-between gap-2 shrink-0">
              <div className="flex items-center gap-2 min-w-0">
                <FileClock size={14} className="text-[#55ff55] shrink-0" />
                <span className="text-xs text-[#9eb590] shrink-0">运行日志</span>
                <div className="min-w-0">
                  <div className="flex items-center gap-2 flex-wrap text-[10px] font-mono-code text-[#8e9988] mt-0.5">
                    {selectedRun ? (
                      <>
                        <span className="flex items-center gap-1">
                          <Clock size={10} className="text-[#717d6b]" />
                          {formatStartTime(selectedRun.started_at_ms)}
                        </span>
                        <span className="flex items-center gap-1">
                          <HardDrive size={11} className="text-[#717d6b]" />
                          {formatBytes(selectedRun.size_bytes)}
                        </span>
                        {selectedRun.current && (
                          <span className="text-[9px] font-pixel border border-[#2b5924] bg-[#183014] text-[#55ff55] px-1.5 py-0.5">
                            当前
                          </span>
                        )}
                      </>
                    ) : (
                      <span className="truncate" title={selectedId ?? undefined}>
                        {selectedId}
                      </span>
                    )}
                  </div>
                </div>
              </div>
              <div className="flex items-center gap-1.5 shrink-0">
                {embedded && (!focusedLogId || !!onLogFocusHandled) && <button type="button" className="mc-btn mc-btn-gray !text-[9px] !py-1 !px-2" onClick={closeViewer}>返回列表</button>}
                <button
                  type="button"
                  onClick={refreshView}
                  disabled={viewLoading}
                  className="mc-btn mc-btn-gray text-[9px] py-1 px-2.5 flex items-center gap-1.5 disabled:opacity-50"
                >
                  {viewLoading ? <Loader2 size={11} className="animate-spin" /> : <RefreshCw size={11} />}
                  刷新
                </button>
                <LogFullscreen target={viewer} />
              </div>
            </div>

            {truncated && (
              <div className="shrink-0 px-3 py-1.5 bg-[#2a2410] border-b-2 border-black text-[10px] font-mono-code text-[#e5c158]">
                日志已截断，仅显示末尾内容
              </div>
            )}

            {viewError ? (
              <div className="flex-1 min-h-0 px-3 py-4 text-[11px] font-mono-code text-[#f0b0b0] flex items-center gap-2">
                <AlertTriangle size={14} className="text-[#ff6b6b]" /> 获取日志内容失败：{viewError}
              </div>
            ) : viewLoading && !lines ? (
              <div className="flex-1 min-h-0 px-3 py-8 flex items-center gap-2 text-[11px] font-mono-code text-[#8e9988] justify-center">
                <Loader2 size={14} className="animate-spin" /> 正在获取日志内容…
              </div>
            ) : lines && lines.length > 0 ? (
              <div onScroll={event => { const node = event.currentTarget; following.current = node.scrollHeight - node.scrollTop - node.clientHeight < 32; }} className="mc-log-output flex-1 min-h-0 overflow-y-auto overscroll-contain mc-scrollbar bg-[#0c0e0b] p-3 font-mono-code text-[12px] leading-relaxed flex flex-col gap-0.5 select-text">
                {lines.map((line, index) => {
                  const level = inferLevel(line);
                  return (
                    <div key={index} className="flex items-start gap-2 hover:bg-[#151913] px-1 py-0.5">
                      <span className="text-[#4a5245] shrink-0 select-none">
                        {String(index + 1).padStart(4, ' ')}
                      </span>
                      <span className={`break-all whitespace-pre-wrap ${LEVEL_STYLES[level]}`}>{line}</span>
                    </div>
                  );
                })}
                <div ref={viewerEndRef} />
              </div>
            ) : (
              <div className="flex-1 min-h-0 px-3 py-8 text-center text-[#5f6958] italic text-xs font-mono-code">
                该日志文件为空
              </div>
            )}
          </div>
        </RunLogFrame>
      )}
    </div>
  );
};
