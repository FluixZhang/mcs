import {
  Fragment,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent as ReactMouseEvent,
} from 'react';
import {
  ChevronDown,
  ChevronRight,
  Folder,
  RefreshCw,
} from 'lucide-react';
import {
  parentPath,
  type Directory,
  type FileEntry,
} from './api';
import { FileContextMenu } from './FileContextMenu';
import {
  canCopyEntries,
  canCutEntries,
  canPasteIntoDirectory,
  computeRangeSelection,
  readOnlyEntry,
  resolveTargetDirectoryFromElement,
  togglePathSelection,
  type ClipboardState,
} from './fileSelection';
import { buildFileTreeMenu, type ContextMenuState } from './buildFileTreeMenu';
import { handleFileTreeKeyDown } from './fileTreeKeyboard';
import { FileTreeList } from './FileTreeList';
import { FileTreeStatusBar } from './FileTreeStatusBar';
import { isBrowsableFolder, useFileTreeLoader } from './useFileTreeLoader';
import './tree-menu.css';

export { readOnlyEntry };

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
  const { nodes, expanded, budgetError, load, toggle, loadMore } = useFileTreeLoader({
    base,
    refreshKey,
    revealPath,
    busy,
    onDirectory,
  });

  const [focusedPath, setFocusedPath] = useState<string | null>(null);
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);
  const [treeNotice, setTreeNotice] = useState<string | null>(null);

  const rowRefs = useRef(new Map<string, HTMLButtonElement>());
  const anchorPathRef = useRef<string | null>(null);
  const paneRef = useRef<HTMLDivElement>(null);
  const mousePosRef = useRef<{ x: number; y: number } | null>(null);
  const noticeTimerRef = useRef<number | null>(null);

  useEffect(() => {
    const handleWindowMouseMove = (event: MouseEvent) => {
      mousePosRef.current = { x: event.clientX, y: event.clientY };
    };
    window.addEventListener('mousemove', handleWindowMouseMove, { passive: true });
    return () => {
      window.removeEventListener('mousemove', handleWindowMouseMove);
    };
  }, []);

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
    rowRefs.current.get(targetDirPath)?.focus({ preventScroll: true });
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

  const menuDescriptor = useMemo(() => {
    if (!contextMenu) return null;
    return buildFileTreeMenu({
      contextMenu,
      nodes,
      entryMap,
      clipboard,
      writable,
      resolvedSelectedEntries,
      actions,
      onPasteToDir: handlePasteToDir,
    });
  }, [actions, clipboard, contextMenu, entryMap, handlePasteToDir, nodes, resolvedSelectedEntries, writable]);

  return (
    <Fragment>
      <div
        ref={paneRef}
        tabIndex={-1}
        className="file-tree-pane-inner"
        style={{ display: 'flex', flexDirection: 'column', flex: 1, minHeight: 0, overflow: 'hidden' }}
        onKeyDown={event => handleFileTreeKeyDown(event, {
          busy,
          contextMenuOpen: !!contextMenu,
          writable,
          clipboard,
          visibleItems,
          visiblePaths,
          selectedPaths,
          resolvedSelectedEntries,
          focusedPath,
          expanded,
          entryMap,
          anchorPathRef,
          rowRefs,
          paneRef,
          actions,
          onSelectionChange,
          setFocusedPath,
          focusRow,
          selectSingle,
          selectRangeTo,
          toggle,
          handleCopy,
          handleCut,
          handlePaste,
          triggerErrorDialog,
          openContextMenuForEntry,
          openBlankContextMenu,
        })}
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
            onFocus={() => setFocusedPath('')}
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
          {expanded.has('') && (
            <FileTreeList
              path=""
              depth={1}
              nodes={nodes}
              expanded={expanded}
              selectedPaths={selectedPaths}
              selectedSet={selectedSet}
              focusedPath={focusedPath}
              currentPath={currentPath}
              cutSet={cutSet}
              copiedSet={copiedSet}
              writable={writable}
              busy={busy}
              rowRefs={rowRefs}
              onLoad={load}
              onLoadMore={loadMore}
              onRowClick={handleRowClick}
              onRowFocus={setFocusedPath}
              onEntryContextMenu={openContextMenuForEntry}
              onBlankContextMenu={openBlankContextMenu}
            />
          )}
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

        <FileTreeStatusBar
          writable={writable}
          busy={busy}
          resolvedSelectedEntries={resolvedSelectedEntries}
          clipboard={clipboard}
          treeNotice={treeNotice}
          onCopy={handleCopy}
          onCut={handleCut}
          onClearSelection={() => onSelectionChange([])}
          onCancelClipboard={actions.onCancelClipboard}
          onDismissNotice={() => setTreeNotice(null)}
        />
      </div>

      {menuDescriptor && contextMenu && (
        <FileContextMenu
          open={!!contextMenu}
          x={contextMenu.x}
          y={contextMenu.y}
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
