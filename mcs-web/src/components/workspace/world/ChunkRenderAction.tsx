import { useEffect, useRef, useState } from 'react';
import { WorkspaceDialog } from '../WorkspaceDialog';

export type ChunkRenderActionProps = {
  instanceId: string;
  dimension: string;
  cx: number;
  cz: number;
};

type CommandResult = {
  success: boolean;
  output: string[];
  output_truncated?: boolean;
  result?: number | null;
};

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
  append: (lines: string[]) => void, stopped: (reason: string) => void) {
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
    const timeout = window.setTimeout(() => finish('已结束两分钟的日志观察。'), 120_000);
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
        if (snapshot) finish('实例运行日志已切换，已停止观察。');
        snapshot = true;
        ready();
      } else if (frame?.type === 'lines' && Array.isArray(frame.lines)) {
        const lines: string[] = [];
        for (const raw of frame.lines) {
          if (typeof raw !== 'string') continue;
          const line = raw.slice(0, 1024);
          if (/\bsquaremap\b|started radius map render|finished rendering map for|rendering map for .* has been|world: .*chunks: .*elapsed: .*eta:/i.test(line)) {
            lines.push(line);
            if (lines.length > 30) lines.shift();
          }
        }
        if (lines.length) append(lines);
      }
    };
  });
}

function SelectedChunkAction(props: ChunkRenderActionProps) {
  const [open, setOpen] = useState(false);
  return <>
    <button type="button" className="mc-btn mc-btn-gray" onClick={() => setOpen(true)}>重新渲染区块</button>
    {open && <RenderDialog {...props} close={() => setOpen(false)} />}
  </>;
}

function RenderDialog({ instanceId, dimension, cx, cz, close }: ChunkRenderActionProps & { close: () => void }) {
  const [sent, setSent] = useState(false);
  const [reply, setReply] = useState<CommandResult | null>(null);
  const [error, setError] = useState('');
  const [lines, setLines] = useState<string[]>([]);
  const [streamEnd, setStreamEnd] = useState('');
  const request = useRef<AbortController | null>(null);
  useEffect(() => () => request.current?.abort(), []);

  async function submit() {
    if (request.current) return;
    const controller = new AbortController();
    request.current = controller;
    const { signal } = controller;
    setSent(true);
    const base = `/api/instances/${encodeURIComponent(instanceId)}`;
    try {
      await watchProgress(base, signal, more => setLines(old => [...old, ...more].slice(-30)), setStreamEnd);
      if (signal.aborted) return;
      const res = await fetch(`${base}/world/render-chunk`, {
        method: 'POST', credentials: 'same-origin', signal,
        headers: { 'Content-Type': 'application/json', 'X-MCS-Request': '1' },
        body: JSON.stringify({ dimension, cx, cz }),
      });
      const body = await res.json().catch(() => null);
      if (!res.ok) throw new Error(typeof body?.message === 'string' ? body.message : `请求失败（HTTP ${res.status}）`);
      if (!isCommandResult(body)) throw new Error('无法读取 Bridge 命令回执，请检查服务端控制台。');
      if (!signal.aborted) setReply(body);
    } catch (e) {
      if (!signal.aborted) setError(e instanceof Error ? e.message : '未收到命令回执，请检查服务端控制台。');
    }
  }

  return <WorkspaceDialog compact title="重新渲染区块" onClose={close} footer={<>
    <button type="button" className="ui-btn" onClick={close}>{sent ? '关闭' : '取消'}</button>
    {!sent && <button type="button" className="ui-btn" onClick={() => void submit()}>确认渲染</button>}
  </>}>
    <p>目标区块：<code>{dimension} ({cx}, {cz})</code></p>
    {!sent ? <p>通过 Bridge 请求 squaremap 重新渲染此区块？地图瓦片可能稍后才会更新。</p> : <>
      <h3>Bridge 命令回执</h3>
      {error ? <p role="alert">{error}</p> : reply ? <div role={reply.success ? 'status' : 'alert'}>
        <p>{reply.success ? 'Bridge 已执行命令；此回执不代表瓦片已更新。' : 'Bridge 报告命令执行失败。'}</p>
        {reply.result != null && <p>命令返回值：{reply.result}</p>}
        {reply.output.length > 0 ? <pre className="whitespace-pre-wrap break-words">{reply.output.join('\n')}</pre> : <p>无命令输出。</p>}
        {reply.output_truncated && <p>命令输出已截断。</p>}
      </div> : <p role="status">正在等待 Bridge 命令回执…</p>}
      <h3>squaremap 控制台日志</h3>
      <p className="file-hint">仅显示确认后新增的相关日志（最近 30 行），可能包含其他渲染任务。</p>
      {lines.length ? <pre className="whitespace-pre-wrap break-words">{lines.join('\n')}</pre> : <p>暂无相关日志。</p>}
      {streamEnd && <p role="status">{streamEnd}</p>}
    </>}
  </WorkspaceDialog>;
}
