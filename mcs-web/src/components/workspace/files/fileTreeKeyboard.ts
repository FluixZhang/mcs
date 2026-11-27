import type { KeyboardEvent as ReactKeyboardEvent, MutableRefObject, RefObject } from 'react';
import { parentPath, type FileEntry } from './api';
import { entryReadOnlyReason, togglePathSelection, type ClipboardState } from './fileSelection';
import type { FileTreeActionCallbacks } from './FileTree';
import { isBrowsableFolder } from './useFileTreeLoader';

function isEditableTarget(target: EventTarget | null): boolean {
  if (!target || !(target instanceof Element)) return false;
  return !!target.closest('input, textarea, select, [contenteditable="true"]');
}

export type FileTreeKeyboardParams = {
  busy: boolean;
  contextMenuOpen: boolean;
  writable: boolean;
  clipboard: ClipboardState | null;
  visibleItems: { entry: FileEntry; depth: number; parent: string }[];
  visiblePaths: string[];
  selectedPaths: string[];
  resolvedSelectedEntries: FileEntry[];
  focusedPath: string | null;
  expanded: Set<string>;
  entryMap: Map<string, FileEntry>;
  anchorPathRef: MutableRefObject<string | null>;
  rowRefs: MutableRefObject<Map<string, HTMLButtonElement>>;
  paneRef: RefObject<HTMLDivElement | null>;
  actions: FileTreeActionCallbacks;
  onSelectionChange: (entries: FileEntry[]) => void;
  setFocusedPath: (path: string | null) => void;
  focusRow: (path: string) => void;
  selectSingle: (entry: FileEntry) => void;
  selectRangeTo: (targetPath: string) => void;
  toggle: (path: string) => void;
  handleCopy: () => void;
  handleCut: () => void;
  handlePaste: () => void;
  triggerErrorDialog: (title: string, message: string) => void;
  openContextMenuForEntry: (x: number, y: number, entry: FileEntry) => void;
  openBlankContextMenu: (x: number, y: number, targetDirPath: string) => void;
};

export function handleFileTreeKeyDown(
  event: ReactKeyboardEvent<HTMLDivElement>,
  params: FileTreeKeyboardParams,
) {
  const {
    busy,
    contextMenuOpen,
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
  } = params;

  if (busy || contextMenuOpen) return;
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
      triggerErrorDialog('操作限制', '为防止误删，每次只能删除一个文件或目录');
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
}
