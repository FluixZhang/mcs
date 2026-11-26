import { useEffect, useRef, useState } from 'react';
import { Archive as ArchiveIcon, FileArchive, Plus, RefreshCw, RotateCcw, Trash2 } from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import { OperationLog } from '../OperationLog';
import { formatOperationTimestamp, operationKindLabel, operationPhaseLabel, operationResultLabel, type Operation } from '../operationsTypes';
import { FileTreePicker } from '../files/FileTreePicker';
import { BackupSettings } from './BackupSettings';
import { backupRequest, message, sizeLabel, type BackupList } from './api';
import { useBackupOperation } from './useBackupOperation';
import { isRealModpack, sameModpack, type InstanceSelectItem, type ModpackOriginInfo } from '../instanceTypes';
import { PeerBackupPicker } from './PeerBackupPicker';
import { ProgressBar } from '../../ui/ProgressBar';
import './backups.css';

type Action = {kind:'create'} | {kind:'restore'; source:'name'|'path'; peer?:InstanceSelectItem; target:string} | {kind:'delete'; target:string};
const titles = {create:'创建备份',restore:'回滚存档',delete:'删除备份'};
const archiveFile = (file:{name:string}) => /\.zip$/i.test(file.name);
const operationFailure = (op:Operation|null) => {
  const payload = op?.result?.payload;
  return op?.result?.code !== 'succeeded' && payload && typeof payload === 'object' && 'message' in payload && typeof payload.message === 'string' ? payload.message : '';
};

