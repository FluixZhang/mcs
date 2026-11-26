import { useEffect, useRef, useState } from 'react';
import { CheckCircle2, Loader2, RefreshCw } from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog';

export type ChunkRenderActionProps = {
  instanceId: string;
  dimension: string;
  cx: number;
  cz: number;
  onRendered?: () => void;
};

type CommandResult = {
  success: boolean;
  output: string[];
  output_truncated?: boolean;
  result?: number | null;
};

const RADIUS_OPTIONS = [
  { value: 16, label: '当前区块 (16格)' },
  { value: 64, label: '周边区域 (64格)' },
  { value: 128, label: '较大范围 (128格)' },
] as const;

const RENDER_FINISHED_RE = /finished rendering map for|rendering map for .* has been/i;

function isCommandResult(value: unknown): value is CommandResult {
  if (!value || typeof value !== 'object') return false;
  const r = value as Partial<CommandResult>;
  return typeof r.success === 'boolean' && Array.isArray(r.output) &&
    r.output.every(line => typeof line === 'string') &&
    (r.output_truncated === undefined || typeof r.output_truncated === 'boolean') &&
    (r.result == null || Number.isInteger(r.result));
}

export function ChunkRenderAction(props: ChunkRenderActionProps) {
  // Confirmation and replies belong to one target, even if selection changes mid-request.
  return <SelectedChunkAction key={JSON.stringify([props.instanceId, props.dimension, props.cx, props.cz])} {...props} />;
}

// The console stream starts with historical `snapshot` lines. Only `lines` frames
// are incremental. A second snapshot means a different server run.
async function watchProgress(base: string, signal: AbortSignal,
  append: (lines: string[]) => void, stopped: (reason: string) => void, onFinished?: () => void) {
  let socket: WebSocket;
  try {
    socket = new WebSocket(`${location.protocol === 'https:' ? 'wss:' : 'ws:'}//${location.host}${base}/console/stream`);
  } catch {
    stopped('控制台日志流不可用。');
    return;
  }
  await new Promise<void>(ready => {
    let snapshot = false;
    // Give the server a chance to establish its tail offset before the POST,
    // but never require the optional console feed in order to send the command.
    const handshake = window.setTimeout(ready, 750);
    const timeout = window.setTimeout(() => finish('已结束日志观察。'), 120_000);
    const abort = () => finish('');
    function finish(reason: string) {
      window.clearTimeout(handshake);
      window.clearTimeout(timeout);
      signal.removeEventListener('abort', abort);
      socket.onmessage = socket.onclose = socket.onerror = null;
      socket.close();
      if (reason) stopped(reason);
      ready();
    }
    signal.addEventListener('abort', abort, { once: true });
    socket.onclose = socket.onerror = () => finish('控制台日志流已断开。');
    socket.onmessage = event => {
      let frame;
      try { frame = JSON.parse(event.data); } catch { return; }
      if (frame?.type === 'snapshot') {
        if (snapshot) finish('运行日志已切换，已停止观察。');
        snapshot = true;
        ready();
      } else if (frame?.type === 'lines' && Array.isArray(frame.lines)) {
        const lines: string[] = [];
        let completed = false;
        for (const raw of frame.lines) {
          if (typeof raw !== 'string') continue;
          const line = raw.slice(0, 1024);
          if (/\bsquaremap\b|started radius map render|finished rendering map for|rendering map for .* has been|world: .*chunks: .*elapsed: .*eta:/i.test(line)) {
            lines.push(line);
            if (lines.length > 30) lines.shift();
            if (RENDER_FINISHED_RE.test(line)) completed = true;
          }
        }
        if (lines.length) append(lines);
        if (completed) onFinished?.();
      }
    };
  });
}

function SelectedChunkAction(props: ChunkRenderActionProps) {
  const [open, setOpen] = useState(false);
  return <>
    <button type="button" className="ui-btn ui-btn-sm mc-btn-cyan" onClick={() => setOpen(true)}>
      <RefreshCw size={13} aria-hidden="true" />
      重新渲染区块
    </button>
    {open && <RenderDialog {...props} close={() => setOpen(false)} />}
  </>;
}

