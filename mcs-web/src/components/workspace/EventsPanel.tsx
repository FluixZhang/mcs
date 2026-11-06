import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  AlertTriangle,
  Archive,
  ChevronRight,
  Clock,
  Download,
  FileText,
  History,
  Loader2,
  Play,
  RefreshCw,
  RotateCcw,
  ScanSearch,
  Square,
  Trash2,
  Wrench,
  X,
} from 'lucide-react';
import type { LucideIcon } from 'lucide-react';

/** One row of `GET /api/instances/:id/events`. */
export interface InstanceEvent {
  id: number;
  kind: string;
  /** Raw stored timestamp; may be a zero-padded epoch-millis string. */
  created_at: string;
  /** Numeric epoch millis when the backend could parse `created_at`; else null. */
  created_at_ms: number | null;
  log_id: string | null;
  /** `scan` marks a scan log (`mod-scans/:scan_id/log`); absent/null = run log. */
  log_kind: string | null;
  message: string;
  details: Record<string, unknown> | null;
}

interface KindVisual {
  label: string;
  icon: LucideIcon;
  /** Text-colour utility for the label. */
  text: string;
  /** Border + background + text utilities for the icon bubble. */
  chip: string;
}

/**
 * Canonical kind → label / icon / colour map. `crash` is red, `start`/`install`
 * green, `stop` neutral and `recover` amber; the remaining kinds use a sensible
 * palette consistent with the rest of the workspace.
 */
const KIND_VISUALS: Record<string, KindVisual> = {
  start: {
    label: '启动',
    icon: Play,
    text: 'text-[#55ff55]',
    chip: 'border-[#2b5924] bg-[#183014] text-[#55ff55]',
  },
  stop: {
    label: '停止',
    icon: Square,
    text: 'text-[#8e9988]',
    chip: 'border-[#252a21] bg-[#151813] text-[#8e9988]',
  },
  crash: {
    label: '崩溃',
    icon: AlertTriangle,
    text: 'text-[#ff6b6b]',
    chip: 'border-[#5c1f1f] bg-[#2a1212] text-[#ff6b6b]',
  },
  recover: {
    label: '恢复',
    icon: RotateCcw,
    text: 'text-[#e5c158]',
    chip: 'border-[#7a5a1a] bg-[#2e2410] text-[#e5c158]',
  },
  install: {
    label: '安装',
    icon: Download,
    text: 'text-[#55ff55]',
    chip: 'border-[#2b5924] bg-[#183014] text-[#55ff55]',
  },
  backup: {
    label: '备份',
    icon: Archive,
    text: 'text-[#8fdf76]',
    chip: 'border-[#2b5924] bg-[#183014] text-[#8fdf76]',
  },
  rollback: {
    label: '回滚',
    icon: RotateCcw,
    text: 'text-[#e5c158]',
    chip: 'border-[#7a5a1a] bg-[#2e2410] text-[#e5c158]',
  },
  bridge_install: {
    label: '桥接安装',
    icon: Wrench,
    text: 'text-[#55ff55]',
    chip: 'border-[#2b5924] bg-[#183014] text-[#55ff55]',
  },
  bridge_uninstall: {
    label: '桥接卸载',
    icon: Trash2,
    text: 'text-[#8e9988]',
    chip: 'border-[#252a21] bg-[#151813] text-[#8e9988]',
  },
  mod_scan: {
    label: '模组扫描',
    icon: ScanSearch,
    text: 'text-[#7fd8ee]',
    chip: 'border-[#2b4a59] bg-[#14242a] text-[#7fd8ee]',
  },
  mod_refresh: {
    label: '模组刷新',
    icon: RefreshCw,
    text: 'text-[#8fdf76]',
    chip: 'border-[#2b5924] bg-[#183014] text-[#8fdf76]',
  },
};

