import React, { useCallback, useEffect, useState } from 'react';
import {
  AlertTriangle,
  Archive,
  ChevronRight,
  Clock,
  Download,
  History,
  Loader2,
  Play,
  RefreshCw,
  RotateCcw,
  Square,
  Trash2,
  Wrench,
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
    message: typeof record.message === 'string' ? record.message : '',
    details,
  };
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

  const refresh = useCallback(() => setReloadNonce((n) => n + 1), []);

  // Reload on instance change, on run-state change (start/stop/crash) and on demand.
  useEffect(() => {
    if (!instanceId) {
      setEvents(null);
      setError(null);
      return;
    }
    let cancelled = false;
    setLoading(true);
    setError(null);
    (async () => {
      try {
        const res = await fetch(
          `/api/instances/${encodeURIComponent(instanceId)}/events?limit=${EVENTS_LIMIT}`,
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
            const timestamp = formatEventTimestamp(event);
            return (
              <li
                key={event.id}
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

                  {detailEntries.length > 0 && (
                    <dl className="mt-1.5 flex flex-wrap gap-x-3 gap-y-1 text-[10px] font-mono-code">
                      {detailEntries.map(([key, value]) => (
                        <div key={key} className="flex items-baseline gap-1 min-w-0">
                          <dt className="text-[#717d6b]">{key}</dt>
                          <dd className="text-[#b8c2b3] break-all">{formatDetailValue(value)}</dd>
                        </div>
                      ))}
                    </dl>
                  )}

                  {event.log_id && (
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
    </div>
  );
};