function RenderDialog({ instanceId, dimension, cx, cz, onRendered, close }: ChunkRenderActionProps & { close: () => void }) {
  const [radius, setRadius] = useState<number>(16);
  const [sent, setSent] = useState(false);
  const [reply, setReply] = useState<CommandResult | null>(null);
  const [error, setError] = useState('');
  const [lines, setLines] = useState<string[]>([]);
  const [streamEnd, setStreamEnd] = useState('');
  const [tilesRefreshed, setTilesRefreshed] = useState(false);
  const request = useRef<AbortController | null>(null);
  const timers = useRef<number[]>([]);
  const onRenderedRef = useRef(onRendered);
  onRenderedRef.current = onRendered;

  const scheduleTileRefresh = (delayMs: number) => {
    const id = window.setTimeout(() => {
      onRenderedRef.current?.();
      setTilesRefreshed(true);
    }, delayMs);
    timers.current.push(id);
  };

  useEffect(() => () => {
    request.current?.abort();
    timers.current.forEach(id => window.clearTimeout(id));
  }, []);

  const handleClose = () => {
    if (reply?.success) onRenderedRef.current?.();
    close();
  };

  async function submit() {
    if (request.current) return;
    const controller = new AbortController();
    request.current = controller;
    const { signal } = controller;
    setSent(true);
    const base = `/api/instances/${encodeURIComponent(instanceId)}`;
    try {
      await watchProgress(
        base,
        signal,
        more => setLines(old => [...old, ...more].slice(-30)),
        setStreamEnd,
        () => scheduleTileRefresh(600),
      );
      if (signal.aborted) return;
      const payload = radius === 16 ? { dimension, cx, cz } : { dimension, cx, cz, radius };
      const res = await fetch(`${base}/world/render-chunk`, {
        method: 'POST', credentials: 'same-origin', signal,
        headers: { 'Content-Type': 'application/json', 'X-MCS-Request': '1' },
        body: JSON.stringify(payload),
      });
      const body = await res.json().catch(() => null);
      if (!res.ok) throw new Error(typeof body?.message === 'string' ? body.message : `请求失败（HTTP ${res.status}）`);
      if (!isCommandResult(body)) throw new Error('无法读取 Bridge 命令回执，请检查服务端控制台。');
      if (!signal.aborted) {
        setReply(body);
        if (body.success) scheduleTileRefresh(1800);
      }
    } catch (e) {
      if (!signal.aborted) setError(e instanceof Error ? e.message : '未收到命令回执，请检查服务端控制台。');
    }
  }

  return <WorkspaceDialog compact title="重新渲染区块" onClose={handleClose} footer={<>
    <button type="button" className="ui-btn" onClick={handleClose}>{sent ? '关闭' : '取消'}</button>
    {sent && reply?.success && (
      <button
        type="button"
        className="ui-btn mc-btn-cyan"
        onClick={() => {
          onRenderedRef.current?.();
          setTilesRefreshed(true);
        }}
      >
        <RefreshCw size={14} />刷新贴图
      </button>
    )}
    {!sent && <button type="button" className="ui-btn mc-btn-green" onClick={() => void submit()}>确认渲染</button>}
  </>}>
    <div className="space-y-3">
      <div className="flex items-center justify-between gap-2 border border-black bg-[#151813] px-3 py-2 text-xs">
        <span className="text-[#8e9988]">目标区块</span>
        <code className="font-mono-code text-[#e5c158]">{dimension} ({cx}, {cz})</code>
      </div>
      {!sent ? (
        <div className="space-y-2">
          <label className="mc-form-label">渲染范围</label>
          <div className="grid grid-cols-3 gap-1.5" role="radiogroup" aria-label="渲染范围">
            {RADIUS_OPTIONS.map(opt => (
              <button
                key={opt.value}
                type="button"
                role="radio"
                aria-checked={radius === opt.value}
                onClick={() => setRadius(opt.value)}
                className={`ui-btn ui-btn-sm ${radius === opt.value ? 'mc-btn-toggle-active' : ''}`}
              >
                {opt.label}
              </button>
            ))}
          </div>
          <p className="text-xs text-[#8e9988]">通过 Bridge 触发 squaremap 重绘，完成后将自动刷新贴图。</p>
        </div>
      ) : (
        <div className="space-y-3">
          <div className="space-y-1.5">
            <div className="flex items-center justify-between text-xs font-semibold text-[#cdd6c6]">
              <span>Bridge 命令回执</span>
              {tilesRefreshed && (
                <span className="mc-pill mc-pill-success">
                  <CheckCircle2 size={11} />贴图已刷新
                </span>
              )}
            </div>
            {error ? (
              <p role="alert" className="border border-[#6b2828] bg-[#2a1414] p-2.5 text-xs text-[#ffb0b0]">{error}</p>
            ) : reply ? (
              <div role={reply.success ? 'status' : 'alert'} className={`border p-2.5 text-xs space-y-1 ${reply.success ? 'border-[#2d5a2b] bg-[#142614] text-[#c8edb6]' : 'border-[#6b2828] bg-[#2a1414] text-[#ffb0b0]'}`}>
                <p className="font-medium">{reply.success ? '渲染命令已执行' : '命令执行失败'}</p>
                {reply.result != null && <p className="font-mono-code text-[11px] opacity-85">返回值：{reply.result}</p>}
                {reply.output.length > 0 && <pre className="whitespace-pre-wrap break-words font-mono-code text-[11px] mt-1">{reply.output.join('\n')}</pre>}
                {reply.output_truncated && <p className="text-[11px] text-[#e5c158]">输出已截断</p>}
              </div>
            ) : (
              <p role="status" className="flex items-center gap-2 text-xs text-[#8e9988]">
                <Loader2 size={13} className="animate-spin text-[#5fd4f0]" />等待命令回执…
              </p>
            )}
          </div>
          <details className="mc-disclosure border border-black bg-[#141712] p-2.5" open={lines.length > 0}>
            <summary className="text-xs text-[#a4ad9f] hover:text-white">
              <span>squaremap 日志 {lines.length > 0 ? `(${lines.length})` : ''}</span>
            </summary>
            <div className="mt-2">
              {lines.length ? (
                <pre className="max-h-36 overflow-auto mc-scrollbar whitespace-pre-wrap break-words font-mono-code text-[11px] text-[#cad8c2]">{lines.join('\n')}</pre>
              ) : (
                <p className="text-[11px] text-[#7f8a78]">暂无新增日志</p>
              )}
              {streamEnd && <p role="status" className="mt-1 text-[11px] text-[#8e9988]">{streamEnd}</p>}
            </div>
          </details>
        </div>
      )}
    </div>
  </WorkspaceDialog>;
}