const FALLBACK_VISUAL: KindVisual = {
  label: '事件',
  icon: History,
  text: 'text-[#a4ad9f]',
  chip: 'border-[#3b4238] bg-[#1b1e19] text-[#a4ad9f]',
};

interface EventsPanelProps {
  /** Selected instance id; changing it reloads the timeline. */
  instanceId: string;
  /** Backend run state; a change (start/stop/crash) reloads the timeline. */
  serverState: string;
  /** Jump to the run log referenced by an event (`查看该次日志`). */
  onOpenLog: (logId: string) => void;
}

const EVENTS_LIMIT = 100;

const pad2 = (n: number) => String(n).padStart(2, '0');

/** `YYYY-MM-DD HH:mm:ss` in the browser's LOCAL timezone. */
function formatLocalDateTime(date: Date): string {
  return `${date.getFullYear()}-${pad2(date.getMonth() + 1)}-${pad2(date.getDate())} ${pad2(
    date.getHours(),
  )}:${pad2(date.getMinutes())}:${pad2(date.getSeconds())}`;
}

/**
 * Epoch millis for an event: prefer the numeric `created_at_ms` the backend now
 * returns, otherwise treat an all-digits `created_at` (the stored zero-padded
 * epoch-millis string) as millis. Returns null when neither applies.
 */
function eventEpochMs(event: InstanceEvent): number | null {
  if (typeof event.created_at_ms === 'number' && Number.isFinite(event.created_at_ms)) {
    return event.created_at_ms;
  }
  const raw = event.created_at.trim();
  if (raw !== '' && /^\d+$/.test(raw)) {
    const ms = Number(raw);
    if (Number.isFinite(ms)) return ms;
  }
  return null;
}

/**
 * Renders an event time in the browser's LOCAL timezone — never a raw epoch or
 * `Invalid Date`. Prefers `created_at_ms` / a numeric `created_at`, then falls
 * back to parsing `created_at` as a date string.
 */
function formatEventTimestamp(event: InstanceEvent): string {
  const ms = eventEpochMs(event);
  if (ms !== null) {
    const date = new Date(ms);
    if (!Number.isNaN(date.getTime())) return formatLocalDateTime(date);
  }
  const raw = event.created_at.trim();
  if (raw !== '') {
    const date = new Date(raw);
    if (!Number.isNaN(date.getTime())) return formatLocalDateTime(date);
  }
  return '—';
}

/** Renders an arbitrary `details` value compactly without fabricating anything. */
function formatDetailValue(value: unknown): string {
  if (value === null) return 'null';
  if (typeof value === 'string') return value;
  if (typeof value === 'number' || typeof value === 'boolean') return String(value);
  try {
    return JSON.stringify(value);
  } catch {
    return String(value);
  }
}

/** Defensively coerces one raw event row; returns null when it has no usable id. */
function normalizeEvent(raw: unknown): InstanceEvent | null {
  if (!raw || typeof raw !== 'object') return null;
  const record = raw as Record<string, unknown>;
  const id = typeof record.id === 'number' ? record.id : Number(record.id);
  if (!Number.isFinite(id)) return null;
  let created_at_ms: number | null = null;
  if (typeof record.created_at_ms === 'number' && Number.isFinite(record.created_at_ms)) {
    created_at_ms = record.created_at_ms;
  } else if (typeof record.created_at_ms === 'string' && record.created_at_ms.trim() !== '') {
    const parsed = Number(record.created_at_ms);
    if (Number.isFinite(parsed)) created_at_ms = parsed;
  }
  const details =
    record.details && typeof record.details === 'object' && !Array.isArray(record.details)
      ? (record.details as Record<string, unknown>)
      : null;
  return {
    id,
    kind: typeof record.kind === 'string' ? record.kind : '',
    created_at: typeof record.created_at === 'string' ? record.created_at : '',
    created_at_ms,
    log_id: typeof record.log_id === 'string' && record.log_id ? record.log_id : null,
    log_kind:
      typeof record.log_kind === 'string' && record.log_kind
        ? record.log_kind
        : typeof details?.log_kind === 'string' && details.log_kind
          ? details.log_kind
          : null,
    message: typeof record.message === 'string' ? record.message : '',
    details,
  };
}