export default function BackupPanel({instanceId,state,recoveryRequired,origin,instances=[]}: {instanceId:string;state:string;recoveryRequired:boolean;origin?:ModpackOriginInfo|null;instances?:InstanceSelectItem[]}) {
  const peers = instances.filter(i => i.id !== instanceId && sameModpack(origin, i.modpack_info));
  const [peerPicker,setPeerPicker] = useState(false);
  const base = `/api/instances/${encodeURIComponent(instanceId)}`;
  const [list,setList] = useState<BackupList>();
  const [revision,setRevision] = useState(0);
  const [listError,setListError] = useState('');
  const [error,setError] = useState('');
  const [action,setAction] = useState<Action|null>(null);
  const [picker,setPicker] = useState(false);
  const [path,setPath] = useState('');
  const [busy,setBusy] = useState(false);
  const lock = useRef(false);
  const activity = useBackupOperation(instanceId);
  const {tracked,inspectedOp} = activity;
  const stopped = state === 'STOPPED' && !recoveryRequired;
  const blocked = busy || !!tracked || !activity.checked || !!listError || !list || recoveryRequired;
  const canCreate = !blocked && (stopped || state === 'RUNNING');
  const canRestore = !blocked && stopped;
  const blockedReason = busy
    ? '正在提交备份操作'
    : tracked
      ? '已有备份或回滚操作进行中'
      : recoveryRequired
        ? '需先解决实例恢复状态'
        : !activity.checked
          ? '正在核对操作状态'
          : listError || !list
            ? '备份列表未就绪'
            : '';
  const createBlockedReason = blockedReason || (!stopped && state !== 'RUNNING' ? '实例处于过渡或崩溃状态，暂不可创建备份' : '');
  const restoreBlockedReason = blockedReason || (!stopped ? '需要先停止实例' : '');
  const creating = activity.activeKind==='backup_create';
  const restoring = activity.activeKind==='backup_restore';
  const canMinimize = !!tracked && activity.inspectionId === tracked;
  const inspectionFailure = operationFailure(inspectedOp);
  const log = inspectedOp?.logs.find(l=>l.kind==='scan');
  const refresh = () => {setRevision(v=>v+1);activity.refresh();};
  useEffect(()=>{
    const c = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    const load = () => backupRequest<BackupList>(`${base}/backups`,'GET',undefined,c.signal).then(items=>{
      if (!c.signal.aborted) {setList(items);setListError('');}
    }).catch(e=>{if(!c.signal.aborted) setListError(message(e));}).finally(()=>{if(!c.signal.aborted) timer=setTimeout(load,30000);});
    void load();return ()=>{c.abort();clearTimeout(timer);};
  },[base,revision,activity.change]);
  const ask = (next:Action) => {setError('');setAction(next);};
  const actionAllowed = action?.kind==='restore' ? canRestore : action?.kind==='create' ? canCreate : !blocked;
  const submit = async () => {
    if (!action || !actionAllowed || lock.current) return;
    lock.current=true;setBusy(true);setError('');
    try {
      if (action.kind==='delete') {
        await backupRequest(`${base}/backups/${encodeURIComponent(action.target)}`,'DELETE');refresh();
      } else {
        const result = await backupRequest<{operation_id:string}>(`${base}/backups${action.kind==='restore'?'/restore':''}`,'POST',action.kind==='restore'?{[action.source]:action.target,source_instance_id:action.peer?.id}:{});
        if (!result?.operation_id) throw new Error('未收到操作编号，请刷新核对');
        activity.accepted(result.operation_id,action.kind==='restore'?'backup_restore':'backup_create');
      }
      setAction(null);
    } catch(e) {setError(message(e));refresh();}
    finally {lock.current=false;setBusy(false);}
  };
  return <div className="backup-panel space-y-4 text-sm">
    <section className="mc-panel min-w-0" aria-labelledby="backup-heading">
      <header className="ui-page-header">
        <div><h2 id="backup-heading" className="ui-panel-title"><ArchiveIcon />备份管理</h2>
          {list && <p className="mt-1 text-xs text-[#a4b19e]">{list.items.length} 份存档 · {sizeLabel(list.total_bytes)}</p>}
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <button className="ui-btn mc-btn mc-btn-gray ui-btn-icon" disabled={busy} aria-label="刷新备份列表" title={busy ? '正在提交操作' : '刷新备份列表'} onClick={refresh}><RefreshCw size={14}/></button>
          {isRealModpack(origin) && <button className="ui-btn mc-btn mc-btn-gray" disabled={!canRestore} title={restoreBlockedReason || '从同整合包实例回滚'} onClick={()=>setPeerPicker(true)}><RotateCcw size={14}/>从同整合包实例回滚</button>}
          <button className="ui-btn mc-btn mc-btn-gray" disabled={!restoring && !canRestore} title={!restoring ? restoreBlockedReason || '从文件回滚' : '查看回滚进度'} onClick={()=>{if(restoring) activity.open(); else {setPath('');setPicker(true);}}}><RotateCcw size={14}/>{restoring?'回滚进行中…':'从文件回滚'}</button>
          <button className={`ui-btn mc-btn ${creating ? 'mc-btn-cyan' : 'mc-btn-green'}`} disabled={!creating && !canCreate} title={!creating ? createBlockedReason || '创建新备份' : '查看备份进度'} onClick={()=>creating?activity.open():ask({kind:'create'})}><Plus size={14}/>{creating?'备份进行中…':'创建备份'}</button>
        </div>
      </header>
      <div className="p-4">
        {activity.error && <p role="alert">无法确认备份操作状态：{activity.error} <button className="mc-btn mc-btn-gray" onClick={activity.refresh}>重试操作状态</button></p>}
        {listError && <p role="alert">{listError}</p>}
        {!list ? !listError && <p role="status">正在读取…</p> : list.items.length===0 ? <p className="mc-empty-state">暂无备份</p> : <div className="overflow-x-auto mc-scrollbar">
          <table className="backup-list"><caption className="sr-only">备份存档</caption>
            <thead><tr><th scope="col">存档名称</th><th scope="col">创建时间</th><th scope="col">大小</th><th scope="col">操作</th></tr></thead>
            <tbody>{list.items.map(a=><tr key={a.name}>
              <td><div className="flex items-center gap-2"><FileArchive size={16} className="shrink-0 text-[#e5c158]"/><span className="break-all font-mono-code">{a.name}</span></div></td>
              <td>{formatOperationTimestamp(a.created_at)}</td><td>{sizeLabel(a.size_bytes)}</td>
              <td><div className="flex justify-end gap-2"><button className="ui-btn mc-btn mc-btn-gray" disabled={!canRestore} title={restoreBlockedReason || `回滚到 ${a.name}`} onClick={()=>ask({kind:'restore',source:'name',target:a.name})}><RotateCcw size={13}/>回滚</button>
                <button className="mc-btn ui-btn ui-btn-danger ui-btn-icon" disabled={blocked} aria-label={`删除 ${a.name}`} title={blockedReason || `删除 ${a.name}`} onClick={()=>ask({kind:'delete',target:a.name})}><Trash2 size={14}/></button></div></td>
            </tr>)}</tbody>
          </table>
        </div>}
      </div>
    </section>
    <BackupSettings url={`${base}/backups/settings`}/>
    {peerPicker && <PeerBackupPicker peers={peers} enabled={canRestore} onClose={()=>setPeerPicker(false)} onPick={(peer,name)=>{setPeerPicker(false);ask({kind:'restore',source:'name',target:name,peer});}}/>}
    {picker && <WorkspaceDialog title="选择存档压缩包" onClose={()=>setPicker(false)} footer={<button disabled={!path || !canRestore} className="mc-btn mc-btn-green" onClick={()=>{setPicker(false);ask({kind:'restore',source:'path',target:path});}}>下一步</button>}>
      <FileTreePicker base={`${base}/files`} value={path} onChange={f=>setPath(f.path)} accept={archiveFile}/>
    </WorkspaceDialog>}
    {action && <WorkspaceDialog title={`确认${titles[action.kind]}？`} compact danger={action.kind!=='create'} onClose={()=>{if(!lock.current)setAction(null);}} footer={<>
      <button className="mc-btn mc-btn-gray" disabled={busy} onClick={()=>setAction(null)}>取消</button>
      <button className={`mc-btn ${action.kind==='create'?'mc-btn-green':'mc-btn-red'}`} disabled={!actionAllowed} onClick={submit}>{busy?'提交中…':`确认${titles[action.kind]}`}</button></>}>
      {action.kind==='restore' && action.peer && <p className="mb-2">{action.peer.name} → {instances.find(i=>i.id===instanceId)?.name || instanceId}</p>}
      {action.kind!=='create' && <p className="mb-2 font-mono-code break-all">{action.target}</p>}
      <p>{action.kind==='restore'?'回滚会覆盖当前世界存档，原存档将丢失。':action.kind==='delete'?'此备份将被永久删除。':'将当前世界存档压缩为新备份。'}</p>
      {error && <p role="alert">{error}</p>}
    </WorkspaceDialog>}
    {activity.inspecting && <WorkspaceDialog title={inspectedOp ? operationKindLabel(inspectedOp.kind) : '操作进度'} wide minimizeOnly={canMinimize} onMinimize={canMinimize ? activity.minimize : undefined} onClose={activity.close} footer={inspectedOp?.status==='finished' && <button className="mc-btn mc-btn-gray" onClick={activity.close}>确定并关闭</button>}>
      <p className="mb-2" role="status">{inspectedOp ? (inspectedOp.status==='finished'?operationResultLabel(inspectedOp.result?.code || inspectedOp.phase):operationPhaseLabel(inspectedOp.phase)) : '正在读取…'}</p>
      {inspectedOp?.progress && <div className="mb-3 space-y-1.5"><ProgressBar label="操作进度" value={inspectedOp.progress.total ? inspectedOp.progress.completed : undefined} max={inspectedOp.progress.total || undefined} tone={inspectedOp.status === 'finished' ? (inspectedOp.result?.code === 'succeeded' ? 'success' : 'danger') : 'running'} /><span className="text-xs font-mono-code text-[#a4ad9f]">{inspectedOp.progress.completed}{inspectedOp.progress.total!==null && ` / ${inspectedOp.progress.total}`} {inspectedOp.progress.unit==='steps'?'步':inspectedOp.progress.unit}</span></div>}
      {inspectionFailure && <p role="alert">{inspectionFailure}</p>}
      {activity.error && <p role="alert">{activity.error}</p>}
      {log ? <OperationLog instanceId={instanceId} logId={log.id} live={!!tracked && inspectedOp?.id===tracked}/> : <p className="text-xs text-[#97a490]">{tracked && (!inspectedOp || inspectedOp.id===tracked)?'等待操作日志…':'暂无关联日志'}</p>}
    </WorkspaceDialog>}
  </div>;
}
