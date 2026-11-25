import { useEffect, useState } from 'react';
import { WorkspaceDialog } from '../workspace/WorkspaceDialog';
import { loaderName, readArtifactTargets, targetKey, newest, type Target } from './bridgeValidation';

export function ArtifactTargetsDialog({ id, onClose }: { id: string; onClose: () => void }) {
  const [targets, setTargets] = useState<Target[] | null>(null);
  const [error, setError] = useState('');
  const [attempt, retry] = useState(0);
  useEffect(() => {
    const c = new AbortController(); setError('');
    void readArtifactTargets(id, c.signal).then(rows => {
      if (!c.signal.aborted) setTargets(rows.sort((a,b) => newest(a.mc_version,b.mc_version) || a.loader.localeCompare(b.loader) || newest(a.loader_version,b.loader_version)));
    }).catch(e => { if (!c.signal.aborted) setError(e.message); });
    return () => c.abort();
  }, [id, attempt]);
  return <WorkspaceDialog title="已验证的 MC 与加载器版本" onClose={onClose}>
    <p className="break-all">工件：{id}</p>
    {error ? <p role="alert">读取失败：{error} <button className="ui-btn" onClick={() => retry(n => n+1)}>重试</button></p>
      : !targets ? <p role="status">正在读取关联版本…</p> : targets.length ? <ul className="list-disc pl-5">{targets.map(t =>
        <li key={targetKey(t)}>MC {t.mc_version} · {loaderName(t.loader)} {t.loader_version}</li>)}</ul> : <p>暂无完全通过验证的版本。</p>}
  </WorkspaceDialog>;
}
