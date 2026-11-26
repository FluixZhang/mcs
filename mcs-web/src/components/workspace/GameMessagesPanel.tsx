import React, { useEffect, useRef, useState } from 'react';
import { AlertTriangle, History, MessageSquare, RefreshCw, Send, Settings, Trash2 } from 'lucide-react';
import { WorkspaceDialog } from './WorkspaceDialog';
import { MessageConfigDialog } from './gameMessages/MessageConfigDialog';
import { MessageRichText } from './gameMessages/MessageRichText';
import { messageLine, messageViewRun, supportsMessageCapability, MESSAGE_CAPABILITIES, messageEndpoint, messageRequest, messageSendError, type MessageRun, parseMessageConfig, type MessageConfig } from './gameMessages/messageApi';
import { useGameMessages } from './gameMessages/useGameMessages';

function timeLabel(timestamp: number, clockOnly = false): string {
  const d = new Date(timestamp);
  if (!Number.isSafeInteger(timestamp) || Number.isNaN(d.getTime())) return '时间未知';
  const two = (value: number) => String(value).padStart(2, '0');
  const clock = `${two(d.getHours())}:${two(d.getMinutes())}:${two(d.getSeconds())}`;
  return clockOnly ? clock : `${d.getFullYear()}-${two(d.getMonth() + 1)}-${two(d.getDate())} ${clock}`;
}
function runTime(runId: string): string {
  const match = /^(\d+)(?:-\d+)?$/.exec(runId);
  return match ? timeLabel(Number(match[1])) : '时间未知';
}
function sizeLabel(size: number): string { return size < 1048576 ? `${(size / 1024).toFixed(1)} KiB` : `${(size / 1048576).toFixed(1)} MiB`; }