// --- Scan events & scan log -------------------------------------------------

/** Kinds whose `log_id` is a scan id (never an MC run log). */
const SCAN_EVENT_KINDS = new Set(['mod_scan', 'mod_refresh']);

/**
 * A scan event routes its `log_id` (= `scan_id`) to the scan-log endpoint. This
 * is signalled by the event kind and/or the explicit `log_kind: "scan"` marker.
 */
function isScanEvent(event: InstanceEvent): boolean {
  return SCAN_EVENT_KINDS.has(event.kind) || event.log_kind === 'scan';
}

const SCAN_COUNT_LABELS: Record<string, string> = {
  new: '新增',
  changed: '更新',
  moved: '移动',
  missing: '缺失',
  hash_same: '触碰未变',
  parse_errors: '解析错误',
  enriched: '富化',
  assets: '图标',
  unstable: '不稳定',
};

/** Compact, honest one-line count summary for a `mod_scan`/`mod_refresh` event. */
function scanCountsSummary(details: Record<string, unknown> | null): string | null {
  if (!details) return null;
  const counts = details.counts;
  if (!counts || typeof counts !== 'object' || Array.isArray(counts)) {
    return typeof details.error === 'string' && details.error ? `错误：${details.error}` : null;
  }
  const record = counts as Record<string, unknown>;
  const shown: string[] = [];
  for (const key of ['new', 'changed', 'moved', 'missing', 'parse_errors']) {
    const value = record[key];
    if (typeof value === 'number' && Number.isFinite(value) && (value > 0 || key !== 'parse_errors')) {
      shown.push(`${SCAN_COUNT_LABELS[key] ?? key} ${value}`);
    }
  }
  return shown.length > 0 ? shown.join(' · ') : null;
}

/** A scan log as served by `GET /api/instances/:id/mod-scans/:scan_id/log`. */
interface ScanLogResult {
  lines: string[];
  truncated: boolean;
  sizeBytes: number | null;
}

const SCAN_MODE_LABELS: Record<string, string> = {
  incremental: '增量',
  full: '全量',
  refresh: '单模组刷新',
};

/** Chinese label for a scan mode; unknown values stay hidden. */
function scanModeLabel(mode: unknown): string {
  if (typeof mode !== 'string') return '';
  return SCAN_MODE_LABELS[mode.trim().toLowerCase()] ?? '';
}

/**
 * The one real scan-log endpoint (scanner-events contract). A `mod_scan` /
 * `mod_refresh` event carries `log_kind: "scan"` and a scan `log_id` (the
 * `scan_id`); its log is served here and must NEVER be routed to the MC
 * run-log API (`onOpenLog`).
 */
const SCAN_LOG_TAIL = 2000;

function scanLogUrl(instanceId: string, scanId: string): string {
  return `/api/instances/${encodeURIComponent(instanceId)}/mod-scans/${encodeURIComponent(
    scanId,
  )}/log?tail=${SCAN_LOG_TAIL}`;
}

/** Reads `message`/`error`/`detail` out of a JSON error body. */
function readBodyMessage(body: unknown): string | null {
  if (body && typeof body === 'object') {
    const record = body as Record<string, unknown>;
    for (const key of ['message', 'error', 'detail'] as const) {
      const value = record[key];
      if (typeof value === 'string' && value.trim()) return value;
    }
  }
  return null;
}

