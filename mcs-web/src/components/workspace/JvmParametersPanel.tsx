import { useCallback, useEffect, useState } from 'react';
import { AlertTriangle, CheckCircle2, Cpu, FileInput, Lock, Plus, RefreshCw, Save, Trash2 } from 'lucide-react';
import { memoryPayload, rawFlagProblem, splitMemory, type MemoryUnit } from '../../utils/jvm-input';

type Row = { index: number; value: string; kind: string; editable: boolean; source: string; file: string | null; line: number | null; lock_reason: string | null };
type View = { revision: string; java_path: string; xms: string | null; xmx: string | null; rows: Row[]; warnings: string[]; editable: boolean; has_argfile: boolean };
type JavaInfo = { recommended_major: number; actual_major: number | null; source: string; warnings: string[] };
type Memory = { value: string; unit: MemoryUnit };
type Draft = { value: string; origin?: Row };
const inputClass = 'bg-[#10140e] border border-[#454e3e] px-3 py-2 text-xs text-[#e6eddf] outline-none focus:border-[#79b35f] disabled:opacity-50';
function sourceLabel(row?: Row, changed = false): string {
  if (!row) return '用户新增（待保存）';
  if (changed) return '用户修改（待保存）';
  if (row.file) return `${row.file}${row.line ? `:${row.line}` : ''}`;
  return ({ platform_default: '平台默认', platform_managed: '平台托管', user: '用户设置', legacy: '既有配置 · 来源未记录' } as Record<string, string>)[row.source] || row.source;
}
function MemoryControl({ label, memory, onChange, disabled }: { label: string; memory: Memory; onChange: (v: Memory) => void; disabled: boolean }) {
  return <label className="block mc-card space-y-2">
    <span className="text-xs font-bold text-[#dfe8d7]">{label}</span>
    <div className="flex gap-2">
      <input aria-label={label} className={`${inputClass} flex-1 min-w-0`} value={memory.value} disabled={disabled} placeholder="2048MB 或 4GB"
        onChange={e => onChange({ ...memory, value: e.target.value })}
        onBlur={() => { if (/^\d+\s*(M|G|MB|GB)$/i.test(memory.value.trim())) onChange(splitMemory(memory.value)); }} />
      <select aria-label={`${label}单位`} className={inputClass} value={memory.unit} disabled={disabled} onChange={e => onChange({ value: splitMemory(memory.value).value, unit: e.target.value as MemoryUnit })}>
        <option>MB</option><option>GB</option>
      </select>
    </div>
  </label>;
}

