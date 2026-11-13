import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { AlertCircle, CheckCircle2, FileSearch, Loader2, Package, Power, RefreshCw, Search, Trash2, BookOpen, ExternalLink, Play, PowerOff } from 'lucide-react';
import { renderMarkdownToHtml, sanitizeHtmlLinks } from '../../utils/markdown-renderer';
import { OperationLog } from './OperationLog';
import { WorkspaceDialog } from './WorkspaceDialog';
import { ModDependenciesView, type DependencyRelations } from './ModDependenciesView';

type Task = { id: string; kind: string; status: string; phase: string; depends_on?: string | null; total: number; completed: number; hashed: number; failed: number; current_file?: string | null; cancel_requested: boolean; error?: string | null };
type Assessment = { auto_disable?: boolean; filter_deferred?: boolean; required_by?: { file: string }[]; incompatible_reason?: string | null };
type Dependency = { mod_id: string; kind: string; status: string; status_label: string; version_range?: string; provider_file?: string; provider_version?: string | null };
type Mod = { file: string; name?: string; mod_id?: string; version?: string; authors: string[]; description?: string; enabled: boolean; size: number; icon_url?: string; environment?: string; is_bridge: boolean; toggleable: boolean; deletable: boolean; platforms: { provider: string; project_id: string; url?: string }[]; hashes: { sha1: string; sha512: string }; synced_ms?: number; parse_error?: string; archive_kind?: 'loader_library' | 'mod' | 'unknown'; dependency_relations?: DependencyRelations; diagnosis?: { compatible?: boolean; incompatible_reason?: string; dependencies: Dependency[]; metadata_assessment?: Assessment; dependency_relations?: DependencyRelations } | null };
type Information = { mods: Mod[]; counts: { total: number; synced: number; pending: number }; diagnostic?: { operation_id: string; candidates: string[]; counts: Record<string, number> } | null };
type Tasks = { sync?: Task | null; diagnosis?: Task | null };
type DisablePreview = { report_id: string; revision: unknown; candidate_count: number; cascade_count: number; total_count: number; files: { file: string; reason: 'client_candidate' | 'mandatory_dependency'; causes: { file: string; dependency: string }[] }[]; inventory_hash: string; confirmation_token: string };
interface Props { instanceId: string; serverState?: string; recoveryNeeded?: boolean }
class ApiFailure extends Error { constructor(message: string, public code?: string, public status?: number) { super(message); } }
const active = (task?: Task | null) => !!task && ['queued', 'running'].includes(task.status);
const phases: Record<string, string> = { queued: '准备中', waiting_sync: '等待信息同步', hashing: '核对文件', syncing: '同步信息', diagnosing: '依赖分析中', publishing: '保存中', saving: '保存中', finished: '已结束' };
const statuses: Record<string, string> = { succeeded: '已完成', failed: '失败', cancelled: '已取消', interrupted: '已中断' };
const button = 'mc-btn mc-btn-gray gap-2 !px-3 !py-2 !text-[10px]';
const environment = (value?: string) => ({ client: '客户端', client_only: '客户端', server: '服务端', server_only: '服务端', both: '通用', client_and_server: '通用', client_or_server: '通用', client_only_server_optional: '客户端为主', server_only_client_optional: '服务端为主' }[value || ''] || '未声明');
const diagnosticLabel = (mod: Mod) => {
  if (!mod.diagnosis) return '未分析';
  const assessment = mod.diagnosis.metadata_assessment;
  if (assessment?.required_by?.length) return '依赖保留';
  if (assessment?.filter_deferred) return '待确认';
  if (assessment?.auto_disable) return '仅客户端';
  if (mod.diagnosis.dependencies?.some(dep => ['missing', 'disabled', 'version_mismatch', 'conflict'].includes(dep.status))) return '依赖异常';
  return mod.diagnosis.compatible === false ? '不兼容' : '已分析';
};
const safeLink = (url?: string) => { try { const parsed = new URL(url || ''); return ['https:', 'http:'].includes(parsed.protocol) ? parsed.href : undefined; } catch { return undefined; } };
async function request<T>(url: string, method = 'GET', body?: unknown, signal?: AbortSignal): Promise<T> {
  const response = await fetch(url, { method, credentials: 'same-origin', signal, headers: { 'X-MCS-Request': '1', ...(body === undefined ? {} : { 'Content-Type': 'application/json' }) }, body: body === undefined ? undefined : JSON.stringify(body) });
  if (response.status === 204) return undefined as T;
  const value = await response.json().catch(() => null);
  if (!response.ok || !value) throw new ApiFailure(value?.message || (response.status === 401 ? '请重新登录' : '操作请求失败'), value?.error, response.status);
  return value;
}

// Only use the authenticated local asset URL already supplied by the inventory.
const ModIcon: React.FC<{ mod?: Pick<Mod, 'icon_url'>; large?: boolean }> = ({ mod, large = false }) => {
  const src = mod?.icon_url && /^\/api\/instances\/[A-Za-z0-9_-]+\/mod-assets\/[A-Za-z0-9._-]+$/.test(mod.icon_url) ? mod.icon_url : undefined;
  return <span aria-hidden="true" className={`relative flex shrink-0 items-center justify-center overflow-hidden border-2 border-black bg-[#151813] text-[#718465] ${large ? 'h-16 w-16 sm:h-24 sm:w-24' : 'h-10 w-10'}`}>
    <Package size={large ? 32 : 22} />
    {src && <img key={src} src={src} alt="" className="absolute inset-0 h-full w-full object-contain" onError={event => { event.currentTarget.style.display = 'none'; }} />}
  </span>;
};
const platformLabel = (provider: string) => provider === 'modrinth' ? 'Modrinth' : provider === 'curseforge' ? 'CurseForge' : provider;
const ModHeading: React.FC<{ mod: Mod; provider?: string }> = ({ mod, provider }) => <div className="flex items-start gap-4 sm:gap-6">
  <ModIcon mod={mod} large />
  <div className="min-w-0 flex-1">
    <div className="flex flex-wrap items-center gap-2">
      <span className="font-mono-code text-[10px] uppercase tracking-wider text-[#8e9988]">{provider ? platformLabel(provider) : mod.platforms.map(item => platformLabel(item.provider)).join(' / ') || '本地模组'}</span>
      {mod.archive_kind === 'loader_library' && (
        <span
          className="border border-[#35535c] bg-[#19262b] px-1.5 py-0.5 font-mono-code text-[10px] text-[#93d2df] cursor-help"
          title="由归档内 FMLModType 声明识别，不是普通 mods.toml 模组"
        >
          加载器运行库
        </span>
      )}
    </div>
    <h3 className="mt-2 break-words font-pixel text-base leading-relaxed text-[#e5c158] sm:text-xl">{mod.name || mod.file}</h3>
    <p className="mt-3 max-w-3xl whitespace-pre-wrap break-words text-sm leading-6 text-[#bdc7b7]">{mod.description || '该模组暂未提供摘要。'}</p>
    <div className="mt-4 flex flex-wrap gap-x-4 gap-y-1 font-mono-code text-xs text-[#96a58c]"><span>版本 {mod.version || '未声明'}</span><span>{environment(mod.environment)}</span><span>{mod.enabled ? '已启用' : '已停用'}</span></div>
  </div>
