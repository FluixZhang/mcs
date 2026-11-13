import { Fragment, useCallback, useEffect, useRef, useState, type ReactNode } from 'react';
import { ChevronDown, ChevronRight, File, Lock, Folder, FolderOpen, RefreshCw } from 'lucide-react';
import { filesRequest, failureMessage, type Directory, type FileEntry } from './api';

type Node = { directory?: Directory; error?: string; loading?: boolean; count: number };
type Job = { path: string; controller: AbortController; generation: number };
const PAGE = 100, MAX_DIRS = 32, MAX_ENTRIES = 20000;
export const readOnlyEntry = (entry: FileEntry) => entry.kind === 'directory'
  ? !entry.capabilities.create && !entry.capabilities.move && !entry.capabilities.delete
  : !entry.capabilities.editable && !entry.capabilities.move && !entry.capabilities.delete;

// Ordinary nested lists/buttons deliberately retain native Tab/Enter navigation.
// No partial ARIA tree keyboard contract, document-global IDs, or hidden-file filter.
export function FileTree({ base, selectedPath, revealPath, currentPath, busy, refreshKey, onFile, onDirectory, onRefresh }: {
  base: string; selectedPath?: string; revealPath: string; currentPath: string; busy: boolean; refreshKey: string;
  onFile: (entry: FileEntry) => void; onDirectory: (path: string) => void; onRefresh: () => void;
}) {
  const [nodes, setNodes] = useState<Record<string, Node>>(() => Object.create(null));
  const [expanded, setExpanded] = useState<Set<string>>(new Set(['']));
  const [budgetError, setBudgetError] = useState('');
  const cache = useRef<Record<string, Node>>(Object.create(null));
  const opened = useRef(new Set(['']));
  const jobs = useRef(new Map<string, Job>());
  const queue = useRef<Job[]>([]);
  const active = useRef(0);
  const generation = useRef(0);
  const mounted = useRef(false);
  const loadRef = useRef<(path: string) => void>(() => {});
  const pumpRef = useRef<() => void>(() => {});
  const publish = useCallback((next: Record<string, Node>) => {
    cache.current = Object.assign(Object.create(null), next);
    if (mounted.current) setNodes(cache.current);
  }, []);

  const load = useCallback((path: string) => {
    if (!mounted.current || jobs.current.has(path)) return;
    if (!cache.current[path] && Object.keys(cache.current).length >= MAX_DIRS) {
      setBudgetError('打开的目录较多，请折叠部分目录后重试。'); return;
    }
    const job: Job = { path, controller: new AbortController(), generation: generation.current };
    jobs.current.set(path, job);
    publish({ ...cache.current, [path]: { loading: true, count: cache.current[path]?.count || PAGE } });
    queue.current.push(job);
    pumpRef.current();
  }, [publish]);
  loadRef.current = load;

  pumpRef.current = () => {
    while (mounted.current && active.current < 4 && queue.current.length) {
      const job = queue.current.shift()!;
      if (job.controller.signal.aborted || job.generation !== generation.current) continue;
      active.current++;
      void (async () => {
        const valid = () => mounted.current && !job.controller.signal.aborted && job.generation === generation.current && jobs.current.get(job.path) === job;
        try {
          const directory = await filesRequest<Directory>(base, `?${new URLSearchParams({ path: job.path })}`, 'GET', undefined, job.controller.signal);
          if (!valid()) return;
          const total = Object.entries(cache.current).reduce((sum, [key, node]) => sum + (key === job.path ? 0 : node.directory?.entries.length || 0), directory.entries.length);
          if (total > MAX_ENTRIES) {
            publish({ ...cache.current, [job.path]: { error: '条目较多，请折叠部分目录后重试。', count: PAGE } });
            return;
          }
          directory.entries.sort((a, b) => Number(b.kind === 'directory') - Number(a.kind === 'directory') || a.name.localeCompare(b.name, undefined, { numeric: true }));
          const next = { ...cache.current, [job.path]: { directory, count: cache.current[job.path]?.count || PAGE } };
          // A deleted/renamed directory must not leave invisible cache reservations.
          // Missing entries in a partial listing are not evidence of deletion.
          if (!directory.incomplete) {
            const children = new Set(directory.entries.filter(entry => entry.kind === 'directory' && entry.capabilities.browse).map(entry => entry.path));
            const stillOpen = new Set(opened.current);
            for (const path of opened.current) {
              if (!path || path === job.path || (job.path && !path.startsWith(job.path + '/'))) continue;
              const relative = job.path ? path.slice(job.path.length + 1) : path;
              const child = (job.path ? job.path + '/' : '') + relative.split('/')[0];
              if (children.has(child)) continue;
              stillOpen.delete(path); delete next[path];
              jobs.current.get(path)?.controller.abort(); jobs.current.delete(path);
            }
            opened.current = stillOpen; setExpanded(stillOpen);
            queue.current = queue.current.filter(item => !item.controller.signal.aborted);
          }
          publish(next);
          // Refresh root first so its metadata has priority in the bounded cache.
          if (job.path === '') {
            for (const path of opened.current) if (path && !cache.current[path]) loadRef.current(path);
          }
        } catch (error) {
          if (valid()) publish({ ...cache.current, [job.path]: { error: failureMessage(error), count: PAGE } });
        } finally {
          active.current--; // Never reset this counter while aborted requests drain.
          if (jobs.current.get(job.path) === job) jobs.current.delete(job.path);
          pumpRef.current();
        }
      })();
    }
  };

  useEffect(() => {
    mounted.current = true;
    generation.current++;
    jobs.current.forEach(job => job.controller.abort()); jobs.current.clear(); queue.current = [];
    publish({}); setBudgetError('');
    loadRef.current('');
    return () => {
      mounted.current = false; generation.current++;
      jobs.current.forEach(job => job.controller.abort()); jobs.current.clear(); queue.current = [];
    };
  }, [base, refreshKey, publish]);

  useEffect(() => {
    if (!revealPath) return;
    const parts = revealPath.split('/');
    const next = new Set(opened.current); next.add('');
    for (let i = 1; i <= parts.length && next.size < MAX_DIRS; i++) next.add(parts.slice(0, i).join('/'));
    opened.current = next; setExpanded(next);
    if (cache.current['']?.directory) {
      for (const path of next) if (!cache.current[path]) loadRef.current(path);
    }
  }, [revealPath]);
  const toggle = (path: string) => {
    if (busy) return;
    const next = new Set(opened.current);
    if (next.has(path)) {
      const inside = (candidate: string) => path === '' || candidate === path || candidate.startsWith(path + '/');
      for (const candidate of next) if (inside(candidate)) next.delete(candidate);
      for (const [candidate, job] of jobs.current) if (inside(candidate)) { job.controller.abort(); jobs.current.delete(candidate); }
      queue.current = queue.current.filter(job => !job.controller.signal.aborted);
      publish(Object.fromEntries(Object.entries(cache.current).filter(([candidate]) => !inside(candidate))));
      setBudgetError('');
    } else {
      if (next.size >= MAX_DIRS) { setBudgetError('打开的目录较多，请先折叠部分目录。'); return; }
      next.add(path);
      if (!cache.current[path]?.directory) load(path);
    }
    opened.current = next; setExpanded(next);
    onDirectory(path);
  };

  const renderDirectory = (path: string, depth: number): ReactNode => {
    const node = nodes[path];
    const indent = { paddingLeft: Math.min(depth, 32) * 14 + 10 };
    if (node?.loading) return <p className="file-tree-status" style={indent}>读取中…</p>;
    if (!node?.directory) return <div className="file-tree-status" style={indent}>
      <span>{node?.error || '目录尚未读取'}</span><button type="button" disabled={busy} onClick={() => load(path)}>重试</button>
    </div>;
    const directory = node.directory;
    return <ul className="file-tree-group">
      {directory.incomplete && <li className="file-tree-status" style={indent}>达到扫描上限，目录项不完整。</li>}
      {directory.entries.slice(0, node.count).map(entry => {
        const folder = entry.kind === 'directory' && !!entry.capabilities.browse;
        const open = folder && expanded.has(entry.path);
        const Icon = folder ? open ? FolderOpen : Folder : entry.kind === 'restricted' ? Lock : File;
        return <li key={entry.path}>
          <button type="button" className={`file-tree-row ${selectedPath === entry.path ? 'is-selected' : ''} ${folder && currentPath === entry.path ? 'is-current-dir' : ''}`}
            style={{ paddingLeft: Math.min(depth, 32) * 14 + 4, minWidth: Math.min(depth, 32) * 14 + 150 }} title={entry.name} disabled={busy}
            aria-expanded={folder ? open : undefined} aria-current={selectedPath === entry.path ? 'true' : undefined}
            onClick={() => folder ? toggle(entry.path) : onFile(entry)}>
            <span className="file-tree-chevron">{folder && (open ? <ChevronDown size={13} /> : <ChevronRight size={13} />)}</span>
            <Icon size={14} className={folder ? 'file-tree-folder' : 'file-tree-icon'} aria-hidden="true" />
            <span className="file-tree-name">{entry.name}</span>
            {readOnlyEntry(entry) && <span className="file-tree-ro-tag">只读</span>}
          </button>
          {open && renderDirectory(entry.path, depth + 1)}
        </li>;
      })}
      {!directory.entries.length && <li className="file-tree-status" style={indent}>空目录</li>}
      {node.count < directory.entries.length && <li style={indent}><button type="button" className="file-tree-more" disabled={busy}
        onClick={() => publish({ ...cache.current, [path]: { ...cache.current[path], count: node.count + PAGE } })}>显示更多（剩余 {directory.entries.length - node.count} 项）</button></li>}
    </ul>;
  };

  return <Fragment>
    <div className="file-tree-root-bar">
      <button type="button" className="file-tree-row" disabled={busy} aria-expanded={expanded.has('')} onClick={() => toggle('')}>
        {expanded.has('') ? <ChevronDown size={13} /> : <ChevronRight size={13} />}<Folder size={14} />实例根目录
      </button>
      <button type="button" className="file-button mc-btn mc-btn-gray" disabled={busy} onClick={onRefresh} aria-label="刷新文件树" title="刷新文件树"><RefreshCw size={13} /></button>
    </div>
    <div className="file-tree-container mc-scrollbar" aria-label="实例文件树">
      {budgetError && <p className="file-tree-status">{budgetError}</p>}
      {expanded.has('') && renderDirectory('', 1)}
    </div>
  </Fragment>;
}
