import { parentPath, reasonLabel, type Directory, type FileEntry } from './api.ts';

export type ClipboardState = {
  mode: 'copy' | 'move';
  entries: FileEntry[];
};

export function readOnlyEntry(entry: FileEntry): boolean {
  return entry.kind === 'directory'
    ? !entry.capabilities.create && !entry.capabilities.move && !entry.capabilities.delete
    : !entry.capabilities.editable && !entry.capabilities.move && !entry.capabilities.delete;
}

export function entryReadOnlyReason(entry: FileEntry, writable: boolean): string | null {
  if (entry.readonly_reason) return entry.readonly_reason;
  if (!writable) return '实例运行中或状态未就绪，仅可浏览和下载';
  if (readOnlyEntry(entry)) {
    return entry.reason ? reasonLabel(entry.reason) : '此项受保护或权限不允许修改，仅可查看';
  }
  return null;
}

export function directoryReadOnlyReason(
  dir: Directory | null | undefined,
  dirEntry: FileEntry | null | undefined,
  dirPath: string,
  writable: boolean,
): string | null {
  if (dirEntry?.readonly_reason) return dirEntry.readonly_reason;
  if (!writable) return '实例运行中或状态未就绪，仅可浏览和下载';
  if (dir) {
    if (!dir.capabilities.create) {
      return dir.reason ? reasonLabel(dir.reason) : '当前目录不可写入';
    }
    return null;
  }
  if (dirEntry) {
    if (!dirEntry.capabilities.create) {
      return dirEntry.reason ? reasonLabel(dirEntry.reason) : '当前目录不可写入';
    }
    return null;
  }
  return dirPath === '' ? '正在读取根目录权限，请稍候' : '目标目录尚未加载，无法确认写入权限';
}

export function resolveTargetDirectoryPath(
  entry: FileEntry | null | undefined,
  fallbackPath: string,
): string {
  if (!entry) return fallbackPath;
  if (entry.kind === 'directory' && entry.capabilities.browse) return entry.path;
  return parentPath(entry.path);
}

export type TreeElementLike = {
  dataset?: Record<string, string | undefined>;
  getAttribute?: (name: string) => string | null;
  closest?: (selector: string) => TreeElementLike | null;
};

export function resolveTargetDirectoryFromElement(
  el: TreeElementLike | null | undefined,
): string {
  if (!el || typeof el.closest !== 'function') return '';

  if (el.closest('.file-context-menu')) return '';
  if (el.closest('.file-tree-root-bar')) return '';
  if (el.closest('.file-tree-blank-fill')) return '';

  const rowBtn = el.closest('.file-tree-row');
  if (rowBtn) {
    const kind =
      rowBtn.dataset?.kind ??
      (typeof rowBtn.getAttribute === 'function' ? rowBtn.getAttribute('data-kind') : undefined);
    const path =
      rowBtn.dataset?.path ??
      (typeof rowBtn.getAttribute === 'function' ? rowBtn.getAttribute('data-path') : undefined) ??
      '';

    if (kind === 'directory') {
      return path;
    }
    return parentPath(path);
  }

  const targetDirEl = el.closest('[data-target-dir]');
  if (targetDirEl) {
    const val =
      targetDirEl.dataset?.targetDir ??
      (typeof targetDirEl.getAttribute === 'function' ? targetDirEl.getAttribute('data-target-dir') : undefined);
    if (val !== undefined && val !== null) {
      return val;
    }
  }

  const subtreeEl = el.closest('[data-subtree-dir]');
  if (subtreeEl) {
    const val =
      subtreeEl.dataset?.subtreeDir ??
      (typeof subtreeEl.getAttribute === 'function' ? subtreeEl.getAttribute('data-subtree-dir') : undefined);
    if (val !== undefined && val !== null) {
      return val;
    }
  }

  return '';
}

export function computeRangeSelection(
  visiblePaths: string[],
  anchorPath: string | null,
  targetPath: string,
): string[] {
  const targetIndex = visiblePaths.indexOf(targetPath);
  if (targetIndex === -1) return [targetPath];
  const anchorIndex = anchorPath ? visiblePaths.indexOf(anchorPath) : -1;
  if (anchorIndex === -1) return [targetPath];
  const start = Math.min(anchorIndex, targetIndex);
  const end = Math.max(anchorIndex, targetIndex);
  return visiblePaths.slice(start, end + 1);
}

export function togglePathSelection(selectedPaths: string[], targetPath: string): string[] {
  if (selectedPaths.includes(targetPath)) {
    return selectedPaths.filter(path => path !== targetPath);
  }
  return [...selectedPaths, targetPath];
}

/**
 * When Shift/Ctrl selection spans a folder and its descendants, keep only the
 * top-most selected ancestors so transfer batches remain valid without failing.
 */
export function dedupeTopLevelEntries(entries: FileEntry[]): FileEntry[] {
  const selectedPaths = new Set(entries.map(entry => entry.path));
  const seen = new Set<string>();
  return entries.filter(entry => {
    if (seen.has(entry.path)) return false;
    seen.add(entry.path);
    let current = parentPath(entry.path);
    while (current) {
      if (selectedPaths.has(current)) return false;
      current = parentPath(current);
    }
    return true;
  });
}