/** Coerces the scan-log response (`{ scan_id, lines, truncated, size_bytes }`). */
function coerceScanLog(body: unknown): ScanLogResult {
  if (typeof body === 'string') return { lines: body.split('\n'), truncated: false, sizeBytes: null };
  if (body && typeof body === 'object' && !Array.isArray(body)) {
    const record = body as Record<string, unknown>;
    const sizeBytes =
      typeof record.size_bytes === 'number' && Number.isFinite(record.size_bytes)
        ? record.size_bytes
        : null;
    if (Array.isArray(record.lines)) {
      return {
        lines: record.lines.filter((line): line is string => typeof line === 'string'),
        truncated: record.truncated === true,
        sizeBytes,
      };
    }
    if (typeof record.content === 'string') {
      return { lines: record.content.split('\n'), truncated: record.truncated === true, sizeBytes };
    }
    if (typeof record.log === 'string') {
      return { lines: record.log.split('\n'), truncated: record.truncated === true, sizeBytes };
    }
  }
  throw new Error('服务端返回的扫描日志格式无法识别');
}

/**
 * Fetches a scan log from the one real endpoint. When the event already embeds
 * the log (as `log_lines` or a `log` string), that is used directly.
 */
async function fetchScanLog(
  instanceId: string,
  scanId: string,
  details: Record<string, unknown> | null,
  signal: AbortSignal,
): Promise<ScanLogResult> {
  const inline = extractInlineScanLog(details);
  if (inline) return inline;

  let response: Response;
  try {
    response = await fetch(scanLogUrl(instanceId, scanId), {
      method: 'GET',
      headers: { Accept: 'application/json' },
      credentials: 'include', signal,
    });
  } catch (err) {
    throw new Error(err instanceof Error ? `网络异常：${err.message}` : '网络异常');
  }
  if (!response.ok) {
    const text = await response.text().catch(() => '');
    let parsed: unknown = null;
    try {
      parsed = JSON.parse(text);
    } catch {
      parsed = null;
    }
    throw new Error(readBodyMessage(parsed) || `HTTP ${response.status}`);
  }
  const contentType = response.headers.get('content-type') ?? '';
  if (contentType.includes('application/json')) {
    const body: unknown = await response.json().catch(() => null);
    return coerceScanLog(body);
  }
  return { lines: (await response.text()).split('\n'), truncated: false, sizeBytes: null };
}

/** An embedded scan log inside event `details`, when the backend provides one. */
function extractInlineScanLog(details: Record<string, unknown> | null): ScanLogResult | null {
  if (!details) return null;
  if (Array.isArray(details.log_lines)) {
    return {
      lines: details.log_lines.filter((line): line is string => typeof line === 'string'),
      truncated: details.truncated === true,
      sizeBytes: null,
    };
  }
  if (typeof details.log === 'string') {
    return { lines: details.log.split('\n'), truncated: details.truncated === true, sizeBytes: null };
  }
  return null;
}

/**
 * Instance event timeline (`GET /api/instances/:id/events`). Renders only what the
 * backend returns — never fabricates events — and surfaces server errors verbatim.
 */
