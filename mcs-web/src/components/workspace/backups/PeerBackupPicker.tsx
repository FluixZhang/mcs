import { useEffect, useState } from 'react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import type { InstanceSelectItem } from '../instanceTypes';
import { formatOperationTimestamp } from '../operationsTypes';
import { backupRequest, message, sizeLabel, type BackupList } from './api';

export function PeerBackupPicker({peers, enabled, onClose, onPick}: {
  peers: InstanceSelectItem[]; enabled: boolean; onClose: () => void;
  onPick: (source: InstanceSelectItem, name: string) => void;
}) {
  const [id, setId] = useState(peers[0]?.id || '');
  const source = peers.find(i => i.id === id);
  return <WorkspaceDialog title="从同整合包实例回滚" onClose={onClose} wide>
    {peers.length ? <label className="grid gap-2">来源实例
      <select className="mc-input" value={source?.id || ''} onChange={e => setId(e.target.value)}>
        {!source && <option value="">选择实例</option>}
        {peers.map(i => <option key={i.id} value={i.id}>{i.name} · {i.modpack_info?.version_name || i.modpack_info?.version_id || '未知版本'} · {i.id}</option>)}
      </select></label> : <p className="mc-empty-state">没有其他同整合包实例</p>}
    {source && <SourceArchives key={source.id} id={source.id} enabled={enabled} choose={name => onPick(source, name)}/>}
  </WorkspaceDialog>;
}

function SourceArchives({id, enabled, choose}: {id: string; enabled: boolean; choose: (name: string) => void}) {
  const [list, setList] = useState<BackupList>();
  const [error, setError] = useState('');
  const [attempt, retry] = useState(0);
  useEffect(() => {
    const c = new AbortController();
    backupRequest<BackupList>(`/api/instances/${encodeURIComponent(id)}/backups`, 'GET', undefined, c.signal)
      .then(value => { if (!c.signal.aborted) setList(value); })
      .catch(e => { if (!c.signal.aborted) setError(message(e)); });
    return () => c.abort();
  }, [id, attempt]);
  if (error) return <p role="alert">{error} <button className="ui-btn" onClick={()=>{setError(''); retry(n=>n+1);}}>重试</button></p>;
  if (!list) return <p role="status">正在读取存档…</p>;
  if (!list.items.length) return <p className="mc-empty-state">此实例暂无备份</p>;
  return <div className="overflow-x-auto mt-3"><table className="backup-list"><thead><tr><th>存档名称</th><th>创建时间</th><th>大小</th><th>操作</th></tr></thead>
    <tbody>{list.items.map(a => <tr key={a.name}><td className="break-all font-mono-code">{a.name}</td><td>{formatOperationTimestamp(a.created_at)}</td><td>{sizeLabel(a.size_bytes)}</td>
      <td><button className="ui-btn mc-btn mc-btn-gray" disabled={!enabled} onClick={()=>choose(a.name)}>回滚</button></td></tr>)}</tbody></table></div>;
}
