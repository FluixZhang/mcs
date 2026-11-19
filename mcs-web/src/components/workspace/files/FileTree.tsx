import {
  Fragment,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
  type ReactNode,
} from 'react';
import {
  ChevronDown,
  ChevronRight,
  ClipboardCopy,
  ClipboardPaste,
  Copy,
  Download,
  File,
  FilePlus,
  Folder,
  FolderOpen,
  FolderPlus,
  Lock,
  Pencil,
  RefreshCw,
  Scissors,
  Trash2,
  Upload,
  X,
} from 'lucide-react';
import {
  filesRequest,
  failureMessage,
  parentPath,
  type Directory,
  type FileEntry,
} from './api';
import { FileContextMenu, type ContextMenuItem } from './FileContextMenu';
import {
  canCopyEntries,
  canCutEntries,
  canPasteIntoDirectory,
  computeRangeSelection,
  describeClipboard,
  directoryReadOnlyReason,
  entryReadOnlyReason,
  readOnlyEntry,
  resolveTargetDirectoryFromElement,
  togglePathSelection,
  type ClipboardState,
} from './fileSelection';
import './tree-menu.css';

export { readOnlyEntry };

function isEditableTarget(target: EventTarget | null): boolean {
  if (!target || !(target instanceof Element)) return false;
  return !!target.closest('input, textarea, select, [contenteditable="true"]');
}

type Node = { directory?: Directory; error?: string; loading?: boolean; count: number };
type Job = { path: string; controller: AbortController; generation: number };
const PAGE = 100, MAX_DIRS = 32, MAX_ENTRIES = 20000;

export type FileTreeActionCallbacks = {
  onOpenFile: (entry: FileEntry) => void;
  onCreateFile: (targetDirPath: string, targetDir?: Directory) => void;
  onCreateDirectory: (targetDirPath: string, targetDir?: Directory) => void;
  onUpload: (targetDirPath: string, targetDir?: Directory) => void;
  onRename: (entry: FileEntry) => void;
  onDelete: (entry: FileEntry) => void;
  onCopy: (entries: FileEntry[]) => void;
  onCut: (entries: FileEntry[]) => void;
  onPaste: (targetDirPath: string, mode: 'copy' | 'move', targetDir?: Directory) => void;
  onCancelClipboard: () => void;
  onReadOnlyFeedback?: (message: string) => void;
  onErrorDialog?: (title: string, message: string) => void;
};

type ContextMenuState = {
  x: number;
  y: number;
  kind: 'file' | 'directory' | 'blank' | 'multi';
  targetDirPath: string;
  entry?: FileEntry;
  entries: FileEntry[];
};

const isBrowsableFolder = (entry: FileEntry) =>
  entry.kind === 'directory' && !!entry.capabilities.browse;

