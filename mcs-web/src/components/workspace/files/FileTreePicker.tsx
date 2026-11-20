import { useEffect, useState } from 'react';
import { ChevronDown, ChevronRight, File, Folder } from 'lucide-react';
import { loadFileDirectory, failureMessage, type FileEntry, type Directory } from './api';
import './files.css';

type Props = { base: string; accept: (file: FileEntry) => boolean; value: string; onChange: (file: FileEntry) => void };

function Branch({ base, accept, value, onChange, path, level }: Props & {path: string; level: number}) {
  const [directory, setDirectory] = useState<Directory>();
  const [error, setError] = useState('');
  const [retry, setRetry] = useState(0);
  const [open, setOpen] = useState<string[]>([]);
  const [limit, setLimit] = useState(100);
  useEffect(() => {
    const controller = new AbortController();
    setError(''); setDirectory(undefined);
    loadFileDirectory(base, path, controller.signal).then(data => {
      if (!controller.signal.aborted) setDirectory(data);
    }).catch(e => { if (!controller.signal.aborted) setError(failureMessage(e)); });
    return () => controller.abort();
  }, [base, path, retry]);
  if (error) return <p role="alert" className="file-tree-status">{error} <button onClick={() => setRetry(v => v+1)}>重试</button></p>;
  if (!directory) return <p className="file-tree-status" role="status">正在读取…</p>;
  const entries = directory.entries.filter(e => e.kind === 'directory' ? e.capabilities.browse : e.kind === 'file' && accept(e));
  return <ul className="file-tree-group">
    {entries.slice(0,limit).map(e => {
      const folder = e.kind === 'directory', expanded = open.includes(e.path);
      return <li key={e.path}><button type="button" title={e.path} className={`file-tree-row ${!folder && e.path === value ? 'is-selected' : ''}`}
        aria-expanded={folder ? expanded : undefined} aria-pressed={folder ? undefined : e.path === value}
        style={{paddingLeft: Math.min(level, 20)*12}} onClick={() => folder ? setOpen(prev => prev.includes(e.path) ? prev.filter(p=>p!==e.path) : [...prev,e.path]) : onChange(e)}>
        <span className="file-tree-chevron">{folder && (expanded ? <ChevronDown size={13}/> : <ChevronRight size={13}/>)}</span>
        {folder ? <Folder size={14} className="file-tree-folder"/> : <File size={14}/>}
        <span className="file-tree-name">{e.name}</span></button>
        {folder && expanded && <Branch {...{base, accept, value, onChange}} path={e.path} level={level+1}/>}</li>;
    })}
    {!entries.length && <li className="file-tree-status" style={{paddingLeft: level*12}}>没有可选文件</li>}
    {entries.length>limit && <li><button className="file-tree-more" onClick={()=>setLimit(v=>v+100)}>显示更多</button></li>}
    {directory.incomplete && <li className="file-tree-status">目录条目未完全列出</li>}
  </ul>;
}

/** File-only selection without editing commands or a context menu. Shares the explorer's listing and row styles. */
export function FileTreePicker(props: Props) {
  return <div className="border border-black"><div className="file-tree-root-bar text-xs"><Folder size={14}/>实例根目录</div>
    <div className="file-tree-container mc-scrollbar h-72" aria-label="实例文件树"><Branch key={props.base} {...props} path="" level={1}/></div></div>;
}