export function JvmParametersPanel({ instanceId, serverState, onSaved }: { instanceId: string; serverState: string; onSaved: () => void }) {
  const [view, setView] = useState<View | null>(null);
  const [xms, setXms] = useState<Memory>({ value: '', unit: 'MB' });
  const [xmx, setXmx] = useState<Memory>({ value: '', unit: 'MB' });
  const [flags, setFlags] = useState<Draft[]>([]);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [confirmImport, setConfirmImport] = useState(false);
  const [javaInfo, setJavaInfo] = useState<JavaInfo | null>(null);
  const [javaError, setJavaError] = useState('');
  const [confirmJava, setConfirmJava] = useState(false);
  const url = `/api/instances/${encodeURIComponent(instanceId)}/launch-parameters`;
  const adopt = useCallback((next: View) => {
    setView(next); setXms(splitMemory(next.xms)); setXmx(splitMemory(next.xmx));
    setFlags(next.rows.filter(r => r.kind === 'jvm_flag').map(r => ({ value: r.value, origin: r })));
  }, []);
  const load = useCallback(async (signal?: AbortSignal) => {
    setLoading(true); setError('');
    try {
      const response = await fetch(url, { credentials: 'include', signal });
      const data = await response.json();
      if (!response.ok) throw new Error(data.message || '无法读取启动参数');
      if (!signal?.aborted) adopt(data);
    } catch (e) { if (!signal?.aborted) setError(e instanceof Error ? e.message : '读取失败'); }
    finally { if (!signal?.aborted) setLoading(false); }
  }, [url, adopt]);
  useEffect(() => { const controller = new AbortController(); void load(controller.signal); return () => controller.abort(); }, [load, serverState]);
  const loadJava = useCallback(async (signal?: AbortSignal) => {
    try {
      setJavaError(''); setJavaInfo(null);
      const response = await fetch(`/api/instances/${encodeURIComponent(instanceId)}/java-runtime`, { credentials: 'include', signal });
      const data = await response.json();
      if (!response.ok) throw new Error(data.message || data.error || '无法读取 Java 主版本信息');
      if (!signal?.aborted) setJavaInfo(data);
    } catch (e) { if (!signal?.aborted) setJavaError(e instanceof Error ? e.message : '无法读取 Java 信息'); }
  }, [instanceId]);
  useEffect(() => { const controller = new AbortController(); void loadJava(controller.signal); return () => controller.abort(); }, [loadJava]);
  const editable = !!view?.editable && ['STOPPED', 'CRASHED'].includes(serverState) && !busy && !loading;
  const flagErrors = flags.map(f => rawFlagProblem(f.value));
  const managedRows = view ? view.rows.filter(r => r.kind !== 'jvm_flag') : [];
  const hasFlagError = flagErrors.some(Boolean);
  const dirty = !!view && (
    memoryPayload(xms.value, xms.unit) !== (view.xms ?? null) ||
    memoryPayload(xmx.value, xmx.unit) !== (view.xmx ?? null) ||
    JSON.stringify(flags.map(f => f.value.trim()).filter(Boolean)) !==
      JSON.stringify(view.rows.filter(r => r.kind === 'jvm_flag').map(r => r.value.trim()).filter(Boolean))
  );
  const editBlockedReason = busy
    ? '正在保存或切换中，请稍候'
    : loading
      ? '正在读取启动参数'
      : !['STOPPED', 'CRASHED'].includes(serverState)
        ? '请先停止实例后再编辑启动参数'
        : !view?.editable
          ? '请先完成实例中断恢复后再编辑参数'
          : '';
  const saveBlockedReason = editBlockedReason || (hasFlagError ? '请先修正标红的参数' : !dirty ? '没有未保存的修改' : '');
  const submit = async (importFile: boolean) => {
    if (!view || !editable) return;
    setBusy(true); setError(''); setNotice(''); setConfirmImport(false);
    try {
      if (!importFile && flagErrors.some(Boolean)) throw new Error('请先修正标红的参数');
      const body = importFile ? { revision: view.revision } : {
        revision: view.revision, xms: memoryPayload(xms.value, xms.unit), xmx: memoryPayload(xmx.value, xmx.unit), flags: flags.map(f => f.value.trim()).filter(Boolean),
      };
      const response = await fetch(importFile ? `${url}/import` : url, { method: importFile ? 'POST' : 'PUT', credentials: 'include',
        headers: { 'Content-Type': 'application/json', 'X-MCS-Request': '1' }, body: JSON.stringify(body) });
      const data = await response.json();
      if (!response.ok) throw new Error(data.message || '保存失败');
      adopt(data); setNotice('已校验并保存；下次启动生效，本次没有启动游戏。'); onSaved();
    } catch (e) { setError(e instanceof Error ? e.message : '保存失败'); }
    finally { setBusy(false); }
  };
  const switchJava = async () => {
    if (!editable || !view) return;
    setBusy(true); setConfirmJava(false); setError(''); setNotice('正在准备推荐 Java…');
    try {
      const response = await fetch(`/api/instances/${encodeURIComponent(instanceId)}/java-runtime/recommended`, { method: 'POST', credentials: 'include',
        headers: { 'Content-Type': 'application/json', 'X-MCS-Request': '1' }, body: JSON.stringify({ revision: view.revision }) });
      const data = await response.json();
      if (!response.ok) throw new Error(data.message || data.error || '切换 Java 失败');
      adopt(data); setNotice('已切换到推荐 Java 主版本，原启动参数未改动；可继续导入或校验参数。没有启动游戏。'); onSaved(); void loadJava();
    } catch (e) { setNotice(''); setError(e instanceof Error ? e.message : '切换失败'); }
    finally { setBusy(false); }
  };
  return <section className="mc-panel min-w-0 p-5 space-y-5 font-mono-code">
    <header className="mc-section-header flex-wrap gap-3 -mx-5 -mt-5 mb-5 px-5 py-3">
      <h2 className="ui-panel-title flex items-center gap-2"><Cpu size={16} className="shrink-0 text-[#e5c158]" />JVM 启动参数</h2>
      <button type="button" className="ui-btn ui-btn-icon mc-btn-gray" aria-label="刷新 JVM 启动参数" title="刷新 JVM 启动参数" disabled={busy || loading} onClick={() => { setNotice(''); void load(); void loadJava(); }}><RefreshCw size={16} className={loading ? 'animate-spin' : ''} /></button>
    </header>
    {error && <div role="alert" className="border border-[#7b3333] bg-[#2a1515] p-3 text-xs text-[#ffb0b0] whitespace-pre-wrap flex gap-2"><AlertTriangle size={16} className="shrink-0" />{error}</div>}
    {notice && <div role="status" className="border border-[#456534] bg-[#172313] p-3 text-xs text-[#a6db8e] flex gap-2"><CheckCircle2 size={16} />{notice}</div>}
    {loading && <div className="text-xs text-[#a6b099]">正在读取实际启动配置…</div>}
    {view && <>
      {javaInfo ? <div className="border border-[#343d2d] p-3 space-y-2 text-xs text-[#b6c6a9]">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <p>当前 Java：{javaInfo.actual_major ?? '未知'} · 推荐 Java：{javaInfo.recommended_major} · 来源：{javaInfo.source === 'mojang' ? 'Mojang javaVersion' : '内置规则（降级）'}</p>
          {javaInfo.actual_major !== javaInfo.recommended_major && <button type="button" className="ui-btn ui-btn-sm mc-btn-cyan" disabled={!editable} title={editBlockedReason || `切换到推荐 Java ${javaInfo.recommended_major}`} onClick={() => { setConfirmJava(true); setConfirmImport(false); }}>切换到推荐 Java {javaInfo.recommended_major}</button>}
        </div>
        <div className="flex items-center gap-1.5 text-[11px] text-[#8e9988] min-w-0">
          <Lock size={11} className="shrink-0" />
          <code className="truncate text-[#cad8c2]" title={view.java_path}>{view.java_path}</code>
        </div>
        {javaInfo.warnings.map((w, i) => <p key={i} className="text-[#e5c158]">{w}</p>)}
      </div> : (
        <div className="border border-[#343d2d] p-3 text-[11px] text-[#a6b099]"><div className="flex gap-2 items-center"><Lock size={12} />Java 路径</div><code className="mt-1 block break-all text-[#d8e3d0]">{view.java_path}</code></div>
      )}
      {javaError && <p className="text-xs text-[#e5c158]">Java 版本信息暂不可用：{javaError}</p>}
      {confirmJava && <div role="alert" className="border border-[#6e561c] p-3 space-y-3 text-xs text-[#e5c158]"><p>切换到 Java {javaInfo?.recommended_major}，缺失时下载。未保存的修改将丢弃。</p><div className="flex flex-wrap gap-2"><button type="button" disabled={!editable} title={editBlockedReason || undefined} className="ui-btn mc-btn mc-btn-green" onClick={() => void switchJava()}>确认切换</button><button type="button" className="ui-btn mc-btn-gray" onClick={() => setConfirmJava(false)}>取消</button></div></div>}
      {!view.editable && <p className="text-xs text-[#e5c158]">请先停止实例并完成中断恢复，再编辑参数。</p>}
      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
        <MemoryControl label="初始堆内存 (-Xms)" memory={xms} onChange={setXms} disabled={!editable} />
        <MemoryControl label="最大堆内存 (-Xmx)" memory={xmx} onChange={setXmx} disabled={!editable} />
      </div>
      <section className="space-y-3" aria-labelledby="jvm-flags-title">
        <div className="flex flex-wrap justify-between items-center gap-3">
          <h3 id="jvm-flags-title" className="text-sm text-[#e6eddf]">JVM 调优参数</h3>
          <button type="button" className="ui-btn ui-btn-sm mc-btn-gray" disabled={!editable} title={editBlockedReason || '新增一条 JVM 调优参数'} onClick={() => setFlags([...flags, { value: '' }])}><Plus size={14} />添加参数</button>
        </div>
        <div className="overflow-x-auto border-2 border-black mc-scrollbar">
          <table className="w-full min-w-[560px] text-left text-xs" aria-label="JVM 调优参数">
            <thead className="bg-[#1a1e18] text-[#8ea083]"><tr><th scope="col" className="p-3">参数</th><th scope="col" className="w-60 p-3">来源</th><th scope="col" className="w-20 p-3 text-right">操作</th></tr></thead>
            <tbody>
              {flags.map((flag, index) => <tr key={index} className="border-t border-black hover:bg-[#1a1e18]/70">
                <td className="p-3">
                  <input aria-label={`JVM 参数 ${index + 1}`} aria-invalid={!!flagErrors[index]} aria-describedby={flagErrors[index] ? `jvm-flag-error-${index}` : undefined} value={flag.value} disabled={!editable} className={`${inputClass} w-full ${flagErrors[index] ? 'border-red-500' : ''}`} placeholder="-XX:+UseG1GC" onChange={e => setFlags(flags.map((f, i) => i === index ? { ...f, value: e.target.value } : f))} />
                  {flagErrors[index] && <p id={`jvm-flag-error-${index}`} className="text-[10px] text-[#ff9090] mt-1">{flagErrors[index]}</p>}
                </td>
                <td className="p-3 break-all text-[#9cae91]">{sourceLabel(flag.origin, !!flag.origin && flag.origin.value !== flag.value)}</td>
                <td className="p-3 text-right"><button type="button" aria-label={`删除参数 ${index + 1}`} title={editBlockedReason || '移除该调优参数'} className="ui-btn ui-btn-icon ui-btn-danger" disabled={!editable} onClick={() => setFlags(flags.filter((_, i) => i !== index))}><Trash2 size={16} /></button></td>
              </tr>)}
              {flags.length === 0 && <tr className="border-t border-black"><td colSpan={3} className="p-8 text-center text-[#86947b]">暂无 JVM 调优参数</td></tr>}
            </tbody>
          </table>
        </div>
      </section>
      <details open={managedRows.length <= 4} className="border border-[#343d2d] bg-[#161a14]">
        <summary id="jvm-preview-title" className="cursor-pointer select-none px-3 py-2 text-sm text-[#a6b099] hover:text-white flex items-center justify-between gap-2">
          <span>启动参数预览（{managedRows.length} 项平台托管参数）</span>
        </summary>
        <div className="overflow-x-auto border-t-2 border-black mc-scrollbar">
          <table className="w-full min-w-[560px] text-left text-xs" aria-label="启动参数预览">
            <thead className="bg-[#1a1e18] text-[#8ea083]"><tr><th scope="col" className="p-3">参数</th><th scope="col" className="w-60 p-3">来源</th></tr></thead>
            <tbody>
              {managedRows.map(row => <tr key={row.index} className="border-t border-black hover:bg-[#1a1e18]/70">
                <td className="p-3"><code className="break-all text-[#cad8c2]">{row.value}</code>{row.lock_reason && <div className="mt-1 flex items-center gap-1 text-[10px] text-[#7b8a72]"><Lock size={12} className="shrink-0" />{row.lock_reason}</div>}</td>
                <td className="p-3 break-all text-[#9cae91]">{sourceLabel(row)}</td>
              </tr>)}
              {managedRows.length === 0 && <tr className="border-t border-black"><td colSpan={2} className="p-8 text-center text-[#86947b]">暂无启动参数</td></tr>}
            </tbody>
          </table>
        </div>
      </details>
      {view.warnings.length > 0 && <div className="border border-[#6e561c] p-3 text-[11px] text-[#e5c158] space-y-1"><strong>未导入的参数</strong>{view.warnings.map((w, i) => <p key={i}>{w}</p>)}</div>}
      {confirmImport && <div role="alert" className="border border-[#6e561c] p-3 text-xs text-[#e5c158] space-y-3"><p>导入 user_jvm_args.txt，将替换重复参数及内存设置。未保存的修改将丢弃。</p><div className="flex flex-wrap gap-2"><button type="button" className="ui-btn mc-btn mc-btn-green" disabled={!editable} title={editBlockedReason || undefined} onClick={() => void submit(true)}>确认导入并校验</button><button type="button" className="ui-btn mc-btn-gray" onClick={() => setConfirmImport(false)}>取消</button></div></div>}
      <footer className="flex items-center justify-end gap-4 border-t border-[#343d2d] pt-4">
        <div className="flex flex-wrap gap-2">{view.has_argfile && <button type="button" className="ui-btn mc-btn-gray" disabled={!editable} title={editBlockedReason || '从 user_jvm_args.txt 导入参数'} onClick={() => setConfirmImport(true)}><FileInput size={14} />从文件导入</button>}<button type="button" className="ui-btn mc-btn mc-btn-green" disabled={!editable || hasFlagError || !dirty} title={saveBlockedReason || '校验并保存 JVM 启动参数'} onClick={() => void submit(false)}><Save size={14} />{busy ? '校验与保存中…' : '校验并保存'}</button></div>
      </footer>
    </>}
  </section>;
}
