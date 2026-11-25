import { useEffect, useRef, useState } from 'react';
import { Archive, FileUp, Loader2 } from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import { activePatch, createPatch, isTerminal, patchPhases, uploadPatch } from './patchApi';
import { PatchTaskPanel, usePatchTask } from './PatchTaskPanel';

export function PatchToolbar({instanceId,writable,onFinished}: {instanceId:string;writable:boolean;onFinished:()=>void}) {
  const [open,setOpen] = useState(false);
  const [file,setFile] = useState<File|null>(null);
  const [operationId,setOperationId] = useState<string|null>(null);
  const [error,setError] = useState('');
  const [uploadBytes,setUploadBytes] = useState(0);
  const [starting,setStarting] = useState(false);
  const [checking,setChecking] = useState(true);
  const creating = useRef(false);
  const state = usePatchTask(instanceId,operationId);
  const phase = state.task?.phase;
  // The transfer belongs to the server task, not to the dialog's open state.
  const done = !!phase && isTerminal(phase);
  const active = !!operationId && !done;
  const onFinish = useRef(onFinished); onFinish.current=onFinished;
  useEffect(()=>{ if(done) onFinish.current(); },[operationId,done]);
  useEffect(()=>{ if (!open && phase === 'cancelled') reset(); },[open,phase]);
  useEffect(()=>{
    if (operationId) return;
    const ctrl = new AbortController(); let timer:number;
    async function check() {
      try { const {operation_id} = await activePatch(instanceId,ctrl.signal); if (!ctrl.signal.aborted && !creating.current && operation_id) setOperationId(operation_id); }
      catch { /* Creation is independently guarded on the server. */ }
      finally { if (!ctrl.signal.aborted) { setChecking(false); timer=window.setTimeout(check,4000); } }
    }
    void check(); return ()=>{ctrl.abort(); clearTimeout(timer);};
  },[instanceId,operationId]);
  async function start() {
    if (!file || !writable || creating.current || operationId) return;
    creating.current=true; setStarting(true); setUploadBytes(0); setError('');
    try {
      const {operation_id} = await createPatch(instanceId,file);
      setOperationId(operation_id); setFile(null);
      await uploadPatch(instanceId,operation_id,file,setUploadBytes);
    } catch(e) { setError(e instanceof Error ? e.message : '上传失败'); }
    finally { creating.current=false; setStarting(false); }
  }
  function reset() { setUploadBytes(0); setOperationId(null);setFile(null);setError(''); }
  function close() { setOpen(false); if (done) reset(); }
  return <><button type="button" aria-label="整合包 Patch" title={writable ? '整合包 Patch' : '停服后可上传 Patch'} className={`file-sidebar-tab ${active?'is-active':''}`} disabled={!writable} onClick={()=>setOpen(true)}>
    {active && phase!=='awaiting_confirmation' ? <Loader2 size={13} className="animate-spin"/> : <Archive size={13}/>} {operationId ? patchPhases[phase || 'uploading'] || 'Patch' : 'Patch'}
  </button>
  {(open || operationId) && <WorkspaceDialog
    title="整合包 Patch" hidden={!open} wide={!!operationId} compact={!operationId}
    minimizeOnly={active && writable} onMinimize={active && writable ? () => setOpen(false) : undefined}
    onClose={close} footer={done && <button type="button" className="mc-btn mc-btn-green" disabled={!writable} onClick={reset}>上传新 Patch</button>}
  >
    {error && <p role="alert" className="file-transfer-banner is-error mb-2">{error}</p>}
    {operationId ? <PatchTaskPanel key={operationId} onCancelAccepted={() => setOpen(false)} instanceId={instanceId} operationId={operationId} writable={writable} {...state} task={state.task?.phase==='uploading' && uploadBytes ? {...state.task,completed:Math.max(uploadBytes,state.task.completed)} : state.task}/> : <div className="space-y-4">
      <label className="flex relative flex-col items-center gap-3 border-2 border-dashed border-[#486437] bg-[#171f13] p-6 text-sm cursor-pointer focus-within:outline">
        <FileUp size={26} className="text-[#96dd76]"/><span className="break-all">{file?.name || '选择 ZIP 压缩包'}</span>
        <input aria-label="选择 ZIP 压缩包" className="absolute inset-0 opacity-0 cursor-pointer w-full" type="file" accept=".zip,application/zip" disabled={!writable || starting} onChange={e=>{const zip=e.target.files?.[0]; if(!zip || !/\.zip$/i.test(zip.name) || !zip.size) {setFile(null);setError('请选择非空 ZIP 压缩包');} else {setFile(zip);setError('');}}}/>
      </label><div className="flex justify-end"><button type="button" disabled={!file || !writable || starting || checking} className="mc-btn mc-btn-green" onClick={()=>void start()}>{starting?'正在提交…':'上传 Patch'}</button></div>
    </div>}
  </WorkspaceDialog>}
  </>;
}
