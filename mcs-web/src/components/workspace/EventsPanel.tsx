import React, { useEffect, useMemo, useState } from 'react';
import { AlertCircle, History, RefreshCw, Search } from 'lucide-react';
import { OperationLog } from './OperationLog';
import { LogsPanel } from './LogsPanel';
import { getEventVisual } from './EventVisual';

export interface InstanceEvent {
  id: number;
  kind: string;
  created_at: string;
  created_at_ms?: number | null;
  log_id: string | null;
  log_kind?: string | null;
  message: string;
  details: Record<string, unknown> | null;
}
interface Props {
  instanceId: string;
  serverState: string;
  focusedLogId?: string | null;
  onLogFocusHandled?: () => void;
}
const labels: Record<string, string> = {
  install: '安装', register: '注册', start: '启动', started: '启动', stop: '停止', stopped: '停止', crash: '崩溃', recover: '恢复',
  bridge_install: '安装 Bridge', bridge_replace: '更新 Bridge', bridge_uninstall: '卸载 Bridge',
  mod_sync: '同步模组信息', mod_diagnose: '分析模组依赖', mod_disable_clients: '停用客户端模组', mod_enable: '启用模组', mod_disable: '停用模组', mod_delete: '删除模组', mod_metadata_clear: '清理同步信息',
  mod_add_required_scan: '新增模组前置扫描', mod_add_scan_link: '模组检查任务关联', mod_add_prepare: '准备新增模组', mod_upload_inspect: '上传模组检验', mod_install: '安装模组', mod_impact_disable: '联动停用模组', mod_impact_delete: '联动删除模组',
  mod_scan: '历史模组扫描', mod_refresh: '历史模组刷新',
};
function timestamp(event: InstanceEvent): string {
  const number = event.created_at_ms ?? (/^\d+$/.test(event.created_at) ? Number(event.created_at) : null);
  const date = number === null ? new Date(event.created_at) : new Date(number);
  return Number.isNaN(date.getTime()) ? event.created_at : date.toLocaleString();
}

