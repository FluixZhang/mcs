import React, { useEffect, useRef, useState } from 'react';
import { formatInstanceError } from '../../utils/instance-errors';
import { AlertTriangle, Terminal } from 'lucide-react';

export interface ConsoleLog {
  id: number;
  time: string;
  level: string;
  msg: string;
}

interface ConsolePanelProps {
  /** Selected instance id; changing it restarts the console feed. */
  instanceId: string;
  instanceName: string;
  serverState: 'RUNNING' | 'STOPPED' | 'STARTING' | 'STOPPING' | 'CRASHED';
  onOpenLog?: (logId: string) => void;
  /** Whether the console tab is currently visible; streaming stops when false. */
  isActive: boolean;
}

const TAIL_LIMIT = 500;
const MAX_RENDERED_LINES = 2000;
const POLL_INTERVAL_MS = 2000;
const MAX_RECONNECT_DELAY_MS = 30000;

type StreamMessage =
  | { type: 'snapshot'; lines?: string[]; state?: string; log_id?: string | null; last_error?: string | null }
  | { type: 'lines'; lines?: string[] }
  | { type: 'state'; state?: string; log_id?: string | null; last_error?: string | null };

/** One `GET .../console/complete` candidate; `[start,end)` is a buffer range. */
interface CompletionSuggestion {
  text: string;
  start: number;
  end: number;
  tooltip: string | null;
}

/** An open candidate popup: the base buffer plus the highlighted candidate. */
interface ActiveCompletion {
  /** Buffer that produced the candidates; the range splice is applied to it. */
  base: string;
  suggestions: CompletionSuggestion[];
  /** Index of the currently highlighted candidate. */
  index: number;
}

const nowTime = (): string => new Date().toTimeString().split(' ')[0];

/** Infer a coarse log level from common Minecraft/Log4j prefixes. */
const inferLevel = (line: string): string => {
  const upper = line.toUpperCase();
  if (/\b(FATAL|ERROR|SEVERE)\b/.test(upper)) return 'ERROR';
  if (/\b(WARN|WARNING)\b/.test(upper)) return 'WARN';
  if (/\bDEBUG\b/.test(upper)) return 'DEBUG';
  return 'INFO';
};

const extractTime = (line: string): string => {
  const match = line.match(/^\[(\d{2}:\d{2}:\d{2})\]/);
  return match ? match[1] : nowTime();
};

const classify = (raw: string): Omit<ConsoleLog, 'id'> => ({
  time: extractTime(raw),
  level: inferLevel(raw),
  msg: raw,
});

/**
 * Validate the completion payload against the request buffer. Only candidates
 * whose `[start,end)` range lies inside the buffer are kept, so a malformed or
 * stale response can never splice garbage into the input.
 */
const parseSuggestions = (data: unknown, bufferLength: number): CompletionSuggestion[] => {
  if (!data || typeof data !== 'object') return [];
  const raw = (data as { suggestions?: unknown }).suggestions;
  if (!Array.isArray(raw)) return [];
  const out: CompletionSuggestion[] = [];
  for (const item of raw) {
    if (!item || typeof item !== 'object') continue;
    const { text, start, end, tooltip } = item as Record<string, unknown>;
    if (typeof text !== 'string') continue;
    if (typeof start !== 'number' || !Number.isInteger(start)) continue;
    if (typeof end !== 'number' || !Number.isInteger(end)) continue;
    if (start < 0 || end < start || end > bufferLength) continue;
    out.push({ text, start, end, tooltip: typeof tooltip === 'string' ? tooltip : null });
  }
  return out;
};

