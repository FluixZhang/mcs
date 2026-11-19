import React, { useEffect, useRef, useState } from 'react';
import { AlertTriangle, History, MessageSquare, RefreshCw, Send, Settings } from 'lucide-react';
import { MessageConfigDialog } from './gameMessages/MessageConfigDialog';
import { MessageRichText } from './gameMessages/MessageRichText';
import { messageDisplayText, messageDescription, MESSAGE_CAPABILITIES, messageSourceLabel, messageEndpoint, messageKindLabel, messageRequest, messageSendError, type MessageRun, parseMessageConfig, type MessageConfig } from './gameMessages/messageApi';
import { useGameMessages } from './gameMessages/useGameMessages';

function timeLabel(timestamp: number): string {
  const date = new Date(timestamp);
  return Number.isNaN(date.getTime()) ? '时间未知' : date.toLocaleString('zh-CN', { hour12: false });
}
function sizeLabel(size: number): string { return size < 1048576 ? `${(size / 1024).toFixed(1)} KiB` : `${(size / 1048576).toFixed(1)} MiB`; }

export function GameMessagesPanel({ instanceId, serverState, onManageBridge }: { instanceId: string; serverState: string; onManageBridge?: () => void }) {
  const [selectedRun, setSelectedRun] = useState<string | null>(null);
  const [pages, setPages] = useState([0]);
  const [revision, setRevision] = useState(0);
  const [runs, setRuns] = useState<MessageRun[]>([]);
  const [runsLoading, setRunsLoading] = useState(true);
  const [runsError, setRunsError] = useState('');
  const [config, setConfig] = useState<MessageConfig | null>(null);
  const [configError, setConfigError] = useState('');
  const [configOpen, setConfigOpen] = useState(false);
  const [draft, setDraft] = useState('');
  const [sending, setSending] = useState(false);
  const [sendError, setSendError] = useState('');
  const [notice, setNotice] = useState('');
  const [follow, setFollow] = useState(true);
  const viewport = useRef<HTMLDivElement>(null);
  const mounted = useRef(true);
  const sendController = useRef<AbortController | null>(null);
  const base = messageEndpoint(instanceId);
  const after = pages[pages.length - 1];
  const feed = useGameMessages(instanceId, selectedRun, after, revision);
  const realtime = selectedRun === null;
  const running = serverState.toUpperCase() === 'RUNNING';
  const supportedKinds = MESSAGE_CAPABILITIES.filter(([capability]) => feed.status?.capabilities?.includes(capability));
  const missingKinds = MESSAGE_CAPABILITIES.filter(([capability]) => !feed.status?.capabilities?.includes(capability));

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; sendController.current?.abort(); };
  }, []);
  useEffect(() => {
    const controller = new AbortController();
    setRunsLoading(true); setRunsError('');
    void messageRequest<{ runs: MessageRun[] }>(`${base}/runs`, { signal: controller.signal }).then(result => {
      if (controller.signal.aborted) return;
      if (!Array.isArray(result.runs) || result.runs.some(run => typeof run.run_id !== 'string' || typeof run.size_bytes !== 'number')) throw new Error('历史运行列表响应格式错误。');
      setRuns(result.runs);
    }).catch(reason => { if (!controller.signal.aborted) setRunsError(reason instanceof Error ? reason.message : '历史运行列表加载失败。'); })
      .finally(() => { if (!controller.signal.aborted) setRunsLoading(false); });
    return () => controller.abort();
  }, [base, revision, feed.status?.run_id]);
  useEffect(() => {
    const controller = new AbortController();
    setConfigError('');
    void messageRequest<MessageConfig>(`${base}/config`, { signal: controller.signal }).then(result => {
      if (controller.signal.aborted) return;
      setConfig(parseMessageConfig(result));
    }).catch(reason => { if (!controller.signal.aborted) setConfigError(reason instanceof Error ? reason.message : '设置加载失败。'); });
    return () => controller.abort();
  }, [base, revision]);
  useEffect(() => {
    if (realtime && follow && viewport.current && !window.getSelection()?.toString()) viewport.current.scrollTop = viewport.current.scrollHeight;
  }, [feed.rows, follow, realtime]);
  useEffect(() => { if (!realtime && viewport.current) viewport.current.scrollTop = 0; }, [feed.rows, realtime]);

  const select = (run: string | null) => { setSelectedRun(run); setPages([0]); setSendError(''); setNotice(''); };
  const saveConfig = async (next: MessageConfig) => {
    const response = await messageRequest<{ config: MessageConfig; effective: string }>(`${base}/config`, {
      method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(next),
    });
    if (mounted.current) { setConfig(parseMessageConfig(response.config)); setNotice('设置已保存；保留规则可能立即清理旧记录，批次设置在下次运行生效。'); setRevision(value => value + 1); }
  };
  const send = async (event: React.FormEvent) => {
    event.preventDefault();
    if (sending || !realtime || !running) return;
    const invalid = messageSendError(draft);
    if (invalid) { setSendError(invalid); return; }
    const controller = new AbortController();
    sendController.current = controller;
    setSending(true); setSendError(''); setNotice('');
    try {
      const result = await messageRequest<{ accepted: boolean }>(base, {
        method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ message: draft }), signal: controller.signal,
      });
      if (!mounted.current) return;
      if (result.accepted !== true) throw new Error('服务端未确认接收消息，请检查后重试。');
      setDraft(''); setNotice('消息已提交至服务器输入；是否实际广播以游戏内或捕获到的消息为准。');
    } catch (reason) {
      if (mounted.current) setSendError(reason instanceof Error ? reason.message : '发送失败，请重试。');
    } finally { if (mounted.current) setSending(false); }
  };

  return <section aria-label="游戏消息" className="mc-panel flex flex-col flex-1 min-h-0 min-w-0 overflow-y-auto lg:overflow-hidden bg-[#1f241d]">
    <header className="flex flex-wrap items-center justify-between gap-2 border-b-2 border-black bg-[#171a15] p-3 shrink-0">
      <h2 className="flex items-center gap-2 text-[#e5c158] font-bold"><MessageSquare size={18} />游戏消息</h2>
      <div className="flex items-center flex-wrap gap-2 text-xs">
        <span role="status" className="text-[#b7bdb0]">{feed.connection}</span>
        <button type="button" className="mc-btn mc-btn-gray !p-2" onClick={() => setRevision(value => value + 1)} aria-label="刷新游戏消息"><RefreshCw size={14} /></button>
        <button type="button" className="mc-btn mc-btn-gray flex items-center gap-1" disabled={!config} onClick={() => setConfigOpen(true)}><Settings size={14} />设置</button>
      </div>
    </header>
    <div className="flex flex-col lg:flex-row flex-1 min-h-0 min-w-0">
      <aside aria-label="消息运行列表" className="shrink-0 lg:w-60 border-b-2 lg:border-b-0 lg:border-l-2 lg:order-2 border-black bg-[#191d17] flex flex-col min-h-0">
        <button type="button" aria-pressed={realtime} onClick={() => select(null)} className={`m-2 p-2 text-sm text-left border-2 ${realtime ? 'border-[#87bf67] bg-[#2a3b22] text-[#d7edca]' : 'border-[#424a3b] text-[#c4cbbf]'}`}>
          <span className="flex items-center gap-2"><MessageSquare size={15} />实时消息</span>
          <span className="text-xs text-[#b7bdb0] block mt-1">跟随当前运行 · 窗口最多 1000 条</span>
        </button>
        <h3 className="flex gap-2 items-center px-3 py-2 text-xs text-[#b7bdb0]"><History size={14} />历史运行</h3>
        <div className="overflow-y-auto mc-scrollbar px-2 pb-2 max-h-36 lg:max-h-none lg:flex-1 space-y-1">
          {runsLoading && <p role="status" className="p-2 text-xs text-[#b7bdb0]">加载运行列表…</p>}
          {runsError && <p role="alert" className="p-2 text-xs text-[#ff9696] break-words">{runsError}</p>}
          {!runsLoading && !runsError && !runs.length && <p className="p-2 text-xs text-[#b7bdb0]">暂无已归档运行</p>}
          {runs.map(run => <button type="button" key={run.run_id} aria-pressed={selectedRun === run.run_id} onClick={() => select(run.run_id)} className={`w-full border p-2 text-left ${selectedRun === run.run_id ? 'border-[#87bf67] bg-[#2a3b22]' : 'border-[#414839] hover:bg-[#292f24]'}`}>
            <span className="text-xs text-[#e8ece1] break-all block">{run.run_id}</span>
            <span className="text-xs text-[#b7bdb0] block mt-1">{sizeLabel(run.size_bytes)}{run.run_id === feed.status?.run_id ? ' · 当前运行' : ''}</span>
          </button>)}
        </div>
      </aside>
      <div className="flex flex-col flex-1 min-w-0 min-h-0">
        <div className="px-3 py-2 border-b border-black text-xs space-y-2 shrink-0">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="text-[#c5cebe] break-all">{realtime ? '实时消息' : `历史记录 · 第 ${pages.length} 页`}{feed.runId ? ` / ${feed.runId}` : ''}</span>
            {realtime && <label className="flex items-center gap-2 text-[#c5cebe]"><input type="checkbox" checked={follow} onChange={event => setFollow(event.target.checked)} />跟随最新</label>}
          </div>
          {feed.status && (!feed.status.connected || !feed.status.supported) && <p className="text-[#e5c158] flex items-start gap-2"><AlertTriangle size={15} className="shrink-0" /><span>游戏消息捕获不可用：{!feed.status.connected ? 'Bridge 未连接或实例未运行。' : '当前 Bridge 不支持游戏消息，请升级支持此功能的 Bridge。'}历史归档仍可查看；此页不会从控制台日志猜测消息。</span></p>}
          {feed.status?.connected && <p className="text-[#b7bdb0]">当前运行已支持：{supportedKinds.map(([, label]) => label).join('、') || '暂无已声明的事件'}。{missingKinds.length > 0 && `部分能力不可用：${missingKinds.map(([, label]) => label).join('、')}。`}能力以当前 Bridge 握手为准，不同版本可能不同。</p>}
          {feed.status && (!feed.status.connected || missingKinds.length > 0) && <div className="text-[#b7bdb0] space-y-1">
            <p>请停止实例后，前往「首页」的桥接模组管理，安装或更换支持游戏消息的受管 Bridge 工件，再重新启动实例。请勿直接覆盖运行中的模组文件。</p>
            {onManageBridge && <button type="button" onClick={onManageBridge} className="mc-btn mc-btn-gray text-xs">前往首页管理 Bridge</button>}
          </div>}
          {realtime && feed.runId && !feed.status?.run_id && <p className="text-[#b7bdb0]">当前没有活跃运行，显示的是最近一次归档，并非新的实时消息。</p>}
          {feed.status?.storage_failed && <p role="alert" className="text-[#ff9696]">消息归档写入失败，记录可能不完整。</p>}
          {((realtime ? feed.status?.dropped : feed.batchDropped) ?? 0) > 0 && <p className="text-[#e5c158]">{realtime ? '当前运行' : '本页批次'}报告丢弃消息 {realtime ? feed.status?.dropped : feed.batchDropped} 条，记录不完整。</p>}
          {feed.error && <p role="alert" className="text-[#ff9696] break-words">{feed.error} 已显示的记录可能不是最新状态。</p>}
          {configError && <p role="alert" className="text-[#ff9696] break-words">设置读取失败：{configError}</p>}
        </div>
        <div ref={viewport} role="log" aria-label={realtime ? '实时游戏消息' : '历史游戏消息'} aria-live="off" aria-busy={feed.loading} tabIndex={0}
          onScroll={() => { const node = viewport.current; if (realtime && node && node.scrollHeight - node.scrollTop - node.clientHeight > 80) setFollow(false); }}
          className="flex-1 min-h-64 lg:min-h-0 overflow-y-auto mc-scrollbar bg-[#121510] p-3 space-y-2 text-sm">
          {feed.loading && <p role="status" className="text-[#b7bdb0]">加载消息…</p>}
          {!feed.loading && !feed.error && !feed.rows.length && <p className="text-[#b7bdb0]">{realtime ? '暂无捕获到的游戏消息。' : '此页没有消息。可返回上一页或选择其他运行。'}</p>}
          {feed.rows.map(message => <article key={message.key} className="border-b border-[#2e3528] pb-2 last:border-0">
            <div className="text-xs text-[#9eab94] flex flex-wrap gap-x-2 mb-1">
              <time>{timeLabel(message.timestamp_ms)}</time><span>{messageKindLabel(message.type)}</span>
              <span className={message.source === 'panel_accepted' ? 'text-[#e5c158]' : 'text-[#9eab94]'}>{messageSourceLabel(message.source)}</span>
              {message.player_name && <span className="text-[#a9da78] break-all">{message.player_name}</span>}
              {message.details?.truncated === true && <span className="text-[#e5c158]">内容已截断</span>}
            </div>
            <div className="text-[#e8ece1]"><MessageRichText component={messageDisplayText(message)} fallback={message.text} /></div>
            {messageDescription(message) && <p className="text-xs text-[#b7bdb0] mt-1"><MessageRichText component={messageDescription(message)} fallback="" /></p>}
          </article>)}
        </div>
        {!realtime && <nav aria-label="历史消息分页" className="p-3 flex flex-wrap items-center justify-between gap-2 border-t border-black text-xs shrink-0">
          <button type="button" className="mc-btn mc-btn-gray" disabled={feed.loading || pages.length <= 1} onClick={() => setPages(previous => previous.slice(0, -1))}>上一页</button>
          <span className="text-[#b7bdb0]">按批次从旧到新 · 本页 {feed.rows.length} 条</span>
          <button type="button" className="mc-btn mc-btn-gray" disabled={feed.loading || !!feed.error || !feed.hasMore || feed.nextAfter <= after} onClick={() => setPages(previous => [...previous, feed.nextAfter])}>下一页</button>
        </nav>}
        {realtime && <form onSubmit={send} className="p-3 border-t-2 border-black space-y-2 shrink-0">
          <label htmlFor="game-message-input" className="text-xs text-[#c5cebe] block">以服务器身份广播（say），不会执行输入中的命令</label>
          <div className="flex flex-wrap sm:flex-nowrap gap-2">
            <input id="game-message-input" className="mc-input flex-1 min-w-0 w-full text-sm" value={draft} disabled={sending || !running} onChange={event => setDraft(event.target.value)} placeholder={running ? '输入游戏消息…' : '服务器运行后可发送消息'} autoComplete="off" />
            <button type="submit" disabled={sending || !running || !draft.trim()} className="mc-btn mc-btn-green flex items-center gap-2 shrink-0"><Send size={14} />{sending ? '发送中…' : '发送'}</button>
          </div>
          <p className="text-xs text-[#9eab94]">{[...draft].length}/996 字符 · 仅提交服务器输入，实际广播不保证回执。</p>
          {sendError && <p role="alert" className="text-xs text-[#ff9696] break-words">{sendError}</p>}
        </form>}
        {notice && <p role="status" className="px-3 pb-3 text-xs text-[#a9da78] break-words shrink-0">{notice}</p>}
      </div>
    </div>
    {configOpen && config && <MessageConfigDialog config={config} onSave={saveConfig} onClose={() => setConfigOpen(false)} />}
  </section>;
}