export function GameMessagesPanel({ instanceId, serverState }: { instanceId: string; serverState: string }) {
  const [pinnedRun, setPinnedRun] = useState<string | null>(null);
  const [revision, setRevision] = useState(0);
  const [runs, setRuns] = useState<MessageRun[]>([]);
  const [currentArchive, setCurrentArchive] = useState<string | null>(null);
  const [lastLiveRun, setLastLiveRun] = useState<string | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState('');
  const [detailsOpen, setDetailsOpen] = useState(false);
  const [installed, setInstalled] = useState<boolean | null>(null);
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
  const running = serverState.toUpperCase() === 'RUNNING';
  // An explicit archive selection survives server state changes. In automatic mode
  // follow live while running, and the newest entry in the (newest-first) index otherwise.
  const selectedRun = messageViewRun(running, pinnedRun, runs);
  const realtime = selectedRun === null;
  const archiveSize = selectedRun ? runs.find(run => run.run_id === selectedRun)?.size_bytes : undefined;
  const feed = useGameMessages(instanceId, selectedRun, revision, archiveSize);
  const activeRun = realtime ? feed.status?.run_id : null;
  const serverChat = supportsMessageCapability(feed.status, 'event_server_chat');
  const canSend = running && feed.status?.connected && serverChat && feed.status.can_send === true;
  const supportedKinds = MESSAGE_CAPABILITIES.filter(([capability]) => supportsMessageCapability(feed.status, capability));
  const missingKinds = MESSAGE_CAPABILITIES.filter(([capability]) => !supportsMessageCapability(feed.status, capability));
  const disconnected = feed.status?.connected === false;
  const limited = realtime && feed.status?.connected && (!feed.status.supported || missingKinds.length > 0);
  const reason = disconnected ? (installed === false ? 'Bridge 未安装' : 'Bridge 未连接') : limited ? 'Bridge 能力受限' : '';
  const isCurrent = (run: string) => run === currentArchive || run === activeRun;
  useEffect(() => {
    setInstalled(null);
    if (!realtime || !disconnected) return;
    const controller = new AbortController();
    void messageRequest<{ installed: boolean }>(`/api/instances/${encodeURIComponent(instanceId)}/bridge`, { signal: controller.signal })
      .then(data => { if (!controller.signal.aborted && typeof data?.installed === 'boolean') setInstalled(data.installed); }).catch(() => {});
    return () => controller.abort();
  }, [instanceId, realtime, disconnected, revision]);
  useEffect(() => { if (!limited) setDetailsOpen(false); }, [limited]);

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; sendController.current?.abort(); };
  }, []);
  // A new live run invalidates the index, but leaving live (or resetting its
  // feed during refresh) does not. Keep selection changes out of index loading.
  useEffect(() => { if (activeRun) setLastLiveRun(activeRun); }, [activeRun]);
  useEffect(() => {
    const controller = new AbortController();
    setRunsLoading(true); setRunsError('');
    let timer: ReturnType<typeof setTimeout>;
    let delay = running ? 30000 : 1000;
    const refresh = () => messageRequest<{ runs: MessageRun[]; current_run_id: string | null }>(`${base}/runs`, { signal: controller.signal }).then(result => {
      if (controller.signal.aborted) return;
      if (!Array.isArray(result.runs) || result.runs.some(run => !run || typeof run.run_id !== 'string' || typeof run.size_bytes !== 'number')) throw new Error('历史运行列表响应格式错误。');
      if (!(result.current_run_id === null || typeof result.current_run_id === 'string')) throw new Error('当前运行状态未知。');
      setCurrentArchive(result.current_run_id); setRuns(result.runs);
      // Reconcile against the selection at response time, including clicks
      // made while this request was in flight; do not close over pinnedRun.
      setPinnedRun(pinned => pinned && !result.runs.some(run => run.run_id === pinned) ? null : pinned);
      setRunsError('');
    }).catch(reason => { if (!controller.signal.aborted) setRunsError(reason instanceof Error ? reason.message : '历史运行列表加载失败。'); })
      .finally(() => {
        if (controller.signal.aborted) return;
        setRunsLoading(false);
        // A stop (or a quick restart) can precede the final archive flush.
        // Reconcile even after successful empty/unchanged responses. Only a
        // change in the selected archive's size invalidates its current page.
        timer = setTimeout(refresh, delay);
        delay = Math.min(delay * 2, 30000);
      });
    void refresh();
    return () => { controller.abort(); clearTimeout(timer); };
  }, [base, revision, serverState, running, lastLiveRun]);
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
  useEffect(() => {
    setFollow(true);
    if (viewport.current) viewport.current.scrollTop = realtime ? viewport.current.scrollHeight : 0;
  }, [selectedRun, revision, realtime]);
  // Fill a short archive viewport automatically; continue longer archives on scroll.
  useEffect(() => {
    const node = viewport.current;
    if (!realtime && node && !feed.loading && !feed.error && feed.hasMore && node.scrollHeight - node.scrollTop - node.clientHeight < 80) feed.loadMore();
  }, [realtime, feed.rows, feed.loading, feed.error, feed.hasMore, feed.loadMore]);

  const select = (run: string | null) => { setPinnedRun(run); setSendError(''); setNotice(''); };
  useEffect(() => {
    if (!realtime) { setSending(false); setSendError(''); }
    return () => sendController.current?.abort();
  }, [realtime]);
  const remove = async () => {
    if (!deleteTarget || deleting || isCurrent(deleteTarget)) return;
    setDeleting(true); setDeleteError('');
    try {
      await messageRequest<void>(`${base}/runs/${encodeURIComponent(deleteTarget)}`, { method: 'DELETE' });
      if (!mounted.current) return;
      setRuns(existing => existing.filter(run => run.run_id !== deleteTarget));
      if (selectedRun === deleteTarget) select(null);
      setDeleteTarget(null); setNotice('历史消息已删除'); setRevision(value => value + 1);
    } catch (error) {
      if (mounted.current) setDeleteError(error instanceof Error ? error.message : '删除失败，请重试。');
    } finally { if (mounted.current) setDeleting(false); }
  };
  const saveConfig = async (next: MessageConfig) => {
    const response = await messageRequest<{ config: MessageConfig; effective: string }>(`${base}/config`, {
      method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(next),
    });
    if (mounted.current) { setConfig(parseMessageConfig(response.config)); setNotice('设置已保存'); setRevision(value => value + 1); }
  };
  const send = async (event: React.FormEvent) => {
    event.preventDefault();
    if (sending || !realtime || !canSend) return;
    const invalid = messageSendError(draft);
    if (invalid) { setSendError(invalid); return; }
    const controller = new AbortController();
    sendController.current = controller;
    setSending(true); setSendError(''); setNotice('');
    try {
      const result = await messageRequest<{ accepted: boolean }>(base, {
        method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ message: draft }), signal: controller.signal,
      });
      if (controller.signal.aborted || !mounted.current) return;
      if (result.accepted !== true) throw new Error('服务端未确认接收消息，请检查后重试。');
      setDraft('');
    } catch (reason) {
      if (!controller.signal.aborted && mounted.current) setSendError(reason instanceof Error ? reason.message : '发送失败，请重试。');
    } finally { if (!controller.signal.aborted && mounted.current) setSending(false); }
  };

  return <section aria-label="游戏消息" className="mc-panel flex flex-col flex-1 min-h-0 min-w-0 overflow-y-auto lg:overflow-hidden bg-[#1f241d]">
    <header className="ui-page-header">
      <h2 className="ui-panel-title"><MessageSquare size={18} />游戏消息</h2>
      <div className="flex items-center flex-wrap gap-2 text-xs">
        {realtime && feed.connection.startsWith('连接中断') && <span role="status" className="text-[#e5c158]">{feed.connection}</span>}
        <button type="button" className="ui-btn ui-btn-icon" onClick={() => setRevision(value => value + 1)} aria-label="刷新游戏消息" title="刷新游戏消息"><RefreshCw size={16} /></button>
        <button type="button" className="ui-btn ui-btn-icon" aria-label="设置" title={!config ? '设置加载中或不可用' : '游戏消息设置'} disabled={!config} onClick={() => setConfigOpen(true)}><Settings size={16} /></button>
      </div>
    </header>
    <div className="flex flex-col lg:flex-row flex-1 min-h-0 min-w-0">
      <aside aria-label="消息运行列表" className="shrink-0 lg:w-60 border-b-2 lg:border-b-0 lg:border-l-2 lg:order-2 border-black bg-[#191d17] flex flex-col min-h-0">
        {running && <button type="button" aria-pressed={realtime} onClick={() => select(null)} className="ui-choice px-3 py-3 text-sm text-left border-b border-black">
          <span className="flex items-center gap-2"><MessageSquare size={15} />实时消息</span>
        </button>}
        <h3 className="flex gap-2 items-center px-3 py-3 text-xs text-[#8ea083] bg-[#1a1e18] border-b border-black"><History size={14} />历史运行</h3>
        <div className="overflow-y-auto mc-scrollbar max-h-36 lg:max-h-none lg:flex-1">
          {runsLoading && <p role="status" className="p-2 text-xs text-[#b7bdb0]">加载运行列表…</p>}
          {runsError && <p role="alert" className="p-2 text-xs text-[#ff9696] break-words">{runsError}</p>}
          {!runsLoading && !runsError && !runs.length && <p className="p-2 text-xs text-[#b7bdb0]">暂无已归档运行</p>}
          {runs.map(run => <div key={run.run_id} className={`ui-choice flex items-center border-b border-black ${selectedRun === run.run_id ? 'active' : ''}`}>
            <button type="button" aria-pressed={selectedRun === run.run_id} onClick={() => select(run.run_id)} className="flex-1 min-w-0 p-3 text-left focus-visible:outline-2 focus-visible:outline-[#87cf69]">
              <span className="text-sm text-[#e8ece1] tabular-nums block">{runTime(run.run_id)}</span>
              <span className="text-xs text-[#b7bdb0] block mt-1">{sizeLabel(run.size_bytes)}{running && isCurrent(run.run_id) ? ' · 当前运行' : ''}</span>
            </button>
            {!isCurrent(run.run_id) && !runsLoading && !runsError && <button type="button" aria-label={`删除 ${runTime(run.run_id)} 的历史消息`} onClick={() => { setDeleteTarget(run.run_id); setDeleteError(''); }} className="ui-btn ui-btn-icon ui-btn-danger shrink-0 mr-2"><Trash2 size={16} /></button>}
          </div>)}
        </div>
      </aside>
      <div className="flex flex-col flex-1 min-w-0 min-h-0">
        {((realtime && reason) || feed.status?.storage_failed || ((realtime ? feed.status?.dropped : feed.batchDropped) ?? 0) > 0 || feed.error || configError) && <div className="px-3 py-2 border-b border-black text-xs space-y-2 shrink-0">
          {realtime && reason && <div role="status" className="flex flex-wrap items-center gap-2 text-[#e5c158]">
            <AlertTriangle size={14} />{reason}
            {limited && <button type="button" className="underline underline-offset-2 text-[#d7edca]" onClick={() => setDetailsOpen(true)}>查看详情</button>}
          </div>}
          {feed.status?.storage_failed && <p role="alert" className="text-[#ff9696]">消息归档写入失败，记录可能不完整。</p>}
          {((realtime ? feed.status?.dropped : feed.batchDropped) ?? 0) > 0 && <p className="text-[#e5c158]">{realtime ? '当前运行' : '已加载批次'}报告丢弃消息 {realtime ? feed.status?.dropped : feed.batchDropped} 条，记录不完整。</p>}
          {feed.error && <p role="alert" className="text-[#ff9696] break-words">{feed.error}</p>}
          {configError && <p role="alert" className="text-[#ff9696] break-words">设置读取失败：{configError}</p>}
        </div>}
        <div ref={viewport} role="log" aria-label={realtime ? '实时游戏消息' : '历史游戏消息'} aria-live="off" aria-busy={feed.loading} tabIndex={0}
          onScroll={() => {
            const node = viewport.current;
            if (!node) return;
            const remaining = node.scrollHeight - node.scrollTop - node.clientHeight;
            if (realtime) setFollow(remaining <= 80);
            if (!realtime && remaining < 80 && !feed.loading && !feed.error && feed.hasMore) feed.loadMore();
          }}
          className="flex-1 min-h-64 lg:min-h-0 overflow-auto mc-scrollbar mc-log-output bg-[#0c0e0b] p-3 font-mono-code text-[12px] leading-relaxed">
          {feed.loading && !feed.rows.length && <p role="status" className="text-[#b7bdb0]">加载消息…</p>}
          {!feed.loading && !feed.error && !feed.rows.length && <p className="text-[#b7bdb0]">{realtime ? '暂无游戏消息' : runsLoading ? '加载运行列表…' : '暂无历史消息'}</p>}
          {feed.rows.map(message => {
            const { prefix, body, suffix, description } = messageLine(message);
            return <article key={message.key} className="flex items-baseline gap-2 px-1 py-0.5 hover:bg-[#151913]">
              <time className="shrink-0 tabular-nums text-[#9eab94]" title={timeLabel(message.timestamp_ms)}>[{timeLabel(message.timestamp_ms, true)}]</time>
              <span className="text-[#e8ece1] whitespace-nowrap">{prefix}<MessageRichText component={body} fallback={message.text} />{suffix}{description && <><span className="whitespace-pre">{'  '}</span><MessageRichText component={description} fallback="" /></>}</span>
            </article>;
          })}
          {!realtime && feed.loading && feed.rows.length > 0 && <p role="status" className="text-[#b7bdb0]">加载更多消息…</p>}
        </div>
        {realtime && <form onSubmit={send} className="p-3 border-t-2 border-black space-y-2 shrink-0">
          <div className="flex flex-wrap sm:flex-nowrap gap-2">
            <input id="game-message-input" aria-label="游戏消息内容" className="mc-input flex-1 min-w-0 w-full text-sm" value={draft} disabled={sending || !canSend} onChange={event => setDraft(event.target.value)} placeholder={canSend ? '输入游戏消息…' : '当前无法发送游戏消息'} autoComplete="off" />
            <button
              type="submit"
              disabled={sending || !canSend || !draft.trim()}
              title={
                sending
                  ? '正在发送消息'
                  : !running
                    ? '服务器未运行'
                    : !feed.status?.connected
                      ? 'Bridge 未连接，无法发送消息'
                      : !serverChat || feed.status.can_send !== true
                        ? '当前 Bridge 不支持发送游戏消息'
                        : !draft.trim()
                          ? '请输入消息内容'
                          : '发送游戏消息'
              }
              className="mc-btn mc-btn-cyan flex items-center gap-2 shrink-0"
            >
              <Send size={14} />{sending ? '发送中…' : '发送'}
            </button>
          </div>
          {running && feed.status?.connected && !serverChat && <p className="text-xs text-[#e5c158]">当前 Bridge 不支持服务器聊天，无法发送游戏消息。</p>}
          {sendError && <p role="alert" className="text-xs text-[#ff9696] break-words">{sendError}</p>}
        </form>}
        {notice && <p role="status" className="px-3 pb-3 text-xs text-[#a9da78] break-words shrink-0">{notice}</p>}
      </div>
    </div>
    {detailsOpen && limited && <WorkspaceDialog title="Bridge 能力详情" compact onClose={() => setDetailsOpen(false)}>
      <dl className="space-y-3 text-sm">
        <div><dt className="text-[#a9da78]">已支持</dt><dd>{supportedKinds.map(([, label]) => label).join('、') || '无'}</dd></div>
        <div><dt className="text-[#e5c158]">未支持</dt><dd>{missingKinds.map(([, label]) => label).join('、') || '无'}</dd></div>
      </dl>
    </WorkspaceDialog>}
    {deleteTarget && <WorkspaceDialog title="删除历史消息" compact danger onClose={() => { if (!deleting) setDeleteTarget(null); }} footer={<>
      <button type="button" className="mc-btn mc-btn-gray" disabled={deleting} onClick={() => setDeleteTarget(null)}>取消</button>
      <button type="button" className="mc-btn mc-btn-red" disabled={deleting || isCurrent(deleteTarget)} onClick={remove}>{deleting ? '删除中…' : '确认删除'}</button>
    </>}>
      <p className="text-sm">删除 {runTime(deleteTarget)} 的游戏消息？此操作无法撤销。</p>
      {deleteError && <p role="alert" className="mt-2 text-sm text-[#ff9696]">{deleteError}</p>}
    </WorkspaceDialog>}
    {configOpen && config && <MessageConfigDialog config={config} onSave={saveConfig} onClose={() => setConfigOpen(false)} />}
  </section>;
}