</div>;

export const ModsPanel: React.FC<Props> = ({ instanceId, serverState, recoveryNeeded = false }) => {
  const base = `/api/instances/${encodeURIComponent(instanceId)}/mods`;
  const [data, setData] = useState<Information | null>(null);
  const [tasks, setTasks] = useState<Tasks>({});
  const [error, setError] = useState('');
  const [readError, setReadError] = useState('');
  const [working, setWorking] = useState(false);
  const [metadataOpen, setMetadataOpen] = useState(false);
  const [metadataError, setMetadataError] = useState('');
  const metadataSubmitting = useRef(false);
  const [modAction, setModAction] = useState<{ mod: Mod; kind: 'enable' | 'disable' | 'delete'; forceReason?: string } | null>(null);
  const [modActionError, setModActionError] = useState('');
  const modSubmitting = useRef(false);
  const [previewOpen, setPreviewOpen] = useState(false);
  const [preview, setPreview] = useState<DisablePreview | null>(null);
  const [previewLoading, setPreviewLoading] = useState(false);
  const [previewError, setPreviewError] = useState('');
  const previewController = useRef<AbortController | null>(null);
  const batchSubmitting = useRef(false);
  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState('all');
  const [page, setPage] = useState(0);
  const [selected, setSelected] = useState<string | null>(null);
  const [log, setLog] = useState<string | null>(null);
  const epoch = useRef(0);
  const loadSequence = useRef(0);
  const autoLog = useRef(true);
  const autoLogTarget = useRef<string | null>(null);
  const writable = ['STOPPED', 'CRASHED'].includes(serverState || '') && !recoveryNeeded;
  const busy = active(tasks.sync) || active(tasks.diagnosis);
  const load = useCallback(async (signal?: AbortSignal) => {
    const current = epoch.current;
    const sequence = ++loadSequence.current;
    const [information, operations] = await Promise.all([request<Information>(base, 'GET', undefined, signal), request<Tasks>(`${base}/sync`, 'GET', undefined, signal)]);
    if (current !== epoch.current || signal?.aborted || sequence !== loadSequence.current) return;
    setData(information); setTasks(operations);
    setReadError('');
    if (autoLog.current) {
      // Keep the diagnosis as the follow target, even while showing its prerequisite.
      const diagnosis = operations.diagnosis;
      let preferred = [operations.sync, diagnosis].find(task => task?.id === autoLogTarget.current);
      if (autoLogTarget.current && diagnosis?.depends_on === autoLogTarget.current) {
        preferred = diagnosis;
      } else if (autoLogTarget.current === null) {
        preferred = active(diagnosis) ? diagnosis : active(operations.sync) ? operations.sync : undefined;
      }
      if (preferred) {
        autoLogTarget.current = preferred.id;
        setLog(active(preferred) && preferred.phase === 'waiting_sync' && preferred.depends_on ? preferred.depends_on : preferred.id);
      }
    }
  }, [base]);
  useEffect(() => {
    epoch.current += 1;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    setMetadataOpen(false); setMetadataError(''); metadataSubmitting.current = false;
    setModAction(null); setModActionError(''); modSubmitting.current = false;
    previewController.current?.abort(); setPreviewOpen(false); setPreview(null); setPreviewLoading(false); setPreviewError(''); batchSubmitting.current = false;
    setReadError(''); autoLog.current = true; autoLogTarget.current = null; setData(null); setTasks({}); setError(''); setSelected(null); setLog(null); setQuery(''); setFilter('all'); setPage(0); setWorking(false);
    const poll = async () => {
      try { await load(controller.signal); } catch (error) { if (!controller.signal.aborted) setReadError(error instanceof Error ? error.message : '读取失败'); }
      if (!controller.signal.aborted) timer = setTimeout(poll, document.hidden ? 10000 : 2000);
    };
    void poll();
    return () => { epoch.current += 1; controller.abort(); previewController.current?.abort(); clearTimeout(timer); };
  }, [load]);
  const act = async (path: string, method = 'POST', body: unknown = {}, after?: (result: any) => void) => {
    const current = epoch.current;
    setWorking(true); setError('');
    try {
      const result = await request<any>(`${base}${path}`, method, method === 'DELETE' ? undefined : body);
      if (current !== epoch.current) return;
      after?.(result);
      if ((result?.id || result?.log_id) && !path.endsWith('/cancel')) {
        autoLog.current = true;
        autoLogTarget.current = result.id || result.log_id;
        setLog(result.phase === 'waiting_sync' && result.depends_on ? result.depends_on : autoLogTarget.current);
      }
      await load();
    } catch (error) { if (current === epoch.current) { setError(error instanceof Error ? error.message : '操作失败'); void load().catch(() => {}); } }
    finally { if (current === epoch.current) setWorking(false); }
  };
  const closePreview = () => {
    if (batchSubmitting.current) return;
    previewController.current?.abort(); setPreviewOpen(false); setPreview(null); setPreviewLoading(false);
  };
  const fetchPreview = async () => {
    if (batchSubmitting.current || working || busy || !writable || !data?.diagnostic?.operation_id || !data.diagnostic.candidates.length) return;
    const current = epoch.current;
    previewController.current?.abort();
    const controller = new AbortController(); previewController.current = controller;
    setPreviewOpen(true); setPreview(null); setPreviewError(''); setPreviewLoading(true);
    try {
      const plan = await request<DisablePreview>(`${base}/disable-clients/preview`, 'GET', undefined, controller.signal);
      if (controller.signal.aborted || current !== epoch.current) return;
      if (!plan.confirmation_token || !plan.report_id || !Array.isArray(plan.files) || plan.files.length !== plan.total_count || plan.candidate_count + plan.cascade_count !== plan.total_count || plan.files.some(item => !item.file || !['client_candidate', 'mandatory_dependency'].includes(item.reason) || !Array.isArray(item.causes))) throw new Error('服务器返回的停用清单不完整，请重新获取');
      setPreview(plan);
    } catch (error) {
      if (controller.signal.aborted || current !== epoch.current) return;
      setPreview(null); setPreviewError(`${error instanceof Error ? error.message : '读取停用清单失败'}${error instanceof ApiFailure && error.status === 409 ? '。依赖分析或文件状态已变化；如报告不支持预览，请关闭并重新分析模组依赖。' : ''}`);
    } finally {
      if (!controller.signal.aborted && current === epoch.current) setPreviewLoading(false);
    }
  };
  const submitPreview = async () => {
    if (!preview || !preview.confirmation_token || !preview.total_count || batchSubmitting.current || previewLoading || working || busy || !writable || !data?.diagnostic?.operation_id || !data.diagnostic.candidates.length) return;
    const current = epoch.current;
    batchSubmitting.current = true; setWorking(true); setPreviewError('');
    try {
      const result = await request<{ log_id?: string; id?: string }>(`${base}/disable-clients`, 'POST', { confirmation_token: preview.confirmation_token });
      if (current !== epoch.current) return;
      setPreviewOpen(false); setPreview(null);
      if (result?.log_id || result?.id) { autoLog.current = true; autoLogTarget.current = result.log_id || result.id || null; setLog(autoLogTarget.current); }
      await load().catch(error => { if (current === epoch.current) setReadError(error instanceof Error ? error.message : '刷新失败'); });
    } catch (error) {
      if (current !== epoch.current) return;
      // Never reuse a token after a failed submission, including uncertain network outcomes.
      setPreview(null);
      setPreviewError(`${error instanceof Error ? error.message : '停用失败'}。${error instanceof ApiFailure && error.status === 409 ? '计划已过期或依赖分析不可用，请重新获取清单；必要时先重新分析模组依赖。' : '请重新获取实际清单，再次确认后才能提交。'}`);
      void load().catch(() => {});
    } finally {
      if (current === epoch.current) { batchSubmitting.current = false; setWorking(false); }
    }
  };
  const openModAction = (mod: Mod, kind: 'enable' | 'disable' | 'delete') => { setModActionError(''); setModAction({ mod, kind }); };
  const actionMod = data?.mods.find(mod => mod.file === modAction?.mod.file);
  const actionStale = !!modAction && (!actionMod || actionMod.enabled !== modAction.mod.enabled || actionMod.hashes.sha1 !== modAction.mod.hashes.sha1 || actionMod.hashes.sha512 !== modAction.mod.hashes.sha512);
  const submitModAction = async () => {
    if (!modAction || modSubmitting.current || working || busy || !writable || actionStale || !actionMod || (modAction.kind === 'delete' ? !actionMod.deletable : !actionMod.toggleable)) return;
    const current = epoch.current;
    const { mod, kind, forceReason } = modAction;
    modSubmitting.current = true; setWorking(true); setModActionError('');
    try {
      const result = await request<{ file?: string; log_id?: string }>(`${base}/${encodeURIComponent(mod.file)}${kind === 'delete' ? '' : `/${kind}`}`, kind === 'delete' ? 'DELETE' : 'POST', kind === 'delete' ? undefined : forceReason && kind === 'enable' ? { force: true } : {});
      if (current !== epoch.current) return;
      setModAction(null);
      if (selected === mod.file) setSelected(kind === 'delete' ? null : result?.file || null);
      if (result?.log_id) { autoLog.current = true; autoLogTarget.current = result.log_id; setLog(result.log_id); }
      await load().catch(error => { if (current === epoch.current) setReadError(error instanceof Error ? error.message : '刷新失败'); });
    } catch (error) {
      if (current !== epoch.current) return;
      if (error instanceof ApiFailure && error.code === 'force_required' && kind === 'enable') {
        setModAction({ mod, kind, forceReason: error.message });
      } else {
        setModActionError(`${error instanceof Error ? error.message : '操作失败'}。如文件或状态已变化，请关闭对话框并刷新列表后重新确认。`);
        // A failed force attempt must be explicitly negotiated again on retry.
        if (forceReason) setModAction({ mod, kind });
      }
      void load().catch(() => {});
    } finally {
      if (current === epoch.current) { modSubmitting.current = false; setWorking(false); }
    }
  };
  const clearMetadata = async () => {
    if (metadataSubmitting.current || working || busy) return;
    const current = epoch.current;
    metadataSubmitting.current = true; setWorking(true); setMetadataError('');
    try {
      await request(`${base}/metadata`, 'DELETE');
      if (current !== epoch.current) return;
      setMetadataOpen(false); setSelected(null); setLog(null); setData(null);
      await load();
    } catch (error) {
      if (current === epoch.current) setMetadataError(error instanceof Error ? error.message : '清理失败，请重试');
    } finally {
      if (current === epoch.current) { metadataSubmitting.current = false; setWorking(false); }
    }
  };
  const rows = useMemo(() => (data?.mods || []).filter(mod => {
    const text = `${mod.name || ''} ${mod.file} ${mod.mod_id || ''}`.toLowerCase();
    return text.includes(query.toLowerCase()) && (filter === 'all' || filter === 'enabled' && mod.enabled || filter === 'disabled' && !mod.enabled || filter === 'problems' && mod.diagnosis && diagnosticLabel(mod) !== '已分析' && diagnosticLabel(mod) !== '依赖保留');
  }).sort((a, b) => (a.name || a.file).localeCompare(b.name || b.file)), [data, query, filter]);
  useEffect(() => { setPage(0); }, [query, filter]);
  const pages = Math.max(1, Math.ceil(rows.length / 50));
  const visible = rows.slice(Math.min(page, pages - 1) * 50, (Math.min(page, pages - 1) + 1) * 50);
  const detail = data?.mods.find(mod => mod.file === selected);
  const candidates = data?.diagnostic?.candidates || [];
  const hasDiagnostic = !!data?.diagnostic?.operation_id;
  const disableClientsReason = !hasDiagnostic ? '请先完成依赖分析，再预览停用清单' : working || busy ? '请等待当前任务完成' : !writable ? recoveryNeeded ? '请先解决实例恢复状态' : '请先停止实例' : !candidates.length ? '依赖分析未发现可停用的客户端模组' : '';
  const selectedTask = [tasks.sync, tasks.diagnosis].find(task => task?.id === log);
  return <section className="mc-panel space-y-4 p-4 sm:p-5">
    <header className="flex flex-wrap items-center justify-between gap-3">
      <div><h2 className="flex items-center gap-2 font-pixel text-sm text-[#e5c158]"><Package size={19} />模组管理</h2><div className="mt-1 text-xs text-[#8e9988]">已同步 {data?.counts.synced ?? '—'} / {data?.counts.total ?? '—'}{(data?.counts.pending || 0) > 0 && <span className="ml-3 text-[#c3ba84]">等待同步 {data!.counts.pending}</span>}</div></div>
      <div className="flex flex-wrap gap-2">
        <button className="mc-btn mc-btn-green gap-2 !px-3 !py-2 !text-[10px]" disabled={working || busy} onClick={() => void act('/sync')}><RefreshCw size={14} />同步信息</button>
        <button className={button} disabled={working || active(tasks.diagnosis)} onClick={() => void act('/diagnostics')}><FileSearch size={14} />分析模组依赖</button>
        <button className={button} disabled={!!disableClientsReason} title={disableClientsReason || undefined} onClick={() => void fetchPreview()}><Power size={14} />停用客户端模组（{candidates.length}）</button>
        <button className="mc-btn mc-btn-red gap-2 !px-3 !py-2 !text-[10px]" disabled={working || busy} onClick={() => { setMetadataError(''); setMetadataOpen(true); }}><Trash2 size={14} />清理同步信息</button>
      </div>
    </header>
    {!hasDiagnostic && <p className="text-xs text-[#8e9988]">依赖分析完成后，可预览并确认停用客户端模组。</p>}
    {!writable && <div className="text-xs text-[#86947d]">{recoveryNeeded ? '需先解决实例恢复状态' : '实例运行中，文件修改已锁定'}</div>}
    {(error || readError) && <div role="alert" className="flex items-start gap-2 border-2 border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a]"><AlertCircle size={15} className="shrink-0" />{error || readError}</div>}
    <div className="flex flex-wrap gap-3">{[tasks.sync, tasks.diagnosis].filter(Boolean).map(task => <div key={task!.id} className="min-w-64 flex-1 mc-panel-sub p-3">
      <div className="flex items-center justify-between gap-3 text-xs"><button className="flex min-w-0 items-center gap-2 text-[#b6caaa]" onClick={() => { autoLog.current = false; setLog(task!.id); }}>{active(task) ? <Loader2 size={14} className="animate-spin" /> : task!.status === 'succeeded' ? <CheckCircle2 size={14} /> : <AlertCircle size={14} />}{task!.kind === 'sync' ? active(task) ? '信息同步' : '上次同步' : active(task) ? '模组依赖分析' : '上次依赖分析'} · {active(task) ? task!.cancel_requested ? '正在取消' : phases[task!.phase] || '进行中' : statuses[task!.status] || '状态未知'}</button>{active(task) && <button disabled={working || task!.cancel_requested || ['publishing', 'saving'].includes(task!.phase)} className={button} onClick={() => void act(`/operations/${encodeURIComponent(task!.id)}/cancel`)}>取消</button>}</div>
      {active(task) && <><div className="mt-2 h-1 overflow-hidden rounded bg-[#293225]"><div className="h-full bg-[#80bf62] transition-all" style={{ width: `${task!.total ? Math.min(100, (task!.phase === 'hashing' ? task!.hashed : task!.completed) / task!.total * 100) : 0}%` }} /></div><div className="mt-2 flex gap-3 text-[11px] text-[#8c9c83]"><span>{task!.phase === 'hashing' ? task!.hashed : task!.completed} / {task!.total}</span><span className="truncate" title={task!.current_file || undefined}>{task!.current_file || (task!.phase === 'waiting_sync' ? '等待前置同步结束' : '')}</span></div></>}
      {task!.error && <div className="mt-2 text-xs text-[#deae95]">{task!.error}</div>}
    </div>)}</div>
    {log && <div><div className="mb-1 flex justify-end"><button className={button} onClick={() => { autoLog.current = false; setLog(null); }}>收起日志</button></div><OperationLog instanceId={instanceId} logId={log} live={active(selectedTask)} /></div>}
    <div className="flex flex-wrap items-center gap-3"><label className="flex flex-1 items-center gap-2 border-2 border-[#46543b] bg-[#12170f] px-3 py-2 text-[#87997b]"><Search size={14} /><input aria-label="搜索模组" value={query} onChange={event => setQuery(event.target.value)} placeholder="搜索名称、文件或 ID" className="w-full bg-transparent text-xs text-[#c4d2bd] outline-none" /></label><select aria-label="筛选模组" value={filter} onChange={event => setFilter(event.target.value)} className="border-2 border-[#46543b] bg-[#12170f] px-3 py-2 text-xs text-[#b4c5aa]"><option value="all">全部</option><option value="enabled">已启用</option><option value="disabled">已停用</option><option value="problems">依赖分析问题</option></select></div>
    {!data ? <div className="p-10 text-center text-sm text-[#86947b]">正在读取…</div> : !rows.length ? <div className="border-2 border-dashed border-[#46543b] p-10 text-center text-sm text-[#86947b]">{data.counts.pending ? '等待同步模组信息' : data.counts.total ? '没有匹配的模组' : '暂无模组文件'}</div> : <div className="overflow-x-auto border-2 border-black"><table className="w-full text-left text-xs"><thead className="bg-[#1a1e18] text-[#8ea083]"><tr><th className="p-3">模组</th><th className="p-3">状态</th><th className="p-3">环境</th><th className="p-3">依赖分析</th><th className="p-3 text-right">操作</th></tr></thead><tbody>{visible.map(mod => <tr key={mod.file} className="border-t border-black hover:bg-[#1a1e18]/70"><td className="max-w-sm p-3"><button className="group flex w-full items-center gap-3 text-left focus-visible:outline-2 focus-visible:outline-[#87cf69]" aria-label={`查看 ${mod.name || mod.file} 的详细介绍与依赖分析`} onClick={() => setSelected(mod.file)}><ModIcon mod={mod} /><span className="min-w-0"><span className="block truncate font-medium text-[#cad8c2]">{mod.name || mod.file}{mod.is_bridge && <span className="ml-2 text-[10px] text-[#84b66d]">托管 Bridge</span>}{mod.archive_kind === 'loader_library' && <span className="ml-2 border border-[#35535c] bg-[#19262b] px-1.5 py-0.2 font-mono-code text-[10px] text-[#93d2df] cursor-help" title="由归档内 FMLModType 声明识别，不是普通 mods.toml 模组">加载器运行库</span>}</span><span className="mt-1 block truncate text-[10px] text-[#7b8a72]" title={mod.file}>{mod.file}{mod.version ? ` · ${mod.version}` : ''}</span><span className="mt-1 flex items-center gap-1 text-[10px] text-[#87cf69] group-hover:underline"><BookOpen size={12} />详细介绍与依赖分析</span></span></button></td><td className="p-3"><span className={mod.enabled ? 'text-[#94c77c]' : 'text-[#87917e]'}>{mod.enabled ? '已启用' : '已停用'}</span></td><td className="p-3 text-[#9cae91]">{environment(mod.environment)}</td><td className="p-3 text-[#b5bc96]">{diagnosticLabel(mod)}</td><td className="p-3"><div className="flex justify-end gap-3"><button className={button} title={!writable ? '需先停止实例' : undefined} disabled={working || busy || !writable || !mod.toggleable} onClick={() => openModAction(mod, mod.enabled ? 'disable' : 'enable')}>{mod.enabled ? <PowerOff size={14} /> : <Play size={14} />}{mod.enabled ? '停用' : '启用'}</button><button className="mc-btn mc-btn-red !px-2 !py-1 !text-[10px]" disabled={working || busy || !writable || !mod.deletable} onClick={() => openModAction(mod, 'delete')}><Trash2 size={14} />删除</button></div></td></tr>)}</tbody></table></div>}
    {pages > 1 && <div className="flex items-center justify-end gap-3 text-xs text-[#8ea181]"><button className={button} disabled={page === 0} onClick={() => setPage(value => value - 1)}>上一页</button><span>{Math.min(page + 1, pages)} / {pages}</span><button className={button} disabled={page >= pages - 1} onClick={() => setPage(value => value + 1)}>下一页</button></div>}
    {previewOpen && <WorkspaceDialog title="确认停用客户端模组" wide onClose={closePreview}>
      <p className="text-sm leading-7 text-[#bdc7b7]">以下为服务器计算的实际停用清单，包含因必需依赖被停用而受影响的模组。确认后才会执行；文件会保留，但下次启动时不再加载。</p>
      {previewLoading && <div role="status" className="mt-4 flex items-center gap-2 text-xs text-[#9cae91]"><Loader2 size={16} className="animate-spin" />正在获取实际停用清单…</div>}
      {previewError && <p role="alert" className="mt-4 border border-[#684333] bg-[#2b211a] p-3 text-xs leading-6 text-[#edb49a]">{previewError}</p>}
      {preview && <>
        <div className="mt-4 flex flex-wrap gap-3 font-pixel text-xs text-[#e5c158]"><span>初始目标 {preview.candidate_count}</span><span>级联停用 {preview.cascade_count}</span><span>合计 {preview.total_count}</span></div>
        {(['client_candidate', 'mandatory_dependency'] as const).map(reason => <section key={reason} className="mt-5"><h3 className="font-pixel text-xs text-[#c6d6bb]">{reason === 'client_candidate' ? '初始目标 · 客户端模组' : '级联停用 · 必需依赖被停用'}</h3><div className="mt-3 overflow-x-auto border-2 border-black"><table className="w-full min-w-[480px] text-left text-xs"><thead className="bg-[#1a1e18] text-[#8ea083]"><tr><th className="p-3">模组 / 文件</th><th className="p-3">停用原因</th><th className="p-3">关联目标与依赖</th></tr></thead><tbody>{preview.files.filter(item => item.reason === reason).length ? preview.files.filter(item => item.reason === reason).map(item => <tr key={item.file} className="border-t border-black text-[#9cae91]"><td className="p-3"><div className="flex items-start gap-3"><ModIcon mod={data?.mods.find(mod => mod.file === item.file)} /><div className="min-w-0"><div className="break-words text-[#cad8c2]">{data?.mods.find(mod => mod.file === item.file)?.name || item.file}</div><div className="mt-1 break-all font-mono-code text-[10px] text-[#829577]">{item.file}</div></div></div></td><td className="p-3">{item.reason === 'client_candidate' ? '客户端模组' : '必需依赖被停用'}</td><td className="p-3">{item.causes.length ? item.causes.map((cause, index) => {
          const dependencyMod = data?.mods.find(mod => mod.file === cause.file);
          return <div key={`${cause.file}:${cause.dependency}:${index}`} className="flex items-start gap-3 py-2 first:pt-0 last:pb-0">
            <ModIcon mod={dependencyMod} />
            <div className="min-w-0 leading-6"><p className="break-words text-[#cad8c2]">因必需依赖「{dependencyMod?.name || cause.file}」将被停用，需要一并停用</p><details className="mt-1 text-[10px] text-[#829577]"><summary className="cursor-pointer">技术详情</summary><p className="break-all font-mono-code">文件：{cause.file}</p><p className="break-all font-mono-code">依赖标识：{cause.dependency}</p></details></div>
          </div>;
        }) : reason === 'client_candidate' ? '依赖分析中的初始目标' : '服务器未提供具体依赖原因'}</td></tr>) : <tr><td colSpan={3} className="p-3 text-[#819374]">无</td></tr>}</tbody></table></div></section>)}
      </>}
      {disableClientsReason && <p className="mt-4 text-xs text-[#86947d]">{disableClientsReason}</p>}
      <div className="mt-5 flex flex-wrap justify-end gap-3"><button className={button} disabled={batchSubmitting.current} onClick={closePreview}>取消</button><button className={button} disabled={previewLoading || !!disableClientsReason} onClick={() => void fetchPreview()}><RefreshCw size={14} />重新获取清单</button><button className="mc-btn mc-btn-red gap-2 !px-3 !py-2 !text-[10px]" disabled={!preview?.confirmation_token || !preview.total_count || previewLoading || !!disableClientsReason} onClick={() => void submitPreview()}>{batchSubmitting.current ? <><Loader2 size={14} className="animate-spin" />正在停用…</> : <><PowerOff size={14} />确认停用 {preview?.total_count ?? 0} 个模组</>}</button></div>
    </WorkspaceDialog>}
    {modAction && <WorkspaceDialog title={modAction.forceReason ? '强制启用确认' : `${modAction.kind === 'enable' ? '启用' : modAction.kind === 'disable' ? '停用' : '删除'}模组`} compact danger={modAction.kind === 'delete' || !!modAction.forceReason} onClose={() => { if (!modSubmitting.current) setModAction(null); }}>
      <div className="flex items-start gap-4 border-2 border-black bg-[#1d231b] p-4"><ModIcon mod={modAction.mod} /><div className="min-w-0"><h3 className="break-words font-pixel text-sm leading-7 text-[#e5c158]">{modAction.mod.name || modAction.mod.file}</h3><p className="mt-2 break-all font-mono-code text-xs text-[#8e9988]">{modAction.mod.file}</p></div></div>
      <p className="mt-4 text-sm leading-7 text-[#bdc7b7]">{modAction.kind === 'delete' ? '将删除此模组文件，无法通过启用按钮恢复。依赖它的模组可能无法正常加载。' : modAction.kind === 'disable' ? '将停用此模组，保留文件；下次启动时不再加载。依赖它的模组可能受到影响。' : '将启用此模组，下次启动时尝试加载；服务端仍会执行兼容性与文件安全检查。'}</p>
      {modAction.forceReason && <div role="alert" className="mt-3 border border-[#684333] bg-[#2b211a] p-3 text-xs leading-6 text-[#edb49a]"><p>{modAction.forceReason}</p><p>强制启用可能导致启动失败或模组不兼容。只有再次确认才会提交强制启用请求。</p></div>}
      {actionStale && <p role="alert" className="mt-3 text-xs text-[#edb49a]">模组文件或状态已变化，本次确认已过期。请关闭对话框并刷新列表后重新选择。</p>}
      {modActionError && <p role="alert" className="mt-3 text-xs text-[#edb49a]">{modActionError}</p>}
      {(!writable || busy) && <p className="mt-3 text-xs text-[#86947d]">请先停止实例、解决恢复状态并等待活动任务完成。</p>}
      <div className="mt-5 flex justify-end gap-3"><button className={button} disabled={modSubmitting.current} onClick={() => { if (!modSubmitting.current) setModAction(null); }}>取消</button><button className={`${modAction.kind === 'delete' || modAction.forceReason ? 'mc-btn mc-btn-red' : 'mc-btn mc-btn-green'} gap-2 !px-3 !py-2 !text-[10px]`} disabled={working || busy || !writable || actionStale || !actionMod || (modAction.kind === 'delete' ? !actionMod.deletable : !actionMod.toggleable)} onClick={() => void submitModAction()}>{modSubmitting.current ? <><Loader2 size={14} className="animate-spin" />提交中…</> : modAction.forceReason ? '确认强制启用' : modAction.kind === 'delete' ? '确认删除' : modAction.kind === 'disable' ? '确认停用' : '确认启用'}</button></div>
    </WorkspaceDialog>}
    {metadataOpen && <WorkspaceDialog title="清理同步信息" compact danger onClose={() => { if (!metadataSubmitting.current) setMetadataOpen(false); }}>
      <p className="text-sm leading-7 text-[#bdc7b7]">确认清理模组同步信息与依赖分析结果？清理后需要重新同步和依赖分析。</p>
      <p className="mt-3 border-2 border-[#46543b] bg-[#12170f] p-3 text-xs leading-6 text-[#a8bd99]">不会删除 JAR 文件，也不会删除历史事件日志。</p>
      {metadataError && <p role="alert" className="mt-3 text-xs text-[#edb49a]">{metadataError}</p>}
      <div className="mt-5 flex justify-end gap-3"><button className={button} disabled={metadataSubmitting.current} onClick={() => setMetadataOpen(false)}>取消</button><button className="mc-btn mc-btn-red gap-2 !px-3 !py-2 !text-[10px]" disabled={working || busy} onClick={() => void clearMetadata()}>{metadataSubmitting.current ? <><Loader2 size={14} className="animate-spin" />正在清理…</> : '确认清理'}</button></div>
    </WorkspaceDialog>}
    {detail && <ModDetails key={`${instanceId}:${detail.file}`} mod={detail} allMods={data?.mods || []} onSelectMod={setSelected} base={base} onClose={() => setSelected(null)} />}
  </section>;
};