export function canCopyEntries(
  entries: FileEntry[],
): { allowed: boolean; reason: string | null; normalized: FileEntry[] } {
  const normalized = dedupeTopLevelEntries(entries);
  if (!normalized.length) {
    return { allowed: false, reason: '请先选择文件或目录', normalized: [] };
  }
  if (normalized.some(entry => !entry.path)) {
    return { allowed: false, reason: '根目录不可复制', normalized };
  }
  const inaccessible = normalized.find(
    entry => entry.kind === 'restricted' || !entry.revision,
  );
  if (inaccessible) {
    return {
      allowed: false,
      reason: inaccessible.reason ? reasonLabel(inaccessible.reason) : '包含不可访问或缺少版本信息的项目，不可复制',
      normalized,
    };
  }
  const readonlyDir = normalized.find(
    entry => entry.kind === 'directory' && (entry.readonly_reason || readOnlyEntry(entry)),
  );
  if (readonlyDir) {
    return {
      allowed: false,
      reason: readonlyDir.readonly_reason || (readonlyDir.reason ? reasonLabel(readonlyDir.reason) : '受保护只读目录不可复制'),
      normalized,
    };
  }
  if (normalized.length > 128) {
    return { allowed: false, reason: '单次最多选择 128 项', normalized };
  }
  return { allowed: true, reason: null, normalized };
}

export function canCutEntries(
  entries: FileEntry[],
  writable: boolean,
): { allowed: boolean; reason: string | null; normalized: FileEntry[] } {
  const normalized = dedupeTopLevelEntries(entries);
  if (!normalized.length) {
    return { allowed: false, reason: '请先选择文件或目录', normalized: [] };
  }
  if (normalized.some(entry => !entry.path)) {
    return { allowed: false, reason: '根目录不可剪切', normalized };
  }
  if (!writable) {
    return { allowed: false, reason: '实例运行中或状态未就绪，只读状态下不可剪切', normalized };
  }
  const inaccessible = normalized.find(
    entry => entry.kind === 'restricted' || !entry.revision,
  );
  if (inaccessible) {
    return {
      allowed: false,
      reason: inaccessible.reason ? reasonLabel(inaccessible.reason) : '包含不可访问或缺少版本信息的项目，不可剪切',
      normalized,
    };
  }
  const readonlyItem = normalized.find(
    entry => !entry.capabilities.move || !!entry.readonly_reason,
  );
  if (readonlyItem) {
    return {
      allowed: false,
      reason: entryReadOnlyReason(readonlyItem, writable) || '所选项包含只读或受保护路径，不可剪切',
      normalized,
    };
  }
  if (normalized.length > 128) {
    return { allowed: false, reason: '单次最多选择 128 项', normalized };
  }
  return { allowed: true, reason: null, normalized };
}

export function canPasteIntoDirectory(
  clipboard: ClipboardState | null,
  dir: Directory | null | undefined,
  dirEntry: FileEntry | null | undefined,
  dirPath: string,
  writable: boolean,
): { allowed: boolean; reason: string | null } {
  if (!clipboard || !clipboard.entries.length) {
    return { allowed: false, reason: '剪贴板为空' };
  }
  const dirRo = directoryReadOnlyReason(dir, dirEntry, dirPath, writable);
  if (dirRo) {
    return { allowed: false, reason: dirRo };
  }
  for (const source of clipboard.entries) {
    if (source.kind === 'directory') {
      if (dirPath === source.path || dirPath.startsWith(`${source.path}/`)) {
        return {
          allowed: false,
          reason: `不可将目录「${source.name}」粘贴到自身或其子目录中`,
        };
      }
    }
  }
  for (const source of clipboard.entries) {
    if (parentPath(source.path) === dirPath) {
      if (clipboard.mode === 'move') {
        return {
          allowed: false,
          reason: `「${source.name}」已在目标目录中，不可原地剪切`,
        };
      }
      if (clipboard.mode === 'copy') {
        return {
          allowed: false,
          reason: `「${source.name}」已在目标目录中，不可原地复制`,
        };
      }
    }
  }
  return { allowed: true, reason: null };
}

export function describeClipboard(clipboard: ClipboardState): string {
  const verb = clipboard.mode === 'copy' ? '已复制' : '已剪切';
  const count = clipboard.entries.length;
  if (count === 1) {
    return `${verb} 1 项（${clipboard.entries[0].name}）`;
  }
  return `${verb} ${count} 项`;
}

export function pathAffectedByChange(candidatePath: string | undefined | null, changedPath: string): boolean {
  if (!candidatePath) return false;
  return candidatePath === changedPath || candidatePath.startsWith(`${changedPath}/`);
}

export function remapPathAfterRename(
  currentPath: string,
  oldPath: string,
  newPath: string,
): string | null {
  if (!currentPath) return currentPath;
  if (currentPath === oldPath) return newPath;
  if (currentPath.startsWith(`${oldPath}/`)) {
    return `${newPath}${currentPath.slice(oldPath.length)}`;
  }
  return null;
}
