import { useEffect, useRef, useState } from 'react';
import { Archive, Check, CircleAlert, Loader2 } from 'lucide-react';
import { cancelPatch, confirmPatch, isTerminal, patchPhases, readPatch, type Decision, type PatchTask } from './patchApi';
import { PatchFiles } from './PatchFiles';
import './patch-files.css';
import './transfer.css';

const message = (e:unknown) => e instanceof Error ? e.message : '读取任务失败';
export function usePatchTask(instanceId:string, operationId:string|null) {
  const [task,setTask] = useState<PatchTask|null>(null);
  const [error,setError] = useState('');
  const [revision,setRevision] = useState(0);
  useEffect(()=>{
    if (!operationId) { setTask(null); setError(''); return; }
    const controller = new AbortController(); let timer:number;
    async function poll() {
      let finished = false;
      try {
        const next = await readPatch(instanceId,operationId!,controller.signal);
        if (!controller.signal.aborted) { setTask(next); setError(''); finished = isTerminal(next.phase); }
      } catch(e) { if (!controller.signal.aborted) setError(message(e)); }
      if (!controller.signal.aborted && !finished) timer = window.setTimeout(poll,1200);
    }
    void poll(); return ()=>{ controller.abort(); clearTimeout(timer); };
  },[instanceId,operationId,revision]);
  return { task:task?.operation_id === operationId ? task : null,error,refresh:()=>setRevision(v=>v+1) };
}
type Props = {instanceId:string; operationId:string; writable:boolean};
export function PatchOperationPanel(props:Props) {
  const state = usePatchTask(props.instanceId,props.operationId);
  return <PatchTaskPanel {...props} {...state}/>;
}
export function PatchTaskPanel({instanceId,operationId,writable,task,error,refresh,onCancelAccepted}: Props & {onCancelAccepted?: () => void} & ReturnType<typeof usePatchTask>) {
  const [choices,setChoices] = useState(new Map<string,Decision>());
  const [pending,setPending] = useState(false);
  const [submittedPhase,setSubmittedPhase] = useState('');
  const [actionError,setActionError] = useState('');
  const locked = useRef(false);
  async function submit(cancel=false) {
    if (locked.current || !task || (!cancel && !writable)) return;
    locked.current=true; setPending(true); setActionError('');
    try { if (cancel) { await cancelPatch(instanceId,operationId); onCancelAccepted?.(); } else await confirmPatch(instanceId,operationId,choices); setSubmittedPhase(task.phase); }
    catch(e) { setActionError(message(e)); }
    finally { refresh(); locked.current=false; setPending(false); }
  }
  const review = task?.phase === 'awaiting_confirmation';
  const items = task?.items ?? [];
  const conflicts = items.filter(i=>i.conflict);
  const busy = pending || submittedPhase === task?.phase;
  const ready = review && !!task?.items && conflicts.every(i=>choices.has(i.path));
  const live = task && !isTerminal(task.phase);
  return <section className="file-transfer-dialog font-mono-code" aria-label="Patch 任务">
    {task ? <div className="file-transfer-summary-card">
      <div className="file-transfer-summary-row"><strong className="flex items-center gap-2 break-all"><Archive size={16}/>{task.filename}</strong>
        <span className="file-transfer-mode-badge" role="status">{review ? <CircleAlert size={13}/> : live ? <Loader2 size={13} className="animate-spin"/> : task.phase === 'succeeded' ? <Check size={13}/> : null}{patchPhases[task.phase] || task.phase}</span></div>
      {live && !review && <div className="flex items-center gap-2"><div role="progressbar" aria-label="任务进度" aria-valuemin={0} aria-valuemax={task.total || undefined} aria-valuenow={task.total ? task.completed : undefined} className="mc-progress-bar flex-1">{task.total ? <div className="mc-progress-fill-running" style={{ width: `${Math.min(100, Math.floor(task.completed * 100 / task.total))}%` }} /> : <div className="mc-progress-fill-running mc-progress-fill-indeterminate" />}</div>{!!task.total && <small className="font-mono-code text-[#a4ad9f]">{Math.min(100,Math.floor(task.completed*100/task.total))}%</small>}</div>}
    </div> : <span role="status">读取任务中…</span>}
    {(error || actionError || task?.error) && <div role="alert" className="file-transfer-banner is-error">{task?.error || actionError || error}</div>}
    {task && ['uploading','extracting','analyzing'].includes(task.phase) && <div className="file-transfer-footer-actions"><button type="button" className="mc-btn mc-btn-gray" disabled={busy} onClick={()=>void submit(true)}>取消任务</button></div>}
    {review && <>
      <div className="file-transfer-counts"><span className="file-transfer-stat is-ok">新增 {items.length-conflicts.length}</span><span className="file-transfer-stat is-warn">同名文件 {conflicts.length}</span></div>
      {conflicts.length > 1 && <div className="file-transfer-item-actions">{(['skip','overwrite'] as const).map(d=><button type="button" key={d} className="file-transfer-action-btn" disabled={!writable || busy} onClick={()=>setChoices(new Map(conflicts.map(i=>[i.path,d])))}>{d==='skip'?'全部跳过':'全部覆盖'}</button>)}</div>}
      <PatchFiles items={items} choices={choices} disabled={!writable || busy} choose={(path,d) => setChoices(prev => new Map(prev).set(path,d))}/>
      <div className="file-transfer-footer-actions"><button type="button" className="mc-btn mc-btn-gray" disabled={busy} onClick={()=>void submit(true)}>取消任务</button><button type="button" className="mc-btn mc-btn-green" disabled={!ready || !writable || busy || !!error} onClick={()=>void submit()}>确认应用</button></div>
    </>}
  </section>;
}