/** Real console view: live server output + stdin command input. */
export const ConsolePanel: React.FC<ConsolePanelProps> = ({
  instanceId,
  instanceName,
  serverState,
  isActive,
  onOpenLog,
}) => {
  const logEndRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const nextIdRef = useRef(1);
  // One ref per rendered candidate row, so the keyboard can scroll the
  // highlighted row into view inside the popup list (the scroll container).
  const candidateRefs = useRef<Array<HTMLDivElement | null>>([]);
  // Set when the highlight moves via the keyboard (Tab/Shift+Tab/Up/Down) so
  // the scroll-into-view effect fires for keyboard only, never for hover.
  const keyboardNavRef = useRef(false);
  const [logs, setLogs] = useState<ConsoleLog[]>([]);
  const [consoleInput, setConsoleInput] = useState('');
  const [running, setRunning] = useState(serverState === 'RUNNING');
  const [error, setError] = useState<string | null>(null);
  const [lastError, setLastError] = useState<string | null>(null);
  const [logId, setLogId] = useState<string | null>(null);
  // Completion status: `true` once the backend reported 409 (no mc-bridge);
  // cached so Tab never re-hits the endpoint for every keystroke.
  const [completionUnsupported, setCompletionUnsupported] = useState(false);
  // Open candidate popup (multiple suggestions); null when closed.
  const [completion, setCompletion] = useState<ActiveCompletion | null>(null);

  const makeLog = (raw: string): ConsoleLog => ({
    id: nextIdRef.current++,
    ...classify(raw),
  });

  const replaceLogs = (lines: string[]) => {
    const capped = lines.slice(-MAX_RENDERED_LINES);
    setLogs(capped.map((line) => makeLog(line)));
  };

  const appendLogs = (lines: string[]) => {
    if (!lines.length) return;
    setLogs((prev) => {
      const next = [...prev, ...lines.map((line) => makeLog(line))];
      return next.length > MAX_RENDERED_LINES ? next.slice(next.length - MAX_RENDERED_LINES) : next;
    });
  };

  // Keep the local running flag in sync with the app-level instance state.
  useEffect(() => {
    setRunning(serverState === 'RUNNING');
  }, [serverState]);

  // A finished run stays visible until a new run snapshot replaces it.
  // Process exit must not erase the evidence needed to diagnose the failure.

  // Reset the console whenever a different instance is selected.
  useEffect(() => {
    setLogs([]);
    setConsoleInput('');
    setError(null);
    setLastError(null);
    setLogId(null);
    setCompletion(null);
    nextIdRef.current = 1;
  }, [instanceId]);

  // A different instance, or a start/stop transition, invalidates the cached
  // completion capability: re-probe the endpoint instead of assuming 409.
  useEffect(() => {
    setCompletionUnsupported(false);
    setCompletion(null);
  }, [instanceId, running]);

  // Fetch the tail once, then open the live WebSocket; fall back to polling.
  useEffect(() => {
    if (!isActive || !instanceId) return;

    let cancelled = false;
    let socket: WebSocket | null = null;
    let pollTimer: number | null = null;
    let reconnectTimer: number | null = null;
    let attempt = 0;

    const stopPolling = () => {
      if (pollTimer !== null) {
        window.clearInterval(pollTimer);
        pollTimer = null;
      }
    };

    const fetchTail = async () => {
      try {
        const res = await fetch(
          `/api/instances/${encodeURIComponent(instanceId)}/console?tail=${TAIL_LIMIT}`,
          { credentials: 'include' },
        );
        if (!res.ok || cancelled) return;
        const data = await res.json();
        if (cancelled) return;
        replaceLogs(Array.isArray(data?.lines) ? data.lines : []);
        if (typeof data?.state === 'string') setRunning(data.state === 'running');
        setLastError(formatInstanceError(data?.last_error));
        setLogId(typeof data?.log_id === 'string' ? data.log_id : null);
      } catch {
        /* transient network error: keep the lines we already have */
      }
    };

    const startPolling = () => {
      if (pollTimer !== null || cancelled) return;
      void fetchTail();
      pollTimer = window.setInterval(() => {
        void fetchTail();
      }, POLL_INTERVAL_MS);
    };

    const scheduleReconnect = () => {
      if (cancelled) return;
      attempt += 1;
      if (attempt >= 3) startPolling();
      const delay = Math.min(MAX_RECONNECT_DELAY_MS, 500 * 2 ** (attempt - 1));
      reconnectTimer = window.setTimeout(connect, delay);
    };

    const connect = () => {
      if (cancelled) return;
      const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
      const url = `${proto}//${window.location.host}/api/instances/${encodeURIComponent(instanceId)}/console/stream`;
      try {
        socket = new WebSocket(url);
      } catch {
        scheduleReconnect();
        return;
      }

      socket.onopen = () => {
        attempt = 0;
        stopPolling();
      };

      socket.onmessage = (event) => {
        let msg: StreamMessage;
        try {
          msg = JSON.parse(String(event.data)) as StreamMessage;
        } catch {
          return;
        }
        if (msg.type === 'snapshot') {
          replaceLogs(Array.isArray(msg.lines) ? msg.lines : []);
          setLastError(formatInstanceError(msg.last_error));
          setLogId(msg.log_id ?? null);
          if (typeof msg.state === 'string') setRunning(msg.state === 'running');
        } else if (msg.type === 'lines') {
          if (Array.isArray(msg.lines)) appendLogs(msg.lines);
        } else if (msg.type === 'state') {
          if (typeof msg.state === 'string') {
            setRunning(msg.state === 'running');
            setLastError(formatInstanceError(msg.last_error));
            if (msg.log_id !== undefined) setLogId(msg.log_id);
          }
        }
      };

      socket.onerror = () => {
        // A close event follows; reconnection/fallback is handled there.
      };

      socket.onclose = () => {
        socket = null;
        scheduleReconnect();
      };
    };

    void fetchTail().finally(() => {
      if (!cancelled) connect();
    });

    return () => {
      cancelled = true;
      stopPolling();
      if (reconnectTimer !== null) window.clearTimeout(reconnectTimer);
      if (socket) {
        socket.onopen = null;
        socket.onmessage = null;
        socket.onerror = null;
        socket.onclose = null;
        socket.close();
        socket = null;
      }
    };
  }, [isActive, instanceId]);

  // Auto-scroll to the newest line.
  useEffect(() => {
    const viewport = logEndRef.current?.parentElement;
    if (viewport && !window.getSelection()?.toString()) viewport.scrollTop = viewport.scrollHeight;
  }, [logs]);

  const handleSend = async (command: string) => {
    const trimmed = command.trim();
    if (!trimmed) return;
    // Sending ends any open completion popup.
    setCompletion(null);
    // The server console expects BARE commands: strip exactly one leading '/'
    // so both `/say hi` and `say hi` reach stdin as `say hi`.
    const bare = trimmed.startsWith('/') ? trimmed.slice(1) : trimmed;
    if (!bare) return;
    if (!running) {
      setError('实例未运行，指令未发送。');
      return;
    }
    setError(null);
    try {
      const res = await fetch(`/api/instances/${encodeURIComponent(instanceId)}/console`, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          Origin: window.location.origin,
          'X-MCS-Request': '1',
        },
        credentials: 'include',
        body: JSON.stringify({ command: bare }),
      });
      if (res.ok) {
        // Only real server output is shown; never echo the local input.
        setConsoleInput('');
      } else if (res.status === 409) {
        setError('实例未运行（409），指令未发送。');
      } else {
        const body = await res.json().catch(() => ({}));
        setError(`发送失败: ${body?.message || res.statusText || res.status}`);
      }
    } catch (e) {
      setError(`网络异常: ${e instanceof Error ? e.message : String(e)}`);
    }
  };

  /**
   * Splice a candidate's `[start,end)` range into the base buffer and move the
   * caret to the end of the inserted text (keeps input in sync with the popup).
   */
  const applyCandidate = (base: string, suggestion: CompletionSuggestion) => {
    const next = base.slice(0, suggestion.start) + suggestion.text + base.slice(suggestion.end);
    setConsoleInput(next);
    const caret = suggestion.start + suggestion.text.length;
    // Wait for React to commit the new value before placing the caret.
    window.requestAnimationFrame(() => {
      const el = inputRef.current;
      if (!el) return;
      el.focus();
      el.setSelectionRange(caret, caret);
    });
  };

  /**
   * Ask the backend to complete the current buffer. 200 returns candidates:
   * a single one is inserted directly, several open the candidate popup. 409
   * means completion is unsupported (no mc-bridge) and is cached so we do not
   * spam the endpoint. Every other outcome (400/404/network/empty) is silent —
   * no candidates, no error text.
   */
  const requestCompletion = async () => {
    if (!running || completionUnsupported) return;
    const buffer = consoleInput;
    const cursor = buffer.length;
    try {
      const res = await fetch(
        `/api/instances/${encodeURIComponent(instanceId)}/console/complete?buffer=${encodeURIComponent(
          buffer,
        )}&cursor=${cursor}`,
        { credentials: 'include' },
      );
      if (res.status === 409) {
        setCompletionUnsupported(true);
        return;
      }
      if (!res.ok) return;
      const data = await res.json().catch(() => null);
      const suggestions = parseSuggestions(data, buffer.length);
      if (!suggestions.length) return;
      if (suggestions.length === 1) {
        // A lone suggestion is inserted directly, like a real console.
        setCompletion(null);
        applyCandidate(buffer, suggestions[0]);
        return;
      }
      setCompletion({ base: buffer, suggestions, index: 0 });
      applyCandidate(buffer, suggestions[0]);
    } catch {
      /* network failure: completion is silently unavailable */
    }
  };

  /** Cycle the highlighted candidate (wrapping) and sync the input to it. */
  const cycleCompletion = (direction: number) => {
    if (!completion) return;
    const count = completion.suggestions.length;
    const index = (completion.index + direction + count) % count;
    keyboardNavRef.current = true;
    applyCandidate(completion.base, completion.suggestions[index]);
    setCompletion({ ...completion, index });
  };

  // After a keyboard-driven highlight change, bring the highlighted row into
  // view. `block: 'nearest'` scrolls the popup list (its scroll container) the
  // minimal amount; the page scroll position is restored so the whole page
  // never jumps.
  useEffect(() => {
    if (!completion || !keyboardNavRef.current) return;
    keyboardNavRef.current = false;
    const row = candidateRefs.current[completion.index];
    if (!row) return;
    const pageX = window.scrollX;
    const pageY = window.scrollY;
    row.scrollIntoView({ block: 'nearest' });
    if (window.scrollX !== pageX || window.scrollY !== pageY) {
      window.scrollTo(pageX, pageY);
    }
  }, [completion]);

  /** Accept a candidate (click), keeping the input in sync, then close. */
  const acceptCandidate = (index: number) => {
    if (!completion) return;
    applyCandidate(completion.base, completion.suggestions[index]);
    setCompletion(null);
  };

  /** Highlight a candidate (hover) and keep the input in sync with it. */
  const highlightCandidate = (index: number) => {
    if (!completion || index === completion.index) return;
    applyCandidate(completion.base, completion.suggestions[index]);
    setCompletion({ ...completion, index });
  };

  const handleInputChange = (value: string) => {
    setConsoleInput(value);
    // Typing invalidates the open candidates: a fresh Tab re-requests them.
    setCompletion(null);
  };

  const handleKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    // With the candidate popup open: Tab/Shift+Tab and Up/Down cycle (wrapping),
    // Enter accepts, Escape closes without sending. Arrow keys are intercepted
    // only here, so with the popup closed they keep their default caret moves.
    if (completion) {
      if (event.key === 'Tab') {
        event.preventDefault();
        cycleCompletion(event.shiftKey ? -1 : 1);
        return;
      }
      if (event.key === 'ArrowDown') {
        event.preventDefault();
        cycleCompletion(1);
        return;
      }
      if (event.key === 'ArrowUp') {
        event.preventDefault();
        cycleCompletion(-1);
        return;
      }
      if (event.key === 'Enter') {
        event.preventDefault();
        setCompletion(null);
        return;
      }
      if (event.key === 'Escape') {
        event.preventDefault();
        setCompletion(null);
        return;
      }
      return;
    }
    if (event.key !== 'Tab') return;
    // Never let Tab move focus away from the console input.
    event.preventDefault();
    void requestCompletion();
  };

  const placeholder = !running
    ? '服务器未运行，请先启动实例后再输入指令'
    : completionUnsupported
    ? '输入服务端指令（无需 /，当前无 Tab 补全）'
    : '输入服务端指令（无需 /，支持 Tab 补全）';
  const inputTitle = !running
    ? '服务器未运行，请先启动实例'
    : completionUnsupported
    ? 'Tab 补全不可用（需连接 mc-bridge 桥接模组）'
    : '按 Tab 键自动补全指令（需桥接模组）';
  const sendDisabledReason = !running ? '服务器未运行，无法发送指令' : !consoleInput.trim() ? '请输入服务端指令' : '';

  return (
    <div className="mc-panel h-full min-h-0 flex flex-col">
      <header className="ui-page-header">
        <h2 className="ui-panel-title min-w-0"><Terminal size={18} className="shrink-0" /><span className="truncate">{instanceName} - LOGS</span></h2>
        <button
          type="button"
          onClick={() => setLogs([])}
          disabled={logs.length === 0}
          title={logs.length === 0 ? '当前暂无控制台输出' : '清空当前屏幕输出'}
          className="ui-btn"
        >
          清屏
        </button>
      </header>

      {!running && (
        <div className={`px-3 py-2 border-b border-black text-[11px] font-mono-code ${lastError ? 'bg-[#2a1212] text-[#ffb0b0]' : 'bg-[#1b1e19] text-[#b9c2b4]'}`}>
          <div>{lastError || (serverState === 'CRASHED' ? '服务端进程异常退出，请查看下方保留的输出。' : '当前没有可接收指令的进程；下方为最近一次运行日志。')}</div>
          <div className="mt-1 flex items-center gap-3 text-[10px]">
            <span>{logId ? `运行日志：${logId}` : '尚无运行日志'}</span>
            {logId && onOpenLog && <button type="button" className="underline hover:text-white" onClick={() => onOpenLog(logId)}>查看该次完整日志</button>}
          </div>
        </div>
      )}
      <div className="mc-log-output flex-1 min-h-0 bg-[#0c0e0b] p-3 font-mono-code text-[12px] overflow-y-auto mc-scrollbar flex flex-col gap-1 leading-relaxed border-b-2 border-black select-text">
        {logs.length > 0 ? (
          logs.map((log) => {
            let colorClass = 'text-[#b9c2b4]';
            if (log.level === 'WARN') colorClass = 'text-[#ffaa00]';
            if (log.level === 'ERROR') colorClass = 'text-[#ff5555] font-bold';

            return (
              <div key={log.id} className="flex items-start gap-2 hover:bg-[#151913] px-1 py-0.5">
                <span className="text-[#5a6355] shrink-0">[{log.time}]</span>
                <span
                  className={`px-1 text-[10px] font-pixel shrink-0 ${
                    log.level === 'WARN'
                      ? 'bg-[#402a00] text-[#ffaa00]'
                      : log.level === 'ERROR'
                      ? 'bg-[#400000] text-[#ff5555]'
                      : 'bg-[#1a2118] text-[#6eb553]'
                  }`}
                >
                  {log.level}
                </span>
                <span className={`break-all ${colorClass}`}>{log.msg}</span>
              </div>
            );
          })
        ) : (
          <div className="text-center text-[#555f4f] py-12 italic text-xs">
            {running
              ? '尚无控制台输出。启动服务器后，日志将实时显示在这里。'
              : '服务器未运行，启动实例后日志将实时显示在这里。'}
          </div>
        )}
        <div ref={logEndRef} />
      </div>

      {error && (
        <div className="shrink-0 px-3 py-1.5 bg-[#2a1414] border-b-2 border-black text-[11px] font-mono-code text-[#ff8888] flex items-center gap-2">
          <AlertTriangle size={12} className="shrink-0" />
          <span>{error}</span>
        </div>
      )}

      <form
        onSubmit={(e) => {
          e.preventDefault();
          void handleSend(consoleInput);
        }}
        className="p-2 bg-[#20241e] shrink-0 flex flex-col gap-1"
      >
        <div className="relative flex items-center gap-2">
          {completion && completion.suggestions.length > 1 && (
            <div
              role="listbox"
              aria-label="补全候选"
              className="absolute bottom-full left-0 mb-1 z-30 w-full max-w-[480px] max-h-48 overflow-y-auto mc-scrollbar mc-panel-sub"
            >
              {completion.suggestions.map((s, i) => (
                <div
                  key={`${s.start}:${s.end}:${s.text}:${i}`}
                  ref={(el) => {
                    candidateRefs.current[i] = el;
                  }}
                  role="option"
                  aria-selected={i === completion.index}
                  onMouseDown={(e) => {
                    // Keep focus on the input; do not let blur close the list.
                    e.preventDefault();
                    acceptCandidate(i);
                  }}
                  onMouseEnter={() => highlightCandidate(i)}
                  className={`px-2 py-1 flex items-center gap-2 cursor-pointer text-xs font-mono-code border-b border-[#10120f] last:border-b-0 ${
                    i === completion.index
                      ? 'bg-[#2f5623] text-[#f1f3ec]'
                      : 'text-[#b9c2b4] hover:bg-[#20241e]'
                  }`}
                >
                  <span className="flex-1 min-w-0 truncate">{s.text}</span>
                  {s.tooltip && (
                    <span className="shrink-0 text-[10px] text-[#6b7565] text-right">
                      {s.tooltip}
                    </span>
                  )}
                </div>
              ))}
            </div>
          )}
          <div className="flex-1 min-w-0 flex items-center gap-2">
            <span
              aria-hidden="true"
              className="shrink-0 font-mono-code text-[#5fd4f0] font-bold text-sm select-none"
            >
              {'>'}
            </span>
            <input
              ref={inputRef}
              type="text"
              value={consoleInput}
              disabled={!running}
              title={inputTitle}
              onChange={(e) => handleInputChange(e.target.value)}
              onKeyDown={handleKeyDown}
              onBlur={() => setCompletion(null)}
              placeholder={placeholder}
              className="mc-input flex-1 min-w-0 py-2 px-3 text-xs bg-[#121411] text-[#f1f3ec] font-mono-code focus:outline-none focus:border-[#5fd4f0] disabled:opacity-50 disabled:cursor-not-allowed"
            />
          </div>
          <button
            type="submit"
            disabled={!running || !consoleInput.trim()}
            title={sendDisabledReason || '发送服务端指令'}
            className="mc-btn mc-btn-cyan text-xs px-5 disabled:opacity-50 disabled:cursor-not-allowed"
          >
            发送
          </button>
        </div>
      </form>
    </div>
  );
};
