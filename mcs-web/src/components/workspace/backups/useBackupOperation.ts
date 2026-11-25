import { useEffect, useState } from 'react';
import { fetchInstanceOperations, fetchOperationDetail, OperationApiError, type Operation } from '../operationsTypes';
import { message } from './api';

const isBackup = (op: Operation) => op.kind === 'backup_create' || op.kind === 'backup_restore';

/** The operation store (not the last click) is authoritative, including scheduler jobs and reloads. */
export function useBackupOperation(instanceId: string) {
  const key = `mcs.backups.operation:${instanceId}`;
  const [tracked, setTracked] = useState<string | null>(() => {
    try { return sessionStorage.getItem(key); } catch { return null; }
  });
  useEffect(() => {
    if (tracked) try { sessionStorage.setItem(key, tracked); } catch { /* disabled storage */ }
  }, [key, tracked]);
  const [op, setOp] = useState<Operation | null>(null);
  const [inspectionId, setInspectionId] = useState<string | null>(null);
  const [lastResult, setLastResult] = useState<Operation | null>(null);
  const [acceptedKind, setAcceptedKind] = useState('backup_create');
  const [checked, setChecked] = useState(false);
  const [error, setError] = useState('');
  const [change, setChange] = useState(0);
  const [revision, setRevision] = useState(0);
  useEffect(()=>{
    const c = new AbortController(); let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      try {
        if (tracked) {
          const {operation} = await fetchOperationDetail(instanceId,tracked,c.signal);
          if (c.signal.aborted) return;
          setOp(operation);
          if (operation.status==='finished') {
            if (inspectionId === operation.id) setLastResult(operation);
            try { sessionStorage.removeItem(key); } catch { /* disabled storage */ }
            setTracked(null); setChange(v=>v+1);
          }
        } else {
          const page = await fetchInstanceOperations(instanceId,{status:'running',limit:100},c.signal);
          if (c.signal.aborted) return;
          const running = page.items.find(isBackup);
          if (running) { setTracked(running.id); setOp(running); }
        }
        setChecked(true);setError('');
      } catch(e) {
        if (!c.signal.aborted) {
          setChecked(false); setError(message(e));
          if (tracked && e instanceof OperationApiError && (e.status===404 || e.status===403)) {
            try { sessionStorage.removeItem(key); } catch { /* disabled storage */ }
            setOp(null);setTracked(null);setChange(v=>v+1);
          }
        }
      } finally { if (!c.signal.aborted) timer=setTimeout(poll, tracked ? 1000 : 3000); }
    };
    void poll();return ()=>{c.abort();clearTimeout(timer);};
  }, [instanceId,key,tracked,revision,inspectionId]);
  // Selection is independent of discovery: a newer job cannot replace an open result.
  const inspectedOp = op?.id===inspectionId ? op : lastResult?.id===inspectionId ? lastResult : null;
  const hide = () => {setInspectionId(null);setLastResult(null);};
  return {tracked, inspectionId, inspecting:inspectionId !== null, inspectedOp, checked, error, change,
    activeKind:tracked ? op?.kind ?? acceptedKind : null,
    open:()=>setInspectionId(tracked),
    minimize:hide,
    close:hide,
    refresh:()=>setRevision(v=>v+1),
    accepted:(id:string,kind:string)=>{setOp(null);setTracked(id);setAcceptedKind(kind);setInspectionId(id);setError('');},
  };
}