export const EventsPanel: React.FC<EventsPanelProps> = ({ instanceId, serverState, onOpenLog }) => {
  const [events, setEvents] = useState<InstanceEvent[] | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [reloadNonce, setReloadNonce] = useState(0);

  // Scan log viewer: independent of the MC run-log path (`onOpenLog`).
  const [scanLog, setScanLog] = useState<{
    id: string;
    lines: string[];
    truncated: boolean;
    sizeBytes: number | null;
    loading: boolean;
  } | null>(null);
  const [scanLogError, setScanLogError] = useState<string | null>(null);

  const scanLogAbortRef = useRef<AbortController | null>(null);
  const scanLogRequestRef = useRef(0);
  const instanceRef = useRef(instanceId);
  instanceRef.current = instanceId;
  const refresh = useCallback(() => setReloadNonce((n) => n + 1), []);

  const closeScanLog = useCallback(() => {
    scanLogAbortRef.current?.abort();
    scanLogRequestRef.current += 1;
    setScanLog(null);
    setScanLogError(null);
  }, []);

  const openScanLog = useCallback(
    async (scanId: string, details: Record<string, unknown> | null) => {
      scanLogAbortRef.current?.abort();
      const controller = new AbortController();
      scanLogAbortRef.current = controller;
      const request = ++scanLogRequestRef.current;
      const current = () => !controller.signal.aborted && request === scanLogRequestRef.current && instanceId === instanceRef.current;
      setScanLogError(null);
      setScanLog({ id: scanId, lines: [], truncated: false, sizeBytes: null, loading: true });
      try {
        const result = await fetchScanLog(instanceId, scanId, details, controller.signal);
        if (!current()) return;
        setScanLog({
          id: scanId,
          lines: result.lines,
          truncated: result.truncated,
          sizeBytes: result.sizeBytes,
          loading: false,
        });
      } catch (err) {
        if (!current()) return;
        setScanLog(null);
        setScanLogError(err instanceof Error ? err.message : '无法读取扫描日志');
      }
    },
    [instanceId],
  );

  // Close the scan-log viewer when the instance changes, and on Escape while open.
  useEffect(() => {
    closeScanLog();
    return () => { scanLogAbortRef.current?.abort(); scanLogRequestRef.current += 1; };
  }, [instanceId, closeScanLog]);

  useEffect(() => {
    if (!scanLog) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        closeScanLog();
      }
    };
    document.addEventListener('keydown', onKeyDown);
    return () => document.removeEventListener('keydown', onKeyDown);
  }, [scanLog, closeScanLog]);

  // Reload on instance change, on run-state change (start/stop/crash) and on demand.
  useEffect(() => {
    if (!instanceId) {
      setEvents(null);
      setError(null);
      return;
    }
    let cancelled = false;
    const controller = new AbortController();
    setEvents(null);
    setLoading(true);
    setError(null);
    (async () => {
      try {
        const res = await fetch(
          `/api/instances/${encodeURIComponent(instanceId)}/events?limit=${EVENTS_LIMIT}`,
          { credentials: 'include', signal: controller.signal },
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
        const rows = Array.isArray((data as { events?: unknown })?.events)
          ? ((data as { events: unknown[] }).events)
          : [];
        setEvents(
          rows
            .map(normalizeEvent)
            .filter((event): event is InstanceEvent => event !== null),
        );
      } catch (err) {
        if (cancelled) return;
        setEvents(null);
        setError(err instanceof Error ? err.message : '获取事件失败');
      } finally {
        if (!cancelled) setLoading(false);
      }
    })();
    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [instanceId, serverState, reloadNonce]);

  return (
    <div className="mc-panel p-4 sm:p-5" data-testid="events-panel">
      <div className="flex items-center justify-between gap-2 flex-wrap mb-4">
        <div className="flex items-center gap-2">
          <History size={16} className="text-[#8fdf76]" />
          <h2 className="font-pixel text-sm text-[#e5c158]">事件</h2>
          {events && (
            <span className="text-[9px] font-pixel bg-[#121411] text-[#717d6b] px-1.5 py-0.5 border border-black">
              {events.length} 条
            </span>
          )}
        </div>
        <button
          type="button"
          onClick={refresh}
          disabled={loading}
          className="mc-btn mc-btn-gray text-[9px] py-1.5 px-3 flex items-center gap-1.5 disabled:opacity-50"
        >
          {loading ? <Loader2 size={12} className="animate-spin" /> : <RefreshCw size={12} />}
          刷新
        </button>
      </div>

      {error ? (
        <div className="border-2 border-black bg-[#1b1e19] px-3 py-3 flex items-center justify-between gap-2 flex-wrap text-[11px] font-mono-code text-[#f0b0b0]">
          <span className="flex items-center gap-2">
            <AlertTriangle size={14} className="text-[#ff6b6b]" /> 获取事件失败：{error}
          </span>
          <button
            type="button"
            onClick={refresh}
            disabled={loading}
            className="mc-btn mc-btn-gray text-[9px] py-1 px-2 disabled:opacity-50"
          >
            重试
          </button>
        </div>
      ) : loading && !events ? (
        <div className="flex items-center gap-2 text-[11px] font-mono-code text-[#8e9988] py-8 justify-center">
          <Loader2 size={14} className="animate-spin" /> 正在获取事件记录…
        </div>
      ) : events && events.length > 0 ? (
        <ol className="flex flex-col gap-2" data-testid="events-timeline">
          {events.map((event) => {
            const visual = KIND_VISUALS[event.kind] ?? { ...FALLBACK_VISUAL, label: event.kind || FALLBACK_VISUAL.label };
            const Icon = visual.icon;
            const detailEntries = event.details ? Object.entries(event.details) : [];
            const isCrash = event.kind === 'crash';
            const isScan = isScanEvent(event);
            const countsSummary = isScan ? scanCountsSummary(event.details) : null;
            const modeLabel = isScan ? scanModeLabel(event.details?.mode) : '';
            const timestamp = formatEventTimestamp(event);
            return (
              <li
                key={event.id}
                data-kind={event.kind}
                data-log-kind={event.log_kind ?? undefined}
                className={`mc-panel-sub border-2 flex gap-3 p-3 ${
                  isCrash ? 'border-[#5c1f1f]' : 'border-black'
                }`}
              >
                <div className={`shrink-0 w-8 h-8 grid place-items-center border-2 ${visual.chip}`}>
                  <Icon size={15} />
                </div>
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-2 flex-wrap">
                    <span className={`font-pixel text-[10px] ${visual.text}`}>{visual.label}</span>
                    <span
                      className="text-[10px] font-mono-code text-[#717d6b] flex items-center gap-1"
                      title={timestamp}
                    >
                      <Clock size={10} />
                      {timestamp}
                    </span>
                  </div>

                  {event.message && (
                    <p className="text-[11px] font-mono-code text-[#d3d9ce] mt-1.5 break-words leading-relaxed">
                      {event.message}
                    </p>
                  )}

                  {isScan ? (
                    (countsSummary || modeLabel) && (
                      <div
                        data-testid="scan-counts"
                        className="mt-1.5 flex flex-wrap items-center gap-x-2 gap-y-1 text-[10px] font-mono-code"
                      >
                        {modeLabel && (
                          <span className="border border-[#2b4a59] bg-[#14242a] text-[#7fd8ee] px-1 py-0.5">
                            {modeLabel}
                          </span>
                        )}
                        {countsSummary && <span className="text-[#b8c2b3]">{countsSummary}</span>}
                      </div>
                    )
                  ) : detailEntries.length > 0 ? (
                    <dl className="mt-1.5 flex flex-wrap gap-x-3 gap-y-1 text-[10px] font-mono-code">
                      {detailEntries.map(([key, value]) => (
                        <div key={key} className="flex items-baseline gap-1 min-w-0">
                          <dt className="text-[#717d6b]">{key}</dt>
                          <dd className="text-[#b8c2b3] break-all">{formatDetailValue(value)}</dd>
                        </div>
                      ))}
                    </dl>
                  ) : null}

                  {event.log_id && isScan && (
                    <button
                      type="button"
                      data-testid="open-scan-log"
                      onClick={() => void openScanLog(event.log_id as string, event.details)}
                      className="mc-btn mc-btn-gray text-[9px] py-1 px-2.5 mt-2 flex items-center gap-1"
                      title={`查看扫描日志 ${event.log_id}`}
                    >
                      查看扫描日志 <ChevronRight size={11} />
                    </button>
                  )}

                  {event.log_id && !isScan && (
                    <button
                      type="button"
                      onClick={() => onOpenLog(event.log_id as string)}
                      className={`${isCrash ? 'mc-btn mc-btn-red' : 'mc-btn mc-btn-gray'} text-[9px] py-1 px-2.5 mt-2 flex items-center gap-1`}
                      title={`查看日志 ${event.log_id}`}
                    >
                      查看该次日志 <ChevronRight size={11} />
                    </button>
                  )}
                </div>
              </li>
            );
          })}
        </ol>
      ) : (
        <div className="text-center text-[#5f6958] py-12 italic text-xs font-mono-code" data-testid="events-empty">
          暂无事件记录
        </div>
      )}

      {scanLogError && (
        <div
          data-testid="scan-log-error"
          className="mt-3 flex items-center justify-between gap-2 border-2 border-[#6b2b2b] bg-[#241717] px-3 py-2 text-[11px] font-mono-code text-[#f0b0b0]"
        >
          <span className="flex items-center gap-2 min-w-0">
            <AlertTriangle size={13} className="shrink-0 text-[#ff6b6b]" />
            <span className="break-words">读取扫描日志失败：{scanLogError}</span>
          </span>
          <button
            type="button"
            onClick={() => setScanLogError(null)}
            className="mc-btn mc-btn-gray text-[9px] py-1 px-2 shrink-0"
          >
            关闭
          </button>
        </div>
      )}

      {/* Scan log viewer (readable monospace). This is intentionally separate
          from the MC run-log viewer (`onOpenLog`); scan logs live under
          `logs/scans/` and are fetched from the events agent's scan-log API. */}
      {scanLog && (
        <div
          className="fixed inset-0 z-50 bg-black/75 flex items-center justify-center p-4"
          onClick={closeScanLog}
        >
          <div
            role="dialog"
            aria-modal="true"
            aria-labelledby="scan-log-title"
            data-testid="scan-log-dialog"
            onClick={(event) => event.stopPropagation()}
            className="mc-panel w-full max-w-3xl max-h-[85vh] flex flex-col bg-[#141613] border-4 border-black text-[#e8ece1]"
          >
            <div className="bg-[#171a15] px-4 py-3 border-b-2 border-black flex items-center justify-between gap-3 shrink-0">
              <div className="flex items-center gap-2 min-w-0">
                <FileText size={15} className="text-[#7fd8ee] shrink-0" />
                <div className="min-w-0">
                  <div id="scan-log-title" className="font-pixel text-xs text-[#e5c158]">
                    扫描日志
                  </div>
                  <div className="text-[10px] font-mono-code text-[#8e9988] break-all">{scanLog.id}</div>
                </div>
              </div>
              <button
                type="button"
                onClick={closeScanLog}
                aria-label="关闭扫描日志"
                className="p-1.5 text-[#97a391] hover:text-white hover:bg-[#2b3327] border border-transparent hover:border-black transition-colors shrink-0"
              >
                <X size={16} />
              </button>
            </div>
            <div className="flex-1 min-h-0 overflow-auto mc-scrollbar p-3">
              {scanLog.loading ? (
                <div className="flex items-center gap-2 text-[11px] font-mono-code text-[#8e9988] py-8 justify-center">
                  <Loader2 size={14} className="animate-spin" /> 正在读取扫描日志…
                </div>
              ) : (
                <pre
                  data-testid="scan-log-body"
                  className="text-[11px] font-mono-code text-[#cdd6c6] whitespace-pre-wrap break-words leading-relaxed m-0"
                >
                  {scanLog.lines.join('\n') || '（空日志）'}
                </pre>
              )}
            </div>
            {scanLog.truncated && (
              <div className="px-4 py-2 border-t-2 border-black bg-[#241f10] text-[10px] font-mono-code text-[#e5c158] shrink-0">
                日志过大，仅显示末尾部分。
              </div>
            )}
            {scanLog.sizeBytes !== null && !scanLog.loading && (
              <div className="px-4 py-1.5 border-t border-black bg-[#121411] text-[9px] font-mono-code text-[#717d6b] shrink-0">
                日志大小 {scanLog.sizeBytes} 字节
              </div>
            )}
          </div>
        </div>
      )}
    </div>
  );
};