/** One workspace entry for the event timeline and its actual operation/run logs. */
export const EventsPanel: React.FC<Props> = ({ instanceId, serverState, focusedLogId, onLogFocusHandled }) => {
  const [events, setEvents] = useState<InstanceEvent[]>([]);
  const [selected, setSelected] = useState<InstanceEvent | null>(null);
  const [runFocus, setRunFocus] = useState<string | null>(null);
  const [query, setQuery] = useState('');
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(true);
  const [revision, setRevision] = useState(0);
  const [limit, setLimit] = useState(100);
  const [activeOperation, setActiveOperation] = useState<string | null>(null);
  useEffect(() => { setSelected(null); setRunFocus(null); setQuery(''); setEvents([]); setLimit(100); }, [instanceId]);
  useEffect(() => {
    if (!focusedLogId) return;
    setSelected(null); setRunFocus(focusedLogId); onLogFocusHandled?.();
  }, [focusedLogId, onLogFocusHandled]);
  useEffect(() => {
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    setLoading(true);
    const load = async () => {
      try {
        const response = await fetch(`/api/instances/${encodeURIComponent(instanceId)}/events?limit=${limit}`, { credentials: 'same-origin', signal: controller.signal });
        const body = await response.json();
        if (!response.ok) throw new Error(body.message || '无法读取事件');
        const rows = Array.isArray(body) ? body : body.events;
        if (!Array.isArray(rows)) throw new Error('事件响应格式不正确');
        if (!controller.signal.aborted) { setEvents(rows); setError(''); }
      } catch (error) {
        if (!controller.signal.aborted) setError(error instanceof Error ? error.message : '无法读取事件');
      } finally {
        if (!controller.signal.aborted) { setLoading(false); timer = setTimeout(load, 3000); }
      }
    };
    void load();
    return () => { controller.abort(); if (timer) clearTimeout(timer); };
  }, [instanceId, serverState, revision, limit]);
  useEffect(() => {
    setActiveOperation(null);
    if (selected?.log_kind !== 'scan' || !selected.log_id) return;
    const logId = selected.log_id;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const loadStatus = async () => {
      try {
        // A historical event alone does not prove that its operation is live.
        const response = await fetch(`/api/instances/${encodeURIComponent(instanceId)}/mods/sync`, { credentials: 'same-origin', signal: controller.signal });
        if (!response.ok) throw new Error('无法读取操作状态');
        const body = await response.json();
        if (controller.signal.aborted) return;
        const task = [body.sync, body.diagnosis].find(item => item?.id === logId);
        const live = !!task && ['queued', 'running'].includes(task.status);
        setActiveOperation(live ? `${instanceId}:${logId}` : null);
        if (live) timer = setTimeout(loadStatus, 2000);
      } catch {
        if (!controller.signal.aborted) setActiveOperation(null);
      }
    };
    void loadStatus();
    return () => { controller.abort(); if (timer) clearTimeout(timer); };
  }, [instanceId, selected?.log_kind, selected?.log_id, revision]);
  const visible = useMemo(() => events.filter(event => `${labels[event.kind] || event.kind} ${event.message}`.toLowerCase().includes(query.trim().toLowerCase())), [events, query]);
  const operation = selected?.log_id && selected.log_kind === 'scan';
  return <section className="mc-panel space-y-4 p-4 sm:p-5">
    <header className="mc-section-header -mx-4 -mt-4 mb-4 px-4 py-3 sm:-mx-5 sm:-mt-5 sm:px-5 flex-wrap"><h2 className="flex items-center gap-2 mc-section-title text-sm"><History size={18} />日志与事件</h2><button type="button" aria-label="刷新事件" className="mc-btn mc-btn-gray !px-3 !py-1.5 !text-[10px]" onClick={() => setRevision(value => value + 1)}><RefreshCw size={13} className={loading ? 'animate-spin' : ''} />刷新</button></header>
    {error && <div role="alert" className="flex items-start gap-2 border-2 border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a]"><AlertCircle size={14} className="shrink-0" />{error}</div>}
    <div className="grid items-start gap-4 lg:grid-cols-[minmax(220px,280px)_minmax(0,1fr)]">
      <div className="overflow-hidden mc-panel-sub">
        <label className="flex items-center gap-2 border-b border-black p-3 text-[#819873]"><Search size={14} /><input aria-label="搜索事件" className="w-full bg-transparent text-xs text-[#b9cdb0] outline-none" value={query} onChange={event => setQuery(event.target.value)} placeholder="搜索操作或事件" /></label>
        <div className="mc-scrollbar max-h-[65vh] overflow-auto">
          {!visible.length && <div className="p-8 text-center text-xs text-[#8e9988]">{loading ? '正在读取事件…' : error ? '暂时无法读取事件' : query.trim() ? '没有匹配的事件' : '暂无事件'}</div>}
          {visible.map(event => {
            const visual = getEventVisual(event.kind);
            const Icon = visual.Icon;
            return <button type="button" key={event.id} aria-pressed={selected?.id === event.id} title={event.message} className={`block w-full min-w-0 border-b border-black border-l-2 px-2.5 py-2 text-left hover:bg-[#2e352b] ${selected?.id === event.id ? 'bg-[#2a3524] border-l-[#87cf69]' : 'border-l-transparent'}`} onClick={() => { setSelected(event); setRunFocus(event.log_kind === 'scan' ? null : event.log_id); }}>
              <span className="flex items-center gap-1.5 min-w-0 text-[11px]" style={{ color: visual.color }}><Icon size={13} className="shrink-0" /><span className="truncate font-medium">{labels[event.kind] || event.kind}</span></span>
              <span className="mt-1 block truncate text-[11px] text-[#9cb195]">{event.message}</span>
              <span className="mt-1 block font-mono-code text-[9px] text-[#819176]">{timestamp(event)}{event.log_id && ` · ${event.log_kind === 'scan' ? '任务日志' : '运行日志'}`}</span>
            </button>;
          })}
        </div>
        {events.length >= limit && limit < 500 && <button className="mc-btn mc-btn-gray w-full !p-3 !text-[10px]" onClick={() => setLimit(value => Math.min(500, value + 100))}>加载更多</button>}
      </div>
      <div className="min-w-0 space-y-3">
        {selected && <div className="mc-panel-sub select-text p-3 text-xs text-[#b4c6a9]"><div className="font-medium">{labels[selected.kind] || selected.kind} · {timestamp(selected)}</div><div className="mt-2 whitespace-pre-wrap break-words">{selected.message}</div>{typeof selected.details?.error === 'string' && <div className="mt-2 text-[#daa88f]">{selected.details.error}</div>}</div>}
        {operation ? <OperationLog key={`${instanceId}:${selected!.log_id}`} instanceId={instanceId} logId={selected!.log_id!} live={activeOperation === `${instanceId}:${selected!.log_id}`} /> : selected && !selected.log_id ? <div className="border-2 border-dashed border-[#46543b] p-8 text-center text-xs text-[#859b78]">此事件未关联独立日志</div> : <LogsPanel embedded key={`${instanceId}:${selected?.id ?? 'runs'}`} instanceId={instanceId} serverState={serverState} focusedLogId={runFocus} onLogFocusHandled={() => setRunFocus(null)} />}
      </div>
    </div>
  </section>;
};
