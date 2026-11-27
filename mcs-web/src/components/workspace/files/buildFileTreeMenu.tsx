import {
  ClipboardCopy,
  ClipboardPaste,
  Copy,
  Download,
  File,
  FilePlus,
  FolderPlus,
  Pencil,
  Scissors,
  Trash2,
  Upload,
} from 'lucide-react';
import type { Directory, FileEntry } from './api';
import type { ContextMenuItem } from './FileContextMenu';
import {
  canCopyEntries,
  canCutEntries,
  canPasteIntoDirectory,
  directoryReadOnlyReason,
  entryReadOnlyReason,
  type ClipboardState,
} from './fileSelection';
import type { FileTreeActionCallbacks } from './FileTree';
import { isBrowsableFolder, type TreeNode } from './useFileTreeLoader';

export type ContextMenuState = {
  x: number;
  y: number;
  kind: 'file' | 'directory' | 'blank' | 'multi';
  targetDirPath: string;
  entry?: FileEntry;
  entries: FileEntry[];
};

export type ContextMenuDescriptor = {
  title: string;
  subtitle: string | null;
  readonlyNotice: string | null;
  items: ContextMenuItem[];
};

export function buildFileTreeMenu({
  contextMenu,
  nodes,
  entryMap,
  clipboard,
  writable,
  resolvedSelectedEntries,
  actions,
  onPasteToDir,
}: {
  contextMenu: ContextMenuState;
  nodes: Record<string, TreeNode>;
  entryMap: Map<string, FileEntry>;
  clipboard: ClipboardState | null;
  writable: boolean;
  resolvedSelectedEntries: FileEntry[];
  actions: FileTreeActionCallbacks;
  onPasteToDir: (targetDirPath: string, mode: 'copy' | 'move', targetDir?: Directory) => void;
}): ContextMenuDescriptor {
  const { kind, targetDirPath, entry, entries } = contextMenu;
  const targetDirNode = nodes[targetDirPath]?.directory;
  const targetDirEntry = targetDirPath
    ? (entryMap.get(targetDirPath) ?? (kind === 'directory' ? entry : undefined))
    : undefined;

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
          onSelect: () => onPasteToDir(entry.path, 'copy', nodes[entry.path]?.directory),
        },
        {
          type: 'action',
          key: 'paste-move',
          label: '剪切到此目录下',
          shortcut: 'Ctrl+V',
          icon: <ClipboardPaste size={13} />,
          disabled: !cutPasteEnabled,
          reason: cutPasteReason,
          onSelect: () => onPasteToDir(entry.path, 'move', nodes[entry.path]?.directory),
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
        onSelect: () => onPasteToDir(entry.path, 'copy', targetDirNode),
      },
      {
        type: 'action',
        key: 'paste-move',
        label: '剪切到此目录下',
        shortcut: 'Ctrl+V',
        icon: <ClipboardPaste size={13} />,
        disabled: !cutPasteEnabled,
        reason: cutPasteReason,
        onSelect: () => onPasteToDir(entry.path, 'move', targetDirNode),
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
        onSelect: () => onPasteToDir(targetDirPath, 'copy', targetDirNode),
      },
      {
        type: 'action',
        key: 'paste-move',
        label: '剪切到此目录下',
        shortcut: 'Ctrl+V',
        icon: <ClipboardPaste size={13} />,
        disabled: !cutPasteEnabled,
        reason: cutPasteReason,
        onSelect: () => onPasteToDir(targetDirPath, 'move', targetDirNode),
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
}