const ModDetails: React.FC<{ mod: Mod; base: string; onClose: () => void; allMods?: Mod[]; onSelectMod?: (file: string) => void }> = ({ mod, base, onClose, allMods = [], onSelectMod }) => {
  const [detailTab, setDetailTab] = useState<'description' | 'dependencies'>('description');
  const handleSelectMod = (file: string) => {
    setProvider('');
    setExternal(null);
    onSelectMod?.(file);
  };
  const [description, setDescription] = useState<{ body: string; format: string } | null>(null);
  const [provider, setProvider] = useState('');
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState('');
  const [retry, setRetry] = useState(0);
  const [external, setExternal] = useState<string | null>(null);
  const providers = Array.from(new Set(mod.platforms.map(item => item.provider).filter(source => ['modrinth', 'curseforge'].includes(source))));
  const website = useMemo(() => {
    const association = mod.platforms.find(item => item.provider === provider);
    try {
      const url = new URL(association?.url || '');
      const hosts = provider === 'curseforge' ? ['curseforge.com', 'www.curseforge.com'] : provider === 'modrinth' ? ['modrinth.com', 'www.modrinth.com'] : [];
      return url.protocol === 'https:' && !url.username && !url.password && !url.port && hosts.includes(url.hostname) ? url.href : undefined;
    } catch { return undefined; }
  }, [mod.platforms, provider]);
  const openLink = (raw: string) => {
    const url = safeLink(raw);
    if (!url) { setExternal('该链接不受支持，仅允许 HTTP / HTTPS 地址。'); return; }
    const association = mod.platforms.find(item => safeLink(item.url) === url && providers.includes(item.provider));
    if (association) { setProvider(association.provider); setRetry(value => value + 1); }
    else setExternal(url);
  };
  useEffect(() => {
    if (!provider) return;
    const controller = new AbortController(); setLoading(true); setError(''); setDescription(null);
    void request<{ body: string; format: string }>(`${base}/${encodeURIComponent(mod.file)}/description?provider=${encodeURIComponent(provider)}`, 'GET', undefined, controller.signal).then(value => { if (!['html', 'markdown'].includes(value.format) || typeof value.body !== 'string') throw new Error('平台介绍格式无法识别'); if (!controller.signal.aborted) setDescription(value); }).catch(error => { if (!controller.signal.aborted) setError(error instanceof Error ? error.message : '读取介绍失败'); }).finally(() => { if (!controller.signal.aborted) setLoading(false); });
    return () => controller.abort();
  }, [provider, base, mod.file, retry]);
  const html = useMemo(() => description ? description.format === 'html' ? sanitizeHtmlLinks(description.body) : renderMarkdownToHtml(description.body) : '', [description]);
  return <>
    <WorkspaceDialog title="模组详情" onClose={onClose}>
    <section className="border-2 border-black bg-[#1d231b] p-4 sm:p-5"><ModHeading mod={mod} /></section>
    <section className="mt-5 border-2 border-black bg-[#1a2017] p-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h4 className="font-pixel text-xs text-[#e5c158]">本地模组信息</h4>
        {mod.archive_kind === 'loader_library' && (
          <span
            className="border border-[#35535c] bg-[#19262b] px-2 py-0.5 font-mono-code text-[10px] text-[#93d2df] cursor-help"
            title="由归档内 FMLModType 声明识别，不是普通 mods.toml 模组"
          >
            加载器运行库
          </span>
        )}
      </div>
      <dl className="mt-4 grid gap-4 text-xs sm:grid-cols-2">{[['文件', mod.file], ['模组 ID', mod.mod_id || '未声明'], ['作者', mod.authors?.join('、') || '未提供'], ['大小', `${(mod.size / 1024 / 1024).toFixed(2)} MiB`]].map(([label, value]) => <div key={label} className="min-w-0"><dt className="text-[#8e9988]">{label}</dt><dd className="mt-1 break-all leading-6 text-[#c8d6bf]">{value}</dd></div>)}</dl>
    </section>
    <div className="mt-5"><button className={button} disabled={!providers.length} title={!providers.length ? '尚未关联平台介绍，请先同步模组信息' : undefined} onClick={() => { setProvider(providers.includes('modrinth') ? 'modrinth' : providers[0]); setRetry(value => value + 1); }}><BookOpen size={16} />模组详细介绍</button></div>
    <section className="mt-5 border-2 border-black bg-[#1a2017] p-4">
      <div className="flex flex-wrap items-center justify-between gap-3 mb-3">
        <h4 className="font-pixel text-xs text-[#c6d6bb]">兼容性与模组依赖分析</h4>
        <span className="border border-[#46543b] bg-[#1a1e18] px-2 py-1 text-[10px] text-[#b5bc96]">{diagnosticLabel(mod)}</span>
      </div>
      {mod.diagnosis?.incompatible_reason && <p className="mb-3 text-xs text-[#c4aa8b]">{mod.diagnosis.incompatible_reason}</p>}
      <ModDependenciesView mod={mod} allMods={allMods} onSelectMod={handleSelectMod} />
    </section>
    <details className="mt-5 border-t border-[#2b3b23] pt-3 text-xs text-[#829577]"><summary className="cursor-pointer">文件校验信息</summary><div className="mt-2 break-all font-mono-code">SHA-1: {mod.hashes.sha1}</div><div className="mt-2 break-all font-mono-code">SHA-512: {mod.hashes.sha512}</div>{mod.synced_ms && <div className="mt-2">同步时间：{new Date(mod.synced_ms).toLocaleString()}</div>}{mod.parse_error && <div className="mt-2 text-[#c5ad88]">{mod.parse_error}</div>}</details>
    </WorkspaceDialog>
    {provider && <WorkspaceDialog title="模组详细介绍" layout="detail" onClose={() => setProvider('')}>
      <section className="border-b-2 border-black bg-[#1d231b] px-5 py-6 sm:px-8 sm:py-8"><ModHeading mod={mod} provider={provider} /></section>
      <div className="grid items-start gap-6 p-4 sm:p-8 lg:grid-cols-[minmax(0,1fr)_300px] lg:gap-8">
        <aside className="order-first min-w-0 border-2 border-black bg-[#1a2017] p-4 sm:p-5 lg:order-last lg:sticky lg:top-6">
          <h4 className="font-pixel text-xs text-[#e5c158]">介绍来源与本地版本</h4>
          <div role="group" aria-label="介绍平台" className="mt-5 flex flex-wrap gap-2">{providers.map(source => <button key={source} aria-pressed={provider === source} className={`${button} ${provider === source ? '!border-[#87cf69] !text-[#c8edb6]' : ''}`} onClick={() => setProvider(source)}>{platformLabel(source)}</button>)}</div>
          {website ? <a className={`${button} mt-3 w-full`} href={website} target="_blank" rel="noopener noreferrer" title="在新标签页打开对应模组页面"><ExternalLink size={14} />访问 {platformLabel(provider)} 网页</a> : <button className={`${button} mt-3 w-full`} disabled title="平台尚未提供有效的对应模组网页链接"><ExternalLink size={14} />访问 {platformLabel(provider)} 网页</button>}
          <dl className="mt-5 space-y-3 text-xs">{[['本地版本', mod.version || '未声明'], ['环境', environment(mod.environment)], ['作者', mod.authors?.join('、') || '未提供'], ['文件', mod.file]].map(([label, value]) => <div key={label} className="flex justify-between gap-4"><dt className="shrink-0 text-[#8e9988]">{label}</dt><dd className="min-w-0 break-all text-right">{value}</dd></div>)}</dl>
          <button className={`${button} mt-6 w-full`} disabled={loading} onClick={() => setRetry(value => value + 1)}>重新获取介绍</button>
          <button onClick={() => setDetailTab(t => t === 'description' ? 'dependencies' : 'description')} className={`${button} mt-3 w-full`}>{detailTab === 'description' ? '查看模组双向依赖' : '返回详细介绍与玩法'}</button>
          <button onClick={() => setProvider('')} className={`${button} mt-3 w-full`}>返回模组信息</button>
        </aside>
        <main className="min-w-0">
          <div className="mb-6 flex flex-wrap items-center justify-between gap-3 border-b-2 border-black">
            <div className="flex gap-2">
              <button
                type="button"
                onClick={() => setDetailTab('description')}
                className={`px-3 py-3 text-xs sm:px-5 sm:text-sm font-medium border-b-2 transition-colors ${
                  detailTab === 'description'
                    ? 'border-[#87cf69] bg-[#2a3524] text-[#c8edb6]'
                    : 'border-transparent text-[#8e9988] hover:text-[#cad8c2]'
                }`}
              >
                介绍与玩法
              </button>
              <button
                type="button"
                onClick={() => setDetailTab('dependencies')}
                className={`px-3 py-3 text-xs sm:px-5 sm:text-sm font-medium border-b-2 transition-colors ${
                  detailTab === 'dependencies'
                    ? 'border-[#87cf69] bg-[#2a3524] text-[#c8edb6]'
                    : 'border-transparent text-[#8e9988] hover:text-[#cad8c2]'
                }`}
              >
                模组双向依赖
              </button>
            </div>
          </div>
          {detailTab === 'dependencies' ? (
            <div className="border-2 border-black bg-[#1a2017] p-4">
              <ModDependenciesView mod={mod} allMods={allMods} onSelectMod={handleSelectMod} />
            </div>
          ) : (
            loading ? <div role="status" className="flex items-center gap-2 py-12 text-sm text-[#8e9988]"><Loader2 size={18} className="animate-spin" />正在读取平台详细介绍…</div> : error ? <div role="alert" className="border border-[#684333] bg-[#2b211a] p-4 text-sm text-[#edb49a]"><p>{error}</p><button className={`${button} mt-3`} onClick={() => setRetry(value => value + 1)}>重试</button></div> : description && (description.body.trim() ? <div className="break-words text-sm leading-7 text-[#bdc7b7] [&_h1]:my-5 [&_h1]:text-xl [&_h1]:text-white [&_h2]:my-4 [&_h2]:text-lg [&_h2]:text-[#e5c158] [&_h3]:my-3 [&_h3]:text-base [&_p]:my-3 [&_ul]:list-disc [&_ul]:pl-5 [&_ol]:list-decimal [&_ol]:pl-5 [&_a]:text-[#87cf69] [&_a]:underline [&_img]:max-w-full [&_img]:h-auto [&_pre]:overflow-x-auto [&_pre]:bg-[#141812] [&_pre]:p-3 [&_code]:font-mono-code [&_table]:block [&_table]:overflow-x-auto [&_td]:border [&_td]:border-[#35402e] [&_td]:p-2 [&_th]:border [&_th]:border-[#35402e] [&_th]:p-2" onClick={event => { const anchor = (event.target as Element).closest('a'); if (anchor) { event.preventDefault(); openLink(anchor.getAttribute('href') || ''); } }} onAuxClick={event => { if ((event.target as Element).closest('a')) event.preventDefault(); }} dangerouslySetInnerHTML={{ __html: html }} /> : <p className="py-12 text-sm text-[#8e9988]">该模组在平台上暂未提供详细介绍。</p>)
          )}
        </main>
      </div>
    </WorkspaceDialog>}
    {external && <WorkspaceDialog title="外部链接" compact onClose={() => setExternal(null)}>
      <p className="text-sm leading-7 text-[#bdc7b7]">此链接不会自动打开。可复制地址后自行访问，或返回阅读已关联平台的详细介绍。</p>
      <label className="mt-4 block text-xs text-[#8e9988]">链接地址<input aria-label="外部链接地址" readOnly value={external} onFocus={event => event.currentTarget.select()} className="mt-2 w-full border-2 border-[#46543b] bg-[#12170f] p-3 font-mono-code text-xs text-[#e8ece1]" /></label>
      <button className={`${button} mt-4`} onClick={() => setExternal(null)}>返回介绍</button>
    </WorkspaceDialog>}
  </>;
};