export function FileTree({
  base,
  selectedPaths,
  selectedEntries,
  onSelectionChange,
  revealPath,
  currentPath,
  writable,
  busy,
  refreshKey,
  clipboard,
  onDirectory,
  onRefresh,
  actions,
}: {
  base: string;
  selectedPaths: string[];
  selectedEntries: FileEntry[];
  onSelectionChange: (entries: FileEntry[]) => void;
  revealPath: string;
  currentPath: string;
  writable: boolean;
  busy: boolean;
  refreshKey: string;
  clipboard: ClipboardState | null;
  onDirectory: (path: string) => void;
  onRefresh: () => void;
  actions: FileTreeActionCallbacks;
}) {
  const [nodes, setNodes] = useState<Record<string, Node>>(() => Object.create(null));
  const [expanded, setExpanded] = useState<Set<string>>(new Set(['']));
  const [budgetError, setBudgetError] = useState('');
  const [focusedPath, setFocusedPath] = useState<string | null>(null);
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);

  const cache = useRef<Record<string, Node>>(Object.create(null));
  const opened = useRef(new Set(['']));
  const jobs = useRef(new Map<string, Job>());
  const queue = useRef<Job[]>([]);
  const active = useRef(0);
  const generation = useRef(0);
  const mounted = useRef(false);
  const loadRef = useRef<(path: string) => void>(() => {});
  const pumpRef = useRef<() => void>(() => {});
  const rowRefs = useRef(new Map<string, HTMLButtonElement>());
  const anchorPathRef = useRef<string | null>(null);
  const paneRef = useRef<HTMLDivElement>(null);
  const [treeNotice, setTreeNotice] = useState<string | null>(null);
  const mousePosRef = useRef<{ x: number; y: number } | null>(null);

  useEffect(() => {
    const handleWindowMouseMove = (event: MouseEvent) => {
      mousePosRef.current = { x: event.clientX, y: event.clientY };
    };
    window.addEventListener('mousemove', handleWindowMouseMove, { passive: true });
    return () => {
      window.removeEventListener('mousemove', handleWindowMouseMove);
    };
  }, []);

  const noticeTimerRef = useRef<number | null>(null);

  const showTreeNotice = useCallback((message: string) => {
    if (noticeTimerRef.current) {
      window.clearTimeout(noticeTimerRef.current);
    }
    setTreeNotice(message);
    noticeTimerRef.current = window.setTimeout(() => {
      setTreeNotice(null);
      noticeTimerRef.current = null;
    }, 4000);
  }, []);

  const triggerErrorDialog = useCallback((title: string, message: string) => {
    showTreeNotice(message);
    actions.onErrorDialog?.(title, message);
  }, [actions, showTreeNotice]);

  useEffect(() => {
    return () => {
      if (noticeTimerRef.current) {
        window.clearTimeout(noticeTimerRef.current);
      }
    };
  }, []);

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
          if (job.path === '') {
            for (const path of opened.current) if (path && !cache.current[path]) loadRef.current(path);
          }
        } catch (error) {
          if (valid()) publish({ ...cache.current, [job.path]: { error: failureMessage(error), count: PAGE } });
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

  const entryMap = useMemo(() => {
    const map = new Map<string, FileEntry>();
    for (const node of Object.values(nodes)) {
      if (!node.directory) continue;
      for (const entry of node.directory.entries) {
        map.set(entry.path, entry);
      }
    }
    return map;
  }, [nodes]);

  const visibleItems = useMemo(() => {
    const list: { entry: FileEntry; depth: number; parent: string }[] = [];
    if (!expanded.has('')) return list;
    const walk = (dirPath: string, depth: number) => {
      const node = nodes[dirPath];
      if (!node?.directory) return;
      const slice = node.directory.entries.slice(0, node.count);
      for (const entry of slice) {
        list.push({ entry, depth, parent: dirPath });
        if (isBrowsableFolder(entry) && expanded.has(entry.path)) {
          walk(entry.path, depth + 1);
        }
      }
    };
    walk('', 1);
    return list;
  }, [nodes, expanded]);

  const visiblePaths = useMemo(() => visibleItems.map(item => item.entry.path), [visibleItems]);
  const selectedSet = useMemo(() => new Set(selectedPaths), [selectedPaths]);
  const cutSet = useMemo(
    () => new Set(clipboard?.mode === 'move' ? clipboard.entries.map(item => item.path) : []),
    [clipboard],
  );
  const copiedSet = useMemo(
    () => new Set(clipboard?.mode === 'copy' ? clipboard.entries.map(item => item.path) : []),
    [clipboard],
  );

  const resolvedSelectedEntries = useMemo(() => {
    if (!selectedPaths.length) return [];
    const fallback = new Map(selectedEntries.map(entry => [entry.path, entry]));
    return selectedPaths
      .map(path => entryMap.get(path) || fallback.get(path))
      .filter((entry): entry is FileEntry => !!entry);
  }, [selectedPaths, selectedEntries, entryMap]);

  const toggle = useCallback((path: string) => {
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
  }, [busy, load, onDirectory, publish]);

  const selectRangeTo = useCallback((targetPath: string) => {
    const anchor = anchorPathRef.current ?? selectedPaths[0] ?? targetPath;
    if (!anchorPathRef.current) anchorPathRef.current = anchor;
    const paths = computeRangeSelection(visiblePaths, anchor, targetPath);
    const nextEntries = paths
      .map(path => entryMap.get(path))
      .filter((entry): entry is FileEntry => !!entry);
    onSelectionChange(nextEntries);
    setFocusedPath(targetPath);
  }, [entryMap, onSelectionChange, selectedPaths, visiblePaths]);

  const selectSingle = useCallback((entry: FileEntry) => {
    anchorPathRef.current = entry.path;
    setFocusedPath(entry.path);
    onSelectionChange([entry]);
  }, [onSelectionChange]);

  const focusRow = useCallback((targetPath: string) => {
    setFocusedPath(targetPath);
    requestAnimationFrame(() => {
      rowRefs.current.get(targetPath)?.focus({ preventScroll: true });
    });
  }, []);

  const restoreFocus = useCallback(() => {
    requestAnimationFrame(() => {
      if (focusedPath && rowRefs.current.get(focusedPath)) {
        rowRefs.current.get(focusedPath)?.focus({ preventScroll: true });
        return;
      }
      if (focusedPath === '' && rowRefs.current.get('')) {
        rowRefs.current.get('')?.focus({ preventScroll: true });
        return;
      }
      const firstBtn = paneRef.current?.querySelector<HTMLButtonElement>('.file-tree-row');
      if (firstBtn) {
        firstBtn.focus({ preventScroll: true });
      } else {
        paneRef.current?.focus({ preventScroll: true });
      }
    });
  }, [focusedPath]);

  const closeContextMenu = useCallback((shouldRestoreFocus = false) => {
    setContextMenu(null);
    if (shouldRestoreFocus) {
      restoreFocus();
    }
  }, [restoreFocus]);

  const handleCopy = useCallback(() => {
    if (!resolvedSelectedEntries.length) {
      triggerErrorDialog('操作限制', '未选中文件或目录，根目录不可复制');
      return;
    }
    const check = canCopyEntries(resolvedSelectedEntries);
    if (!check.allowed) {
      triggerErrorDialog('只读限制', check.reason || '当前选择不可复制');
      return;
    }
    setTreeNotice(null);
    actions.onCopy(check.normalized);
  }, [resolvedSelectedEntries, actions, triggerErrorDialog]);

  const handleCut = useCallback(() => {
    if (!resolvedSelectedEntries.length) {
      triggerErrorDialog('操作限制', '未选中文件或目录，根目录不可剪切');
      return;
    }
    const check = canCutEntries(resolvedSelectedEntries, writable);
    if (!check.allowed) {
      triggerErrorDialog('只读限制', check.reason || '只读状态下不可剪切');
      return;
    }
    setTreeNotice(null);
    actions.onCut(check.normalized);
  }, [resolvedSelectedEntries, writable, actions, triggerErrorDialog]);

  const handlePasteToDir = useCallback(
    (targetDirPath: string, mode: 'copy' | 'move', targetDir?: Directory) => {
      if (!clipboard || !clipboard.entries.length) {
        triggerErrorDialog('操作限制', '剪贴板为空，请先复制或剪切文件');
        return;
      }
      const dirNode = targetDir ?? nodes[targetDirPath]?.directory;
      const targetDirEntry = targetDirPath ? entryMap.get(targetDirPath) : undefined;
      const pasteCheck = canPasteIntoDirectory(clipboard, dirNode, targetDirEntry, targetDirPath, writable);
      if (!pasteCheck.allowed) {
        const isSameDir = clipboard.entries.some(s => parentPath(s.path) === targetDirPath);
        const isReadOnly =
          !writable ||
          (dirNode && !dirNode.capabilities.create) ||
          (targetDirEntry && !targetDirEntry.capabilities.create) ||
          !!targetDirEntry?.readonly_reason;
        const title = isSameDir ? '原地操作限制' : isReadOnly ? '只读限制' : '操作限制';
        triggerErrorDialog(title, pasteCheck.reason || '目标目录只读，不可粘贴');
        return;
      }
      setTreeNotice(null);
      actions.onPaste(targetDirPath, mode, dirNode);
    },
    [clipboard, nodes, entryMap, writable, triggerErrorDialog, actions],
  );

  const resolveCurrentPasteTarget = useCallback((): string => {
    if (contextMenu) {
      return contextMenu.targetDirPath;
    }
    if (
      mousePosRef.current &&
      typeof document !== 'undefined' &&
      typeof document.elementFromPoint === 'function'
    ) {
      const el = document.elementFromPoint(mousePosRef.current.x, mousePosRef.current.y);
      if (el && paneRef.current?.contains(el)) {
        return resolveTargetDirectoryFromElement(el);
      }
    }
    return '';
  }, [contextMenu]);

  const handlePaste = useCallback(() => {
    const targetDirPath = resolveCurrentPasteTarget();
    const targetDir = nodes[targetDirPath]?.directory;
    handlePasteToDir(targetDirPath, clipboard?.mode || 'copy', targetDir);
  }, [resolveCurrentPasteTarget, nodes, handlePasteToDir, clipboard]);

  const handleRowClick = (event: ReactMouseEvent<HTMLButtonElement>, entry: FileEntry) => {
    if (busy) return;
    setContextMenu(null);
    event.currentTarget.focus({ preventScroll: true });
    setFocusedPath(entry.path);
    if (event.shiftKey) {
      event.preventDefault();
      selectRangeTo(entry.path);
      return;
    }
    if (event.ctrlKey || event.metaKey) {
      event.preventDefault();
      const nextPaths = togglePathSelection(selectedPaths, entry.path);
      const fallback = new Map(resolvedSelectedEntries.map(item => [item.path, item]));
      const nextEntries = nextPaths
        .map(path => entryMap.get(path) || fallback.get(path))
        .filter((item): item is FileEntry => !!item);
      anchorPathRef.current = entry.path;
      onSelectionChange(nextEntries);
      return;
    }
    selectSingle(entry);
    if (isBrowsableFolder(entry)) {
      toggle(entry.path);
    } else {
      actions.onOpenFile(entry);
    }
  };

  const openContextMenuForEntry = (x: number, y: number, entry: FileEntry) => {
    if (busy) return;
    setFocusedPath(entry.path);
    rowRefs.current.get(entry.path)?.focus({ preventScroll: true });
    if (selectedSet.has(entry.path) && resolvedSelectedEntries.length > 1) {
      setContextMenu({
        x,
        y,
        kind: 'multi',
        targetDirPath: isBrowsableFolder(entry) ? entry.path : parentPath(entry.path),
        entry,
        entries: resolvedSelectedEntries,
      });
      return;
    }
    selectSingle(entry);
    setContextMenu({
      x,
      y,
      kind: isBrowsableFolder(entry) ? 'directory' : 'file',
      targetDirPath: isBrowsableFolder(entry) ? entry.path : parentPath(entry.path),
      entry,
      entries: [entry],
    });
  };

  const openBlankContextMenu = (x: number, y: number, targetDirPath: string) => {
    if (busy) return;
    setFocusedPath(targetDirPath);
    if (targetDirPath === '') {
      rowRefs.current.get('')?.focus({ preventScroll: true });
    } else {
      rowRefs.current.get(targetDirPath)?.focus({ preventScroll: true });
    }
    const dirEntry = targetDirPath ? entryMap.get(targetDirPath) : undefined;
    setContextMenu({
      x,
      y,
      kind: 'blank',
      targetDirPath,
      entry: dirEntry,
      entries: dirEntry ? [dirEntry] : (resolvedSelectedEntries.length > 0 ? resolvedSelectedEntries : []),
    });
  };

  const handleTreeKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (busy || contextMenu) return;
    if (isEditableTarget(event.target)) {
      return;
    }

    const key = event.key;
    const lower = key.toLowerCase();
    const mod = event.ctrlKey || event.metaKey;

    if (mod && lower === 'a') {
      event.preventDefault();
      const all = visibleItems.map(item => item.entry);
      if (all.length) {
        anchorPathRef.current = all[0].path;
        setFocusedPath(all[all.length - 1].path);
        onSelectionChange(all);
      }
      return;
    }

    if (mod && lower === 'c') {
      event.preventDefault();
      handleCopy();
      return;
    }

    if (mod && lower === 'x') {
      event.preventDefault();
      handleCut();
      return;
    }

    if (mod && lower === 'v') {
      event.preventDefault();
      handlePaste();
      return;
    }

    if (key === 'Escape') {
      if (clipboard) {
        event.preventDefault();
        actions.onCancelClipboard();
      } else if (resolvedSelectedEntries.length > 0) {
        event.preventDefault();
        onSelectionChange([]);
      }
      return;
    }

    if (key === 'F2') {
      event.preventDefault();
      if (resolvedSelectedEntries.length !== 1) {
        triggerErrorDialog('操作限制', '请选择单个文件或目录后再重命名');
        return;
      }
      const target = resolvedSelectedEntries[0];
      if (!writable || !target.capabilities.move || target.path === 'server.properties') {
        triggerErrorDialog('只读限制', entryReadOnlyReason(target, writable) || '此项只读，不可重命名');
        return;
      }
      actions.onRename(target);
      return;
    }

    if (key === 'Delete') {
      event.preventDefault();
      if (resolvedSelectedEntries.length !== 1) {
        triggerErrorDialog('操作限制', '为防止误删，删除仅支持单个文件或空目录');
        return;
      }
      const target = resolvedSelectedEntries[0];
      if (!writable || !target.capabilities.delete || target.path === 'server.properties') {
        triggerErrorDialog('只读限制', entryReadOnlyReason(target, writable) || '此项只读，不可删除');
        return;
      }
      actions.onDelete(target);
      return;
    }

    if (!visibleItems.length) return;
    const currentKey = focusedPath && visiblePaths.includes(focusedPath)
      ? focusedPath
      : selectedPaths.find(path => visiblePaths.includes(path)) || null;
    const currentIndex = currentKey ? visiblePaths.indexOf(currentKey) : -1;

    if (key === 'ContextMenu' || (event.shiftKey && key === 'F10')) {
      event.preventDefault();
      const targetEntry = currentIndex >= 0 ? visibleItems[currentIndex].entry : null;
      if (targetEntry) {
        const rowEl = rowRefs.current.get(targetEntry.path);
        const rect = rowEl?.getBoundingClientRect();
        openContextMenuForEntry(
          rect ? rect.left + 32 : 120,
          rect ? rect.bottom - 4 : 180,
          targetEntry,
        );
      } else {
        const rect = paneRef.current?.getBoundingClientRect();
        openBlankContextMenu(rect ? rect.left + 40 : 100, rect ? rect.top + 80 : 160, '');
      }
      return;
    }

    if (key === 'ArrowDown' || key === 'ArrowUp' || key === 'Home' || key === 'End') {
      event.preventDefault();
      let nextIndex = 0;
      if (key === 'ArrowDown') {
        nextIndex = currentIndex < 0 ? 0 : Math.min(visibleItems.length - 1, currentIndex + 1);
      } else if (key === 'ArrowUp') {
        nextIndex = currentIndex <= 0 ? 0 : currentIndex - 1;
      } else if (key === 'Home') {
        nextIndex = 0;
      } else {
        nextIndex = visibleItems.length - 1;
      }
      const nextEntry = visibleItems[nextIndex].entry;
      focusRow(nextEntry.path);
      if (event.shiftKey) {
        selectRangeTo(nextEntry.path);
      } else {
        selectSingle(nextEntry);
      }
      return;
    }

    if (currentIndex < 0) return;
    const currentEntry = visibleItems[currentIndex].entry;

    if (key === 'ArrowRight') {
      event.preventDefault();
      if (isBrowsableFolder(currentEntry)) {
        if (!expanded.has(currentEntry.path)) {
          toggle(currentEntry.path);
        } else {
          const childItem = visibleItems[currentIndex + 1];
          if (childItem && parentPath(childItem.entry.path) === currentEntry.path) {
            focusRow(childItem.entry.path);
            selectSingle(childItem.entry);
          }
        }
      }
      return;
    }

    if (key === 'ArrowLeft') {
      event.preventDefault();
      if (isBrowsableFolder(currentEntry) && expanded.has(currentEntry.path)) {
        toggle(currentEntry.path);
      } else {
        const parent = parentPath(currentEntry.path);
        if (parent && visiblePaths.includes(parent)) {
          const parentEntry = entryMap.get(parent);
          focusRow(parent);
          if (parentEntry) selectSingle(parentEntry);
        }
      }
      return;
    }

    if (key === ' ') {
      event.preventDefault();
      if (event.shiftKey) {
        selectRangeTo(currentEntry.path);
      } else if (mod) {
        const nextPaths = togglePathSelection(selectedPaths, currentEntry.path);
        const fallback = new Map(resolvedSelectedEntries.map(item => [item.path, item]));
        const nextEntries = nextPaths
          .map(path => entryMap.get(path) || fallback.get(path))
          .filter((item): item is FileEntry => !!item);
        anchorPathRef.current = currentEntry.path;
        onSelectionChange(nextEntries);
      } else {
        selectSingle(currentEntry);
      }
      return;
    }

    if (key === 'Enter') {
      // Let button native click or explicit Enter handle opening/toggling cleanly when focused on row
      if (document.activeElement !== rowRefs.current.get(currentEntry.path)) {
        event.preventDefault();
        if (isBrowsableFolder(currentEntry)) {
          toggle(currentEntry.path);
        } else {
          actions.onOpenFile(currentEntry);
        }
      }
    }
  };

  const menuDescriptor = useMemo(() => {
    if (!contextMenu) return null;
    const { kind, targetDirPath, entry, entries } = contextMenu;
    const targetDirNode = nodes[targetDirPath]?.directory;
    const targetDirEntry = targetDirPath ? (entryMap.get(targetDirPath) ?? (kind === 'directory' ? entry : undefined)) : undefined;

    const dirRoReason = directoryReadOnlyReason(targetDirNode, targetDirEntry, targetDirPath, writable);
    const dirCanWrite = !dirRoReason;

    const copyCheck = canCopyEntries(entries);
    const cutCheck = canCutEntries(entries, writable);
    const pasteTargetCheck = canPasteIntoDirectory(clipboard, targetDirNode, targetDirEntry, targetDirPath, writable);
    const copyPasteEnabled = !!clipboard && clipboard.mode === 'copy';
    const cutPasteEnabled = !!clipboard && clipboard.mode === 'move';

    const copyPasteReason = !clipboard
      ? '剪贴板为空'
      : clipboard.mode !== 'copy'
        ? '当前剪贴板为剪切模式，请使用「剪切到此目录下」'
        : pasteTargetCheck.reason;

    const cutPasteReason = !clipboard
      ? '剪贴板为空'
      : clipboard.mode !== 'move'
        ? '当前剪贴板为复制模式，请使用「复制到此目录下」'
        : pasteTargetCheck.reason;

    const items: ContextMenuItem[] = [];
    let title = '实例根目录';
    let subtitle: string | null = null;
    let readonlyNotice: string | null = null;

    if (kind === 'multi') {
      title = `已选中 ${entries.length} 项`;
      subtitle = targetDirPath ? `目录：${targetDirPath}` : '实例根目录';
      if (!writable) {
        readonlyNotice = '实例运行中或状态未就绪，仅可复制，不可剪切或修改';
      } else if (!cutCheck.allowed && cutCheck.reason) {
        readonlyNotice = cutCheck.reason;
      }
      items.push(
        {
          type: 'action',
          key: 'copy',
          label: `复制 (${entries.length} 项)`,
          shortcut: 'Ctrl+C',
          icon: <Copy size={13} />,
          disabled: !copyCheck.allowed,
          reason: copyCheck.reason,
          onSelect: () => actions.onCopy(copyCheck.normalized),
        },
        {
          type: 'action',
          key: 'cut',
          label: `剪切 (${entries.length} 项)`,
          shortcut: 'Ctrl+X',
          icon: <Scissors size={13} />,
          disabled: !cutCheck.allowed,
          reason: cutCheck.reason,
          onSelect: () => actions.onCut(cutCheck.normalized),
        },
      );
      if (entry && isBrowsableFolder(entry)) {
        items.push(
          { type: 'separator', key: 'sep-paste' },
          {
            type: 'action',
            key: 'paste-copy',
            label: '复制到此目录下',
            shortcut: 'Ctrl+V',
            icon: <ClipboardCopy size={13} />,
            disabled: !copyPasteEnabled,
            reason: copyPasteReason,
            onSelect: () => handlePasteToDir(entry.path, 'copy', nodes[entry.path]?.directory),
          },
          {
            type: 'action',
            key: 'paste-move',
            label: '剪切到此目录下',
            shortcut: 'Ctrl+V',
            icon: <ClipboardPaste size={13} />,
            disabled: !cutPasteEnabled,
            reason: cutPasteReason,
            onSelect: () => handlePasteToDir(entry.path, 'move', nodes[entry.path]?.directory),
          },
        );
      }
      items.push(
        { type: 'separator', key: 'sep-single' },
        {
          type: 'action',
          key: 'rename',
          label: '重命名',
          shortcut: 'F2',
          icon: <Pencil size={13} />,
          disabled: true,
          reason: '多选时不可重命名，请单独选择一项',
          onSelect: () => {},
        },
        {
          type: 'action',
          key: 'delete',
          label: '删除',
          shortcut: 'Del',
          icon: <Trash2 size={13} />,
          danger: true,
          disabled: true,
          reason: '为防止误删，不支持批量删除，请单独选择一项',
          onSelect: () => {},
        },
        {
          type: 'action',
          key: 'download',
          label: '下载',
          icon: <Download size={13} />,
          disabled: true,
          reason: '暂不支持批量下载',
          onSelect: () => {},
        },
      );
    } else if (kind === 'file' && entry) {
      title = entry.name;
      subtitle = entry.path;
      readonlyNotice = entryReadOnlyReason(entry, writable);
      const canRename = writable && !!entry.capabilities.move && entry.path !== 'server.properties';
      const canDelete = writable && !!entry.capabilities.delete && entry.path !== 'server.properties';
      const mutRoReason = readonlyNotice || '此文件只读，不可修改';

      items.push(
        {
          type: 'action',
          key: 'open',
          label: '打开',
          icon: <File size={13} />,
          onSelect: () => actions.onOpenFile(entry),
        },
        { type: 'separator', key: 'sep-clip' },
        {
          type: 'action',
          key: 'copy',
          label: '复制',
          shortcut: 'Ctrl+C',
          icon: <Copy size={13} />,
          disabled: !copyCheck.allowed,
          reason: copyCheck.reason,
          onSelect: () => actions.onCopy([entry]),
        },
        {
          type: 'action',
          key: 'cut',
          label: '剪切',
          shortcut: 'Ctrl+X',
          icon: <Scissors size={13} />,
          disabled: !cutCheck.allowed,
          reason: cutCheck.reason,
          onSelect: () => actions.onCut([entry]),
        },
        { type: 'separator', key: 'sep-mut' },
        {
          type: 'action',
          key: 'rename',
          label: '重命名',
          shortcut: 'F2',
          icon: <Pencil size={13} />,
          disabled: !canRename,
          reason: canRename ? null : mutRoReason,
          onSelect: () => actions.onRename(entry),
        },
        {
          type: 'action',
          key: 'delete',
          label: '删除',
          shortcut: 'Del',
          icon: <Trash2 size={13} />,
          danger: true,
          disabled: !canDelete,
          reason: canDelete ? null : mutRoReason,
          onSelect: () => actions.onDelete(entry),
        },
        { type: 'separator', key: 'sep-dl' },
        {
          type: 'action',
          key: 'download',
          label: '下载',
          icon: <Download size={13} />,
          disabled: true,
          reason: '请打开文件后在右侧预览栏点击「下载」',
          onSelect: () => {},
        },
      );
    } else if (kind === 'directory' && entry) {
      title = entry.name;
      subtitle = `目录：${entry.path}`;
      readonlyNotice = entryReadOnlyReason(entry, writable) || dirRoReason;
      const canRename = writable && !!entry.capabilities.move && !entry.readonly_reason;
      const canDelete = writable && !!entry.capabilities.delete && !entry.readonly_reason;
      const mutRoReason = readonlyNotice || '此目录只读，不可修改';

      items.push(
        {
          type: 'action',
          key: 'new-file',
          label: '新建空白文件',
          icon: <FilePlus size={13} />,
          disabled: !dirCanWrite,
          reason: dirRoReason,
          onSelect: () => actions.onCreateFile(entry.path, targetDirNode),
        },
        {
          type: 'action',
          key: 'new-dir',
          label: '新建文件夹',
          icon: <FolderPlus size={13} />,
          disabled: !dirCanWrite,
          reason: dirRoReason,
          onSelect: () => actions.onCreateDirectory(entry.path, targetDirNode),
        },
        { type: 'separator', key: 'sep-clip' },
        {
          type: 'action',
          key: 'copy',
          label: '复制',
          shortcut: 'Ctrl+C',
          icon: <Copy size={13} />,
          disabled: !copyCheck.allowed,
          reason: copyCheck.reason,
          onSelect: () => actions.onCopy([entry]),
        },
        {
          type: 'action',
          key: 'cut',
          label: '剪切',
          shortcut: 'Ctrl+X',
          icon: <Scissors size={13} />,
          disabled: !cutCheck.allowed,
          reason: cutCheck.reason,
          onSelect: () => actions.onCut([entry]),
        },
        {
          type: 'action',
          key: 'paste-copy',
          label: '复制到此目录下',
          shortcut: 'Ctrl+V',
          icon: <ClipboardCopy size={13} />,
          disabled: !copyPasteEnabled,
          reason: copyPasteReason,
          onSelect: () => handlePasteToDir(entry.path, 'copy', targetDirNode),
        },
        {
          type: 'action',
          key: 'paste-move',
          label: '剪切到此目录下',
          shortcut: 'Ctrl+V',
          icon: <ClipboardPaste size={13} />,
          disabled: !cutPasteEnabled,
          reason: cutPasteReason,
          onSelect: () => handlePasteToDir(entry.path, 'move', targetDirNode),
        },
        { type: 'separator', key: 'sep-mut' },
        {
          type: 'action',
          key: 'rename',
          label: '重命名',
          shortcut: 'F2',
          icon: <Pencil size={13} />,
          disabled: !canRename,
          reason: canRename ? null : mutRoReason,
          onSelect: () => actions.onRename(entry),
        },
        {
          type: 'action',
          key: 'delete',
          label: '删除',
          shortcut: 'Del',
          icon: <Trash2 size={13} />,
          danger: true,
          disabled: !canDelete,
          reason: canDelete ? null : mutRoReason,
          onSelect: () => actions.onDelete(entry),
        },
        { type: 'separator', key: 'sep-io' },
        {
          type: 'action',
          key: 'upload',
          label: '上传',
          icon: <Upload size={13} />,
          disabled: !dirCanWrite,
          reason: dirRoReason,
          onSelect: () => actions.onUpload(entry.path, targetDirNode),
        },
        {
          type: 'action',
          key: 'download',
          label: '下载',
          icon: <Download size={13} />,
          disabled: true,
          reason: '暂不支持目录打包下载',
          onSelect: () => {},
        },
      );
    } else {
      // Blank area / root directory menu: same as folder menu without rename & delete; root cannot be copied/cut.
      const isRoot = targetDirPath === '';
      title = isRoot ? '实例根目录' : entry?.name || targetDirPath;
      subtitle = isRoot ? '目录：/' : `目录：${targetDirPath}`;
      readonlyNotice = dirRoReason;

      const hasSelected = resolvedSelectedEntries.length > 0;
      const selectedCopyCheck = hasSelected ? canCopyEntries(resolvedSelectedEntries) : null;
      const selectedCutCheck = hasSelected ? canCutEntries(resolvedSelectedEntries, writable) : null;
      const blankCopyReason = isRoot
        ? (hasSelected ? selectedCopyCheck?.reason : '未选中文件或目录，根目录不可复制')
        : (hasSelected ? selectedCopyCheck?.reason : (!entry ? '当前目录信息尚未加载' : copyCheck.reason));

      const blankCutReason = isRoot
        ? (hasSelected ? selectedCutCheck?.reason : '根目录不可剪切')
        : (hasSelected ? selectedCutCheck?.reason : (!entry ? '当前目录信息尚未加载' : cutCheck.reason));

      const copyLabel = isRoot ? '复制所选项' : (hasSelected ? '复制所选项' : '复制');
      const cutLabel = isRoot ? (hasSelected ? '剪切所选项' : '剪切') : (hasSelected ? '剪切所选项' : '剪切');

      items.push(
        {
          type: 'action',
          key: 'new-file',
          label: '新建空白文件',
          icon: <FilePlus size={13} />,
          disabled: !dirCanWrite,
          reason: dirRoReason,
          onSelect: () => actions.onCreateFile(targetDirPath, targetDirNode),
        },
        {
          type: 'action',
          key: 'new-dir',
          label: '新建文件夹',
          icon: <FolderPlus size={13} />,
          disabled: !dirCanWrite,
          reason: dirRoReason,
          onSelect: () => actions.onCreateDirectory(targetDirPath, targetDirNode),
        },
        { type: 'separator', key: 'sep-clip' },
        {
          type: 'action',
          key: 'copy',
          label: copyLabel,
          shortcut: 'Ctrl+C',
          icon: <Copy size={13} />,
          disabled: isRoot ? !hasSelected : (!entry || !copyCheck.allowed),
          reason: blankCopyReason,
          onSelect: () => {
            if (isRoot || hasSelected) {
              if (selectedCopyCheck?.allowed) actions.onCopy(selectedCopyCheck.normalized);
            } else if (entry) {
              actions.onCopy([entry]);
            }
          },
        },
        {
          type: 'action',
          key: 'cut',
          label: cutLabel,
          shortcut: 'Ctrl+X',
          icon: <Scissors size={13} />,
          disabled: isRoot ? !hasSelected : (!entry || !cutCheck.allowed),
          reason: blankCutReason,
          onSelect: () => {
            if (isRoot || hasSelected) {
              if (selectedCutCheck?.allowed) actions.onCut(selectedCutCheck.normalized);
            } else if (entry) {
              actions.onCut([entry]);
            }
          },
        },
        {
          type: 'action',
          key: 'paste-copy',
          label: '复制到此目录下',
          shortcut: 'Ctrl+V',
          icon: <ClipboardCopy size={13} />,
          disabled: !copyPasteEnabled,
          reason: copyPasteReason,
          onSelect: () => handlePasteToDir(targetDirPath, 'copy', targetDirNode),
        },
        {
          type: 'action',
          key: 'paste-move',
          label: '剪切到此目录下',
          shortcut: 'Ctrl+V',
          icon: <ClipboardPaste size={13} />,
          disabled: !cutPasteEnabled,
          reason: cutPasteReason,
          onSelect: () => handlePasteToDir(targetDirPath, 'move', targetDirNode),
        },
        { type: 'separator', key: 'sep-io' },
        {
          type: 'action',
          key: 'upload',
          label: '上传',
          icon: <Upload size={13} />,
          disabled: !dirCanWrite,
          reason: dirRoReason,
          onSelect: () => actions.onUpload(targetDirPath, targetDirNode),
        },
        {
          type: 'action',
          key: 'download',
          label: '下载',
          icon: <Download size={13} />,
          disabled: true,
          reason: '暂不支持目录打包下载',
          onSelect: () => {},
        },
      );
    }

    return { title, subtitle, readonlyNotice, items };
  }, [actions, clipboard, contextMenu, entryMap, nodes, writable, resolvedSelectedEntries]);

  const renderDirectory = (path: string, depth: number): ReactNode => {
    const node = nodes[path];
    const indent = { paddingLeft: Math.min(depth, 32) * 14 + 10 };
    if (node?.loading) return <p className="file-tree-status" style={indent}>读取中…</p>;
    if (!node?.directory) {
      return (
        <div className="file-tree-status" style={indent}>
          <span>{node?.error || '目录尚未读取'}</span>
          <button type="button" disabled={busy} onClick={() => load(path)}>重试</button>
        </div>
      );
    }
    const directory = node.directory;
    return (
      <ul
        className={`file-tree-group ${path ? 'file-tree-subtree' : ''}`}
        data-subtree-dir={path}
        data-target-dir={path}
        onContextMenu={event => {
          if (event.target === event.currentTarget) {
            event.preventDefault();
            event.stopPropagation();
            openBlankContextMenu(event.clientX, event.clientY, path);
          }
        }}
      >
        {directory.incomplete && <li className="file-tree-status" style={indent}>达到扫描上限，目录项不完整。</li>}
        {directory.entries.slice(0, node.count).map(entry => {
          const folder = isBrowsableFolder(entry);
          const open = folder && expanded.has(entry.path);
          const Icon = folder ? open ? FolderOpen : Folder : entry.kind === 'restricted' ? Lock : File;
          const isSelected = selectedSet.has(entry.path);
          const isPrimarySelected = isSelected && selectedPaths[selectedPaths.length - 1] === entry.path;
          const isMultiSelected = isSelected && selectedPaths.length > 1 && !isPrimarySelected;
          const isFocused = focusedPath === entry.path;
          const isCut = cutSet.has(entry.path);
          const isCopied = copiedSet.has(entry.path);
          const roReason = entryReadOnlyReason(entry, writable);
          const showRoTag = readOnlyEntry(entry) || !writable;
          const rowTitle = roReason ? `${entry.name}\n只读：${roReason}` : entry.name;

          return (
            <li key={entry.path}>
              <button
                ref={el => {
                  if (el) rowRefs.current.set(entry.path, el);
                  else rowRefs.current.delete(entry.path);
                }}
                data-path={entry.path}
                data-kind={folder ? 'directory' : 'file'}
                data-target-dir={folder ? entry.path : parentPath(entry.path)}
                type="button"
                className={[
                  'file-tree-row',
                  isPrimarySelected || (isSelected && selectedPaths.length === 1) ? 'is-selected' : '',
                  isMultiSelected ? 'is-multi-selected' : '',
                  isFocused ? 'is-focused' : '',
                  folder && currentPath === entry.path ? 'is-current-dir' : '',
                  isCut ? 'is-cut' : '',
                  isCopied ? 'is-copied' : '',
                ].filter(Boolean).join(' ')}
                style={{ paddingLeft: Math.min(depth, 32) * 14 + 4, minWidth: Math.min(depth, 32) * 14 + 150 }}
                title={rowTitle}
                disabled={busy}
                aria-expanded={folder ? open : undefined}
                aria-selected={isSelected ? 'true' : 'false'}
                onClick={event => handleRowClick(event, entry)}
                onFocus={() => setFocusedPath(entry.path)}
                onContextMenu={event => {
                  event.preventDefault();
                  event.stopPropagation();
                  openContextMenuForEntry(event.clientX, event.clientY, entry);
                }}
              >
                <span className="file-tree-chevron">{folder && (open ? <ChevronDown size={13} /> : <ChevronRight size={13} />)}</span>
                <Icon size={14} className={folder ? 'file-tree-folder' : 'file-tree-icon'} aria-hidden="true" />
                <span className="file-tree-name">{entry.name}</span>
                {showRoTag && (
                  <span className="file-tree-ro-tag" title={roReason || '只读'}>
                    只读
                  </span>
                )}
              </button>
              {open && renderDirectory(entry.path, depth + 1)}
            </li>
          );
        })}
        {!directory.entries.length && (
          <li
            className="file-tree-status file-tree-empty-dir"
            style={indent}
            data-subtree-dir={path}
            data-target-dir={path}
            onContextMenu={event => {
              event.preventDefault();
              event.stopPropagation();
              openBlankContextMenu(event.clientX, event.clientY, path);
            }}
          >
            空目录
          </li>
        )}
        {path !== '' && directory.entries.length > 0 && (
          <li
            className="file-tree-subtree-blank"
            data-subtree-dir={path}
            data-target-dir={path}
            aria-hidden="true"
            onContextMenu={event => {
              event.preventDefault();
              event.stopPropagation();
              openBlankContextMenu(event.clientX, event.clientY, path);
            }}
          />
        )}
        {node.count < directory.entries.length && (
          <li style={indent}>
            <button
              type="button"
              className="file-tree-more"
              disabled={busy}
              onClick={() => publish({ ...cache.current, [path]: { ...cache.current[path], count: node.count + PAGE } })}
            >
              显示更多（剩余 {directory.entries.length - node.count} 项）
            </button>
          </li>
        )}
      </ul>
    );
  };

  return (
    <Fragment>
      <div
        ref={paneRef}
        tabIndex={-1}
        className="file-tree-pane-inner"
        style={{ display: 'flex', flexDirection: 'column', flex: 1, minHeight: 0, overflow: 'hidden' }}
        onKeyDown={handleTreeKeyDown}
      >
        <div
          className="file-tree-root-bar"
          data-target-dir=""
          onContextMenu={event => {
            event.preventDefault();
            event.stopPropagation();
            setFocusedPath('');
            openBlankContextMenu(event.clientX, event.clientY, '');
          }}
        >
          <button
            ref={el => {
              if (el) rowRefs.current.set('', el);
              else rowRefs.current.delete('');
            }}
            data-path=""
            data-kind="directory"
            data-target-dir=""
            type="button"
            className={`file-tree-row ${focusedPath === '' ? 'is-focused' : ''}`}
            disabled={busy}
            aria-expanded={expanded.has('')}
            title={!writable ? '实例根目录（只读：实例运行中或状态未就绪）' : '实例根目录（右键可新建、上传、粘贴）'}
            onClick={event => {
              event.currentTarget.focus({ preventScroll: true });
              setFocusedPath('');
              toggle('');
            }}
            onFocus={() => {
              setFocusedPath('');
            }}
          >
            {expanded.has('') ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
            <Folder size={14} />
            <span>实例根目录</span>
            {!writable && <span className="file-tree-ro-tag" title="实例运行中或状态未就绪，仅可查看与复制">只读</span>}
          </button>
          <button
            type="button"
            className="file-button mc-btn mc-btn-gray"
            disabled={busy}
            onClick={onRefresh}
            aria-label="刷新文件树"
            title="刷新文件树"
          >
            <RefreshCw size={13} />
          </button>
        </div>

        <div
          className="file-tree-container mc-scrollbar"
          aria-label="实例文件树"
          data-target-dir=""
          onClick={event => {
            if (event.target === event.currentTarget) {
              setFocusedPath('');
              (rowRefs.current.get('') || paneRef.current)?.focus({ preventScroll: true });
            }
          }}
          onContextMenu={event => {
            if (event.target === event.currentTarget) {
              event.preventDefault();
              event.stopPropagation();
              setFocusedPath('');
              openBlankContextMenu(event.clientX, event.clientY, '');
            }
          }}
        >
          {budgetError && <p className="file-tree-status">{budgetError}</p>}
          {expanded.has('') && renderDirectory('', 1)}
          <div
            className="file-tree-blank-fill"
            data-target-dir=""
            aria-hidden="true"
            onClick={() => {
              setFocusedPath('');
              (rowRefs.current.get('') || paneRef.current)?.focus({ preventScroll: true });
            }}
            onContextMenu={event => {
              event.preventDefault();
              event.stopPropagation();
              setFocusedPath('');
              openBlankContextMenu(event.clientX, event.clientY, '');
            }}
          />
        </div>

        {!writable && (
          <div className="file-tree-status-strip is-readonly" role="status">
            <span className="file-tree-status-text">
              <Lock size={11} aria-hidden="true" />
              <span>只读模式：可浏览、下载与复制，剪切/粘贴/新建/删除需停止实例</span>
            </span>
          </div>
        )}

        {resolvedSelectedEntries.length > 1 && (
          <div className="file-tree-status-strip" role="status">
            <span className="file-tree-status-text font-mono-code">
              已选中 {resolvedSelectedEntries.length} 项
            </span>
            <div className="file-tree-status-actions">
              <button
                type="button"
                className="file-button mc-btn mc-btn-gray file-tree-mini-btn"
                disabled={busy}
                onClick={handleCopy}
              >
                复制
              </button>
              <button
                type="button"
                className="file-button mc-btn mc-btn-gray file-tree-mini-btn"
                disabled={busy || !canCutEntries(resolvedSelectedEntries, writable).allowed}
                title={canCutEntries(resolvedSelectedEntries, writable).reason || undefined}
                onClick={handleCut}
              >
                剪切
              </button>
              <button
                type="button"
                className="file-button mc-btn mc-btn-gray file-tree-mini-btn"
                disabled={busy}
                onClick={() => onSelectionChange([])}
              >
                清除
              </button>
            </div>
          </div>
        )}

        {clipboard && clipboard.entries.length > 0 && (
          <div className="file-tree-status-strip" role="status" aria-live="polite">
            <span
              className="file-tree-status-text font-mono-code"
              title={clipboard.entries.map(item => item.path).join('\n')}
            >
              {describeClipboard(clipboard)}
            </span>
            <div className="file-tree-status-actions">
              <button
                type="button"
                className="file-button mc-btn mc-btn-gray file-tree-mini-btn"
                disabled={busy}
                onClick={actions.onCancelClipboard}
              >
                <X size={11} />
                <span>取消</span>
              </button>
            </div>
          </div>
        )}

        {treeNotice && (
          <div className="file-tree-status-strip" role="status">
            <span className="file-tree-status-text font-mono-code">
              {treeNotice}
            </span>
            <div className="file-tree-status-actions">
              <button
                type="button"
                className="file-button mc-btn mc-btn-gray file-tree-mini-btn"
                onClick={() => setTreeNotice(null)}
                aria-label="关闭提示"
              >
                <X size={11} />
              </button>
            </div>
          </div>
        )}

        <div className="file-tree-help-bar font-mono-code">
          右键目录/空白处可新建与上传 · Shift/Ctrl 多选 · Ctrl+C/X/V 复制粘贴
        </div>
      </div>

      {menuDescriptor && (
        <FileContextMenu
          open={!!contextMenu}
          x={contextMenu!.x}
          y={contextMenu!.y}
          title={menuDescriptor.title}
          subtitle={menuDescriptor.subtitle}
          readonlyNotice={menuDescriptor.readonlyNotice}
          items={menuDescriptor.items}
          portalContainer={paneRef.current?.closest('dialog[open]')}
          onClose={closeContextMenu}
          onFeedback={message => triggerErrorDialog('只读限制', message)}
          onPasteFallback={handlePaste}
        />
      )}
    </Fragment>
  );
}
