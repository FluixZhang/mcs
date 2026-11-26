import { useEffect, useRef, useState } from 'react';
import { backupRequest, intervals, message, validSettings, type Settings } from './api';

export function BackupSettings({url}: {url: string}) {
  const [draft, setDraft] = useState<Settings>();
  const [initial, setInitial] = useState<Settings>();
  const [error, setError] = useState('');
  const [revision, setRevision] = useState(0);
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState(false);
  const lock = useRef(false);
  useEffect(()=>{
    const c = new AbortController(); setError('');
    backupRequest<Settings>(url,'GET',undefined,c.signal).then(s=>{if (!c.signal.aborted) {setDraft(s);setInitial(s);}}).catch(e=>{if (!c.signal.aborted) setError(message(e));});
    return ()=>c.abort();
  }, [url,revision]);
  const change = (patch: Partial<Settings>) => { setError(''); setDraft(s=>s && {...s,...patch}); setSaved(false); };
  const save = async () => {
    if (lock.current || !draft || !validSettings(draft)) return;
    lock.current=true; setSaving(true); setError('');
    try { const s = await backupRequest<Settings>(url,'PUT',draft); setDraft(s);setInitial(s);setSaved(true); }
    catch (e) {setError(message(e));} finally {lock.current=false;setSaving(false);}
  };
  const dirty = !!draft && JSON.stringify(draft) !== JSON.stringify(initial);
  const valid = !!draft && validSettings(draft);
  const saveBlockedReason = saving ? '正在保存策略' : !valid ? '请填写有效的间隔、空间上限与保留份数' : !dirty ? '没有未保存的修改' : '';
  return <section className="mc-panel p-4 space-y-3">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <div className="flex items-center gap-2">
        <h3 className="font-bold">备份策略</h3>
        {draft && <span className={`border px-1.5 py-0.5 text-[11px] font-mono-code ${draft.enabled ? 'border-[#2d5a2b] bg-[#142614] text-[#7be068]' : 'border-[#30372d] bg-[#171a16] text-[#9aa695]'}`}>{draft.enabled ? '已启用' : '未启用'}</span>}
      </div>
      {draft && !draft.enabled && !dirty && <span className="text-xs text-[#8e9988]">开启自动备份后可配置间隔与保留策略</span>}
    </div>
    {error && <p role="alert" className="text-red-300">{error} {!draft && <button onClick={()=>setRevision(v=>v+1)}>重试</button>}</p>}
    {!draft ? !error && <p role="status">加载中…</p> : <fieldset disabled={saving} className="flex flex-wrap items-end gap-x-5 gap-y-3">
      <label className="inline-flex cursor-pointer gap-2 items-center self-center font-bold"><span className="relative inline-flex">
        <input role="switch" className="peer absolute inset-0 z-10 size-full cursor-pointer opacity-0" type="checkbox" checked={draft.enabled} onChange={e=>change({enabled:e.target.checked})}/>
        <span className="h-6 w-11 border-2 border-black bg-[#464c40] peer-checked:bg-[#548a3f] peer-focus-visible:outline-2 peer-focus-visible:outline-white"/>
        <span className="pointer-events-none absolute left-1 top-1 size-4 bg-[#e3eadb] transition-transform peer-checked:translate-x-5"/>
      </span>自动备份</label>
      {(draft.enabled || dirty) && <>
        <label>备份间隔<select className="backup-field" value={draft.interval_minutes} onChange={e=>change({interval_minutes:Number(e.target.value)})}>{intervals.map(m=><option key={m} value={m}>{m<60?`${m} 分钟`:`${m/60} 小时`}</option>)}</select></label>
        <label>空间上限 (GiB)<input type="number" className="backup-field" min={1} max={1048576} value={draft.max_storage_gb || ''} onChange={e=>change({max_storage_gb:Number(e.target.value)})}/></label>
        <label>保留份数<input type="number" className="backup-field" min={1} max={1000000} value={draft.max_count || ''} onChange={e=>change({max_count:Number(e.target.value)})}/></label>
        <button type="button" className="mc-btn mc-btn-green" disabled={!valid || !dirty} title={saveBlockedReason || '保存备份策略'} onClick={save}>{saving?'保存中…':'保存策略'}</button>
      </>}
      {saved && <span role="status" className="text-green-300">已保存</span>}
    </fieldset>}
  </section>;
}
