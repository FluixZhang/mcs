import { useCallback, useEffect, useRef, useState } from 'react';
import {
  loadFileDirectory,
  failureMessage,
  type Directory,
  type FileEntry,
} from './api';

export type TreeNode = {
  directory?: Directory;
  error?: string;
  loading?: boolean;
  count: number;
};

type Job = {
  path: string;
  controller: AbortController;
  generation: number;
};

export const TREE_PAGE_SIZE = 100;
const MAX_DIRS = 32;
const MAX_ENTRIES = 20000;

export const isBrowsableFolder = (entry: FileEntry) =>
  entry.kind === 'directory' && !!entry.capabilities.browse;

export function useFileTreeLoader({
  base,
  refreshKey,
  revealPath,
  busy,
  onDirectory,
}: {
  base: string;
  refreshKey: string;
  revealPath: string;
  busy: boolean;
  onDirectory: (path: string) => void;
}) {
  const [nodes, setNodes] = useState<Record<string, TreeNode>>(() => Object.create(null));
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set(['']));
  const [budgetError, setBudgetError] = useState('');

  const cache = useRef<Record<string, TreeNode>>(Object.create(null));
  const opened = useRef(new Set(['']));
  const jobs = useRef(new Map<string, Job>());
  const queue = useRef<Job[]>([]);
  const active = useRef(0);
  const generation = useRef(0);
  const mounted = useRef(false);
  const loadRef = useRef<(path: string) => void>(() => {});
  const pumpRef = useRef<() => void>(() => {});

  const publish = useCallback((next: Record<string, TreeNode>) => {
    cache.current = Object.assign(Object.create(null), next);
    if (mounted.current) setNodes(cache.current);
  }, []);

  const load = useCallback((path: string) => {
    if (!mounted.current || jobs.current.has(path)) return;
    if (!cache.current[path] && Object.keys(cache.current).length >= MAX_DIRS) {
      setBudgetError('打开的目录较多，请折叠部分目录后重试。');
      return;
    }
    const job: Job = { path, controller: new AbortController(), generation: generation.current };
    jobs.current.set(path, job);
    publish({ ...cache.current, [path]: { loading: true, count: cache.current[path]?.count || TREE_PAGE_SIZE } });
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
        const valid = () =>
          mounted.current &&
          !job.controller.signal.aborted &&
          job.generation === generation.current &&
          jobs.current.get(job.path) === job;
        try {
          const directory = await loadFileDirectory(base, job.path, job.controller.signal);
          if (!valid()) return;
          const total = Object.entries(cache.current).reduce(
            (sum, [key, node]) => sum + (key === job.path ? 0 : node.directory?.entries.length || 0),
            directory.entries.length,
          );
          if (total > MAX_ENTRIES) {
            publish({
              ...cache.current,
              [job.path]: { error: '条目较多，请折叠部分目录后重试。', count: TREE_PAGE_SIZE },
            });
            return;
          }
          const next = {
            ...cache.current,
            [job.path]: { directory, count: cache.current[job.path]?.count || TREE_PAGE_SIZE },
          };
          if (!directory.incomplete) {
            const children = new Set(
              directory.entries
                .filter(entry => entry.kind === 'directory' && entry.capabilities.browse)
                .map(entry => entry.path),
            );
            const stillOpen = new Set(opened.current);
            for (const path of opened.current) {
              if (!path || path === job.path || (job.path && !path.startsWith(job.path + '/'))) continue;
              const relative = job.path ? path.slice(job.path.length + 1) : path;
              const child = (job.path ? job.path + '/' : '') + relative.split('/')[0];
              if (children.has(child)) continue;
              stillOpen.delete(path);
              delete next[path];
              jobs.current.get(path)?.controller.abort();
              jobs.current.delete(path);
            }
            opened.current = stillOpen;
            setExpanded(stillOpen);
            queue.current = queue.current.filter(item => !item.controller.signal.aborted);
          }
          publish(next);
          if (job.path === '') {
            for (const path of opened.current) if (path && !cache.current[path]) loadRef.current(path);
          }
        } catch (error) {
          if (valid()) {
            publish({ ...cache.current, [job.path]: { error: failureMessage(error), count: TREE_PAGE_SIZE } });
          }
        } finally {
          active.current--;
          if (jobs.current.get(job.path) === job) jobs.current.delete(job.path);
          pumpRef.current();
        }
      })();
    }
  };

  useEffect(() => {
    mounted.current = true;
    generation.current++;
    jobs.current.forEach(job => job.controller.abort());
    jobs.current.clear();
    queue.current = [];
    publish({});
    setBudgetError('');
    loadRef.current('');
    return () => {
      mounted.current = false;
      generation.current++;
      jobs.current.forEach(job => job.controller.abort());
      jobs.current.clear();
      queue.current = [];
    };
  }, [base, refreshKey, publish]);

  useEffect(() => {
    if (!revealPath) return;
    const parts = revealPath.split('/');
    const next = new Set(opened.current);
    next.add('');
    for (let i = 1; i <= parts.length && next.size < MAX_DIRS; i++) next.add(parts.slice(0, i).join('/'));
    opened.current = next;
    setExpanded(next);
    if (cache.current['']?.directory) {
      for (const path of next) if (!cache.current[path]) loadRef.current(path);
    }
  }, [revealPath]);

  const toggle = useCallback((path: string) => {
    if (busy) return;
    const next = new Set(opened.current);
    if (next.has(path)) {
      const inside = (candidate: string) => path === '' || candidate === path || candidate.startsWith(path + '/');
      for (const candidate of next) if (inside(candidate)) next.delete(candidate);
      for (const [candidate, job] of jobs.current) {
        if (inside(candidate)) {
          job.controller.abort();
          jobs.current.delete(candidate);
        }
      }
      queue.current = queue.current.filter(job => !job.controller.signal.aborted);
      publish(Object.fromEntries(Object.entries(cache.current).filter(([candidate]) => !inside(candidate))));
      setBudgetError('');
    } else {
      if (next.size >= MAX_DIRS) {
        setBudgetError('打开的目录较多，请先折叠部分目录。');
        return;
      }
      next.add(path);
      if (!cache.current[path]?.directory) load(path);
    }
    opened.current = next;
    setExpanded(next);
    onDirectory(path);
  }, [busy, load, onDirectory, publish]);

  const loadMore = useCallback((path: string) => {
    const current = cache.current[path];
    if (!current) return;
    publish({ ...cache.current, [path]: { ...current, count: current.count + TREE_PAGE_SIZE } });
  }, [publish]);

  return { nodes, expanded, budgetError, load, toggle, loadMore };
}
