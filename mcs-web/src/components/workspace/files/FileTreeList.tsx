import type { MouseEvent as ReactMouseEvent, MutableRefObject } from 'react';
import {
  ChevronDown,
  ChevronRight,
  File,
  Folder,
  FolderOpen,
  Lock,
} from 'lucide-react';
import { parentPath, type FileEntry } from './api';
import { entryReadOnlyReason, readOnlyEntry } from './fileSelection';
import { isBrowsableFolder, type TreeNode } from './useFileTreeLoader';

type FileTreeListProps = {
  path: string;
  depth: number;
  nodes: Record<string, TreeNode>;
  expanded: Set<string>;
  selectedPaths: string[];
  selectedSet: Set<string>;
  focusedPath: string | null;
  currentPath: string;
  cutSet: Set<string>;
  copiedSet: Set<string>;
  writable: boolean;
  busy: boolean;
  rowRefs: MutableRefObject<Map<string, HTMLButtonElement>>;
  onLoad: (path: string) => void;
  onLoadMore: (path: string) => void;
  onRowClick: (event: ReactMouseEvent<HTMLButtonElement>, entry: FileEntry) => void;
  onRowFocus: (path: string) => void;
  onEntryContextMenu: (x: number, y: number, entry: FileEntry) => void;
  onBlankContextMenu: (x: number, y: number, targetDirPath: string) => void;
};

export function FileTreeList(props: FileTreeListProps) {
  const {
    path,
    depth,
    nodes,
    expanded,
    selectedPaths,
    selectedSet,
    focusedPath,
    currentPath,
    cutSet,
    copiedSet,
    writable,
    busy,
    rowRefs,
    onLoad,
    onLoadMore,
    onRowClick,
    onRowFocus,
    onEntryContextMenu,
    onBlankContextMenu,
  } = props;

  const node = nodes[path];
  const indent = { paddingLeft: Math.min(depth, 32) * 14 + 10 };

  if (node?.loading) {
    return <p className="file-tree-status" style={indent}>读取中…</p>;
  }
  if (!node?.directory) {
    return (
      <div className="file-tree-status" style={indent}>
        <span>{node?.error || '目录尚未读取'}</span>
        <button type="button" disabled={busy} onClick={() => onLoad(path)}>重试</button>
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
          onBlankContextMenu(event.clientX, event.clientY, path);
        }
      }}
    >
      {directory.incomplete && (
        <li className="file-tree-status" style={indent}>达到扫描上限，目录项不完整。</li>
      )}
      {directory.entries.slice(0, node.count).map(entry => {
        const folder = isBrowsableFolder(entry);
        const open = folder && expanded.has(entry.path);
        const Icon = folder ? (open ? FolderOpen : Folder) : entry.kind === 'restricted' ? Lock : File;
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
              onClick={event => onRowClick(event, entry)}
              onFocus={() => onRowFocus(entry.path)}
              onContextMenu={event => {
                event.preventDefault();
                event.stopPropagation();
                onEntryContextMenu(event.clientX, event.clientY, entry);
              }}
            >
              <span className="file-tree-chevron">
                {folder && (open ? <ChevronDown size={13} /> : <ChevronRight size={13} />)}
              </span>
              <Icon size={14} className={folder ? 'file-tree-folder' : 'file-tree-icon'} aria-hidden="true" />
              <span className="file-tree-name">{entry.name}</span>
              {showRoTag && (
                <span className="file-tree-ro-tag" title={roReason || '只读'}>
                  只读
                </span>
              )}
            </button>
            {open && <FileTreeList {...props} path={entry.path} depth={depth + 1} />}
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
            onBlankContextMenu(event.clientX, event.clientY, path);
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
            onBlankContextMenu(event.clientX, event.clientY, path);
          }}
        />
      )}
      {node.count < directory.entries.length && (
        <li style={indent}>
          <button
            type="button"
            className="file-tree-more"
            disabled={busy}
            onClick={() => onLoadMore(path)}
          >
            显示更多（剩余 {directory.entries.length - node.count} 项）
          </button>
        </li>
      )}
    </ul>
  );
}
