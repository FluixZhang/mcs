import { useCallback, useEffect, useRef, useState } from 'react';
import {
  ArrowLeft,
  ChevronDown,
  ChevronRight,
  Folder,
  RefreshCw,
  Search,
  Download,
  X,
  AlertCircle,
  AlertTriangle,
  Upload,
  File,
} from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import {
  filesRequest,
  buildSearchPayload,
  resolveSearchHitAction,
  uploadFile,
  outcomeWarning,
  type MutationOutcome,
  parentPath,
  joinPath,
  validPath,
  failureMessage,
  reasonLabel,
  FileFailure,
  type Directory,
  type FileEntry,
  type TextDocument,
  type SearchResults,
} from './api';
import { TextEditor, ChangeComparison, editorText, originalText, mixedNewlines } from './TextEditor';
import { SearchHitRow, formatMtime } from './FileVisuals';
import { FileTree, readOnlyEntry, type FileTreeActionCallbacks } from './FileTree';
import { PatchToolbar } from './PatchToolbar';
import { TransferConfirmDialog } from './TransferConfirmDialog';
import {
  entryReadOnlyReason,
  pathAffectedByChange,
  remapPathAfterRename,
  type ClipboardState,
} from './fileSelection';
import { ImagePreview } from './ImagePreview';
import { OpenWith, VIEWER_LABELS } from './OpenWith';
import { NbtPreview } from './NbtPreview';
import type { ViewerMode } from './api';
import { useFileSidebarResize } from './useFileSidebarResize';
import './files.css';

export type LeaveGuard = (next: () => void) => boolean;
type Operation = { kind: 'file' | 'directory' | 'upload' | 'delete' | 'rename' | 'move'; entry?: FileEntry; parent: Directory };
type Props = { instanceId: string; serverState?: string; recoveryNeeded?: boolean; onGuard: (guard: LeaveGuard | null) => void };
const sizeLabel = (size?: number) => typeof size !== 'number' || !Number.isFinite(size) ? '—' : size < 1024 ? `${size} B` : size < 1048576 ? `${(size / 1024).toFixed(1)} KB` : `${(size / 1048576).toFixed(1)} MB`;
const isDirectory = (entry: FileEntry) => entry.kind === 'directory';
const UNKNOWN_MUTATION_WARNING = '请求已发出，但提交结果未知，请核对；请勿重复提交';

export function FileManager({ instanceId, serverState, recoveryNeeded, onGuard }: Props) {
  const { sidebarId, workspaceProps, resizeHandle } = useFileSidebarResize();
  const base = `/api/instances/${encodeURIComponent(instanceId)}/files`;
  const [path, setPath] = useState('');
  const [treeRevision, setTreeRevision] = useState(0);
  const [previewReason, setPreviewReason] = useState('');
  const [editorSearchOpen, setEditorSearchOpen] = useState(false);
  const [viewerEntry, setViewerEntry] = useState<FileEntry | null>(null);
  const [viewerMode, setViewerMode] = useState<ViewerMode>('info');
  const [nbtResumeSlot, setNbtResumeSlot] = useState<number>();
  const [viewerSequence, setViewerSequence] = useState(0);
  const [pendingModeConfirm, setPendingModeConfirm] = useState<{ path: string; revision: string; mode: ViewerMode } | null>(null);
  const [openTarget, setOpenTarget] = useState<string>('');
  const [imageFit, setImageFit] = useState(true);
  const [imageDimensions, setImageDimensions] = useState('');
  const [directory, setDirectory] = useState<Directory | null>(null);
  const directoryRef = useRef(directory); directoryRef.current = directory;
  const [listing, setListing] = useState(false);
  const [page, setPage] = useState(0);
  const [pickerPage, setPickerPage] = useState(0);
  const [selected, setSelected] = useState<FileEntry | null>(null);
  const selectedRef = useRef(selected); selectedRef.current = selected;
  const [selectedEntries, setSelectedEntries] = useState<FileEntry[] | null>(null);
  const [clipboard, setClipboard] = useState<ClipboardState | null>(null);
  const [transferRequest, setTransferRequest] = useState<{
    mode: 'copy' | 'move';
    sources: FileEntry[];
    targetDirectoryPath: string;
  } | null>(null);
  const [transferBusy, setTransferBusy] = useState(false);
  const [treeRevealOverride, setTreeRevealOverride] = useState('');
  const [document, setDocument] = useState<TextDocument | null>(null);
  const [value, setValue] = useState('');
  const [editing, setEditing] = useState(false);
  const [reading, setReading] = useState(false);
  const [line, setLine] = useState(1);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [auditWarning, setAuditWarning] = useState('');
  const [durabilityWarning, setDurabilityWarning] = useState('');
  const [conflict, setConflict] = useState(false);
  const [serverCopy, setServerCopy] = useState<TextDocument | null>(null);
  const [busy, setBusy] = useState(false);
  const submitting = useRef(false);
  const alive = useRef(true);
  const [compare, setCompare] = useState(false);
  const [pendingLeave, setPendingLeave] = useState<(() => void) | null>(null);
  const [operation, setOperation] = useState<Operation | null>(null);
  const [input, setInput] = useState('');
  const renameInput = useRef<HTMLInputElement>(null);
  useEffect(() => {
    const field = renameInput.current;
    if (operation?.kind !== 'rename' || !field) return;
    const dot = field.value.lastIndexOf('.');
    field.focus();
    field.setSelectionRange(0, operation.entry?.kind === 'file' && dot > 0 ? dot : field.value.length);
  }, [operation]);
  const [, setConfirmed] = useState(false);
  const [operationError, setOperationError] = useState('');
  const [errorDialog, setErrorDialog] = useState<{ title: string; message: string } | null>(null);
  const [operationConflict, setOperationConflict] = useState(false);
  const [operationOutcome, setOperationOutcome] = useState<{ outcome: MutationOutcome; destination: string; unknown?: boolean } | null>(null);
  const [verifiedNavigation, setVerifiedNavigation] = useState<string | null>(null);
  const [upload, setUpload] = useState<File | null>(null);
  const [progress, setProgress] = useState(0);
  const [picker, setPicker] = useState(false);
  const [pickerPath, setPickerPath] = useState('');
  const [pickerDirectory, setPickerDirectory] = useState<Directory | null>(null);
  const [pickerError, setPickerError] = useState('');
  const [query, setQuery] = useState('');
  const [include, setInclude] = useState('');
  const [includeOpen, setIncludeOpen] = useState(false);
  const [includeLogs, setIncludeLogs] = useState(false);
  const [results, setResults] = useState<SearchResults | null>(null);
  const [searching, setSearching] = useState(false);
  const [sidebarTab, setSidebarTab] = useState<'explorer' | 'search'>('explorer');
  const [mobileView, setMobileView] = useState<'sidebar' | 'editor'>('sidebar');

  useEffect(() => setPage(0), [results]);
  useEffect(() => setPickerPage(0), [pickerPath, pickerDirectory]);
  const listRequest = useRef<{ controller?: AbortController; sequence: number }>({ sequence: 0 });
  const textRequest = useRef<{ controller?: AbortController; sequence: number }>({ sequence: 0 });
  const searchRequest = useRef<{ controller?: AbortController; sequence: number }>({ sequence: 0 });
  const pickerSequence = useRef(0);
  const metadataRequest = useRef<{ controller?: AbortController; sequence: number }>({ sequence: 0 });
  const writable = ['STOPPED', 'CRASHED'].includes(serverState || '') && !recoveryNeeded;
  const isServerProperties = (viewerEntry?.path === 'server.properties') || (selected?.path === 'server.properties') || (document?.path === 'server.properties');
  const dirty = !!document && value !== editorText(document);
  const canEdit = !isServerProperties && !!document?.editable && !document.truncated && !mixedNewlines(document) && writable;
  const effectiveBusy = busy || transferBusy;
  const snapshot = useRef({ dirty, operation: false, transferBusy: false, canEdit });
  snapshot.current = { dirty, operation: !!operation || !!transferRequest, transferBusy, canEdit };
  const nbtGuard = useRef<LeaveGuard | null>(null);
  const registerNbtGuard = useCallback((handler: LeaveGuard | null) => { nbtGuard.current = handler; }, []);
  const guard = useCallback<LeaveGuard>((next) => {
    if (submitting.current || snapshot.current.transferBusy) return false;
    if (nbtGuard.current) return nbtGuard.current(next);
    if (snapshot.current.dirty) setPendingLeave(() => next);
    else if (snapshot.current.operation) {
      setOperationError('请先完成或取消当前操作');
      return false;
    } else next();
    return true;
  }, []);
  useEffect(() => { onGuard(guard); return () => onGuard(null); }, [guard, onGuard]);
  useEffect(() => {
    alive.current = true;
    const beforeUnload = (event: BeforeUnloadEvent) => { if (snapshot.current.dirty || submitting.current || snapshot.current.transferBusy) { event.preventDefault(); event.returnValue = ''; } };
    const preventFileNavigation = (event: DragEvent) => {
      if (event.dataTransfer?.types.includes('Files') && !(event.target instanceof HTMLInputElement && event.target.type === 'file')) {
        event.preventDefault();
      }
    };
    window.addEventListener('dragover', preventFileNavigation);
    window.addEventListener('drop', preventFileNavigation);
    window.addEventListener('beforeunload', beforeUnload);
    return () => { alive.current = false; window.removeEventListener('beforeunload', beforeUnload); window.removeEventListener('dragover', preventFileNavigation); window.removeEventListener('drop', preventFileNavigation); [listRequest, textRequest, searchRequest, metadataRequest].forEach(request => { request.current.controller?.abort(); request.current.sequence++; }); };
  }, []);

  const clearEditor = () => {
    metadataRequest.current.controller?.abort();
    metadataRequest.current.sequence++;
    textRequest.current.controller?.abort();
    textRequest.current.sequence++;
    setPendingModeConfirm(null);
    setOpenTarget('');
    setEditorSearchOpen(false);
    setViewerEntry(null);
    setViewerMode('info');
    setSelected(null);
    setDocument(null);
    setValue('');
    setEditing(false);
    setReading(false);
    setConflict(false);
    setPreviewReason('');
    setImageFit(true);
    setImageDimensions('');
  };
  const cancelSearch = () => { searchRequest.current.controller?.abort(); searchRequest.current.sequence++; setSearching(false); setResults(null); };
  const loadDirectory = useCallback(async () => {
    const state = listRequest.current; state.controller?.abort(); const controller = new AbortController(); state.controller = controller; const sequence = ++state.sequence;
    setListing(true); setError('');
    try {
      const result = await filesRequest<Directory>(base, `?${new URLSearchParams({ path })}`, 'GET', undefined, controller.signal);
      if (controller.signal.aborted || sequence !== state.sequence) return;
      directoryRef.current = result; setDirectory(result);
      setSelected(previous => previous && parentPath(previous.path) === result.path ? result.entries.find(entry => entry.path === previous.path) || previous : previous);
    } catch (error) { if (!controller.signal.aborted && sequence === state.sequence) { setDirectory(null); setError(failureMessage(error)); } }
    finally { if (!controller.signal.aborted && sequence === state.sequence) setListing(false); }
  }, [base, path]);
  useEffect(() => { setDirectory(null); void loadDirectory(); return () => { listRequest.current.controller?.abort(); listRequest.current.sequence++; }; }, [loadDirectory]);
  const navigate = (next: string) => {
    if (submitting.current || snapshot.current.operation) return;
    cancelSearch(); setTreeRevealOverride(''); setPath(next); setSidebarTab('explorer'); setMobileView('sidebar');
  };
  const openSearchDirectory = (targetPath: string) => guard(() => {
    clearEditor();
    setTreeRevealOverride('');
    navigate(targetPath);
  });

  const openFile = (entryOrPath: FileEntry | string, hitLine = 1, targetMode?: ViewerMode, regionSlot?: number) => guard(() => {
    setNbtResumeSlot(regionSlot);
    setTreeRevealOverride('');
    setMobileView('editor');
    const requestedPath = typeof entryOrPath === 'string' ? entryOrPath : entryOrPath.path;
    const state = textRequest.current; state.controller?.abort(); const controller = new AbortController(); state.controller = controller; const sequence = ++state.sequence;
    setPendingModeConfirm(null);
    setOpenTarget(requestedPath);
    setViewerSequence(seq => seq + 1);
    setEditorSearchOpen(false);
    setDocument(null);
    setPreviewReason('');
    setViewerEntry(null);
    setSelected(typeof entryOrPath === 'string' ? null : entryOrPath);
    setValue('');
    setEditing(false);
    setImageFit(true);
    setImageDimensions('');
    setReading(true);
    setError('');
    setNotice('');
    setConflict(false);
    setLine(hitLine);
    void (async () => {
      try {
        const parent = await filesRequest<Directory>(base, `?${new URLSearchParams({ path: parentPath(requestedPath) })}`, 'GET', undefined, controller.signal);
        const entry = parent.entries.find(item => item.path === requestedPath);
        if (!entry) throw new FileFailure(404);
        if (controller.signal.aborted || sequence !== state.sequence) return;
        if (isDirectory(entry) && entry.capabilities.browse) { setSelected(entry); setReading(false); navigate(entry.path); return; }
        setSelected(entry);
        setSelectedEntries([entry]);
        setViewerEntry(entry);
        const defaultMode: ViewerMode = entry.default_viewer || 'info';
        const effectiveMode: ViewerMode = targetMode || defaultMode;
        setViewerMode(effectiveMode);

        if (effectiveMode === 'info') {
          setReading(false);
          return;
        }

        if (effectiveMode === 'image') {
          const option = entry.viewers?.find(v => v.id === 'image');
          if (option && !option.available) {
            setPreviewReason(option.reason || '图片格式、尺寸或路径不支持预览，可查看文件信息。');
          } else if (!entry.capabilities.preview_image && !option?.available) {
            setPreviewReason('图片超过预览限制，可查看文件信息。');
          }
          setReading(false);
          return;
        }

        if (effectiveMode === 'nbt') {
          const option = entry.viewers?.find(v => v.id === 'nbt');
          if (option && !option.available) {
            setPreviewReason(option.reason || '该文件不支持 NBT 预览。');
          }
          setReading(false);
          return;
        }

        if (effectiveMode === 'text') {
          const option = entry.viewers?.find(v => v.id === 'text');
          if (option && !option.available) {
            setPreviewReason(option.reason || '文件超过文本预览限制，可查看文件信息。');
            setReading(false);
            return;
          }
          if (!entry.capabilities.read && !option?.available) {
            setPreviewReason('此文件不提供文本预览。');
            setReading(false);
            return;
          }
          const result = await filesRequest<TextDocument>(base, `/text?${new URLSearchParams({ path: entry.path, expected_revision: entry.revision })}`, 'GET', undefined, controller.signal);
          if (controller.signal.aborted || sequence !== state.sequence) return;
          setDocument(result);
          setValue(editorText(result));
        }
      } catch (error) {
        if (!controller.signal.aborted && sequence === state.sequence) {
          const msg = error instanceof FileFailure
            ? error.status === 413
              ? '文件超过文本预览限制（1 MiB / 50000 行 / 单行 16 KiB），请下载后使用专用工具。'
              : error.status === 415
              ? error.message || '不支持此文件类型或编码（如二进制、非标准 UTF-8）。'
              : error.status === 409
              ? '文件版本已变化，请使用右上角重新读取。'
              : error.message || '读取文件失败。'
            : '网络中断或请求失败，请重新选择文件重试。';
          setPreviewReason(msg);
          setError(msg);
        }
      }
      finally { if (!controller.signal.aborted && sequence === state.sequence) setReading(false); }
    })();
  });

  const handleSelectMode = (targetMode: ViewerMode) => {
    const entry = viewerEntry || selected;
    if (!entry) return;
    if (targetMode === viewerMode) return;
    const defaultMode: ViewerMode = entry.default_viewer || 'info';
    if (targetMode !== defaultMode) {
      setPendingModeConfirm({ path: entry.path, revision: entry.revision, mode: targetMode });
    } else {
      openFile(entry, 1, targetMode);
    }
  };

  const handleResetDefault = () => {
    const entry = viewerEntry || selected;
    if (!entry) return;
    openFile(entry, 1);
  };

  const refreshSelectedMetadata = async (target: string) => {
    setTreeRevision(value => value + 1);
    const state = metadataRequest.current; state.controller?.abort();
    const controller = new AbortController(); state.controller = controller; const sequence = ++state.sequence;
    // Never substitute the text hash revision for list/metadata revisions.
    setSelected(previous => previous?.path === target ? { ...previous, capabilities: { ...previous.capabilities, delete: false, move: false } } : previous);
    try {
      const parent = await filesRequest<Directory>(base, `?${new URLSearchParams({ path: parentPath(target) })}`, 'GET', undefined, controller.signal);
      if (!alive.current || controller.signal.aborted || sequence !== state.sequence) return;
      const entry = parent.entries.find(item => item.path === target);
      if (!entry) throw new FileFailure(404);
      if (selectedRef.current?.path === target) selectedRef.current = entry;
      setSelected(previous => previous?.path === target ? entry : previous);
      if (parent.path === path) { directoryRef.current = parent; setDirectory(parent); }
    } catch { if (alive.current && !controller.signal.aborted) setNotice('文本已核对保存；文件元信息刷新失败，请重新读取后再移动或删除'); }
  };

  const save = async (): Promise<boolean> => {
    if (submitting.current || !document || !dirty || !canEdit || !editing || conflict || isServerProperties) return !dirty;
    submitting.current = true; setBusy(true); setError(''); setNotice('');
    listRequest.current.controller?.abort(); listRequest.current.sequence++;
    const content = originalText(document, value);
    try {
      const result = await filesRequest<MutationOutcome>(base, '/text', 'PUT', { path: document.path, expected_revision: document.revision, content });
      if (!alive.current) return false;
      if (result.audit_pending) setAuditWarning('内容已提交 · 操作日志待核对');
      if (result.requires_review || !result.revision) { setDurabilityWarning(outcomeWarning(result)); setError(outcomeWarning(result)); setConflict(true); return false; }
      setDocument({ ...document, content, revision: result.revision }); setNotice('已保存 · 下次启动生效'); setConflict(false);
      await refreshSelectedMetadata(document.path); return true;
    } catch (error) { if (alive.current) { setError(failureMessage(error)); if (!(error instanceof FileFailure) || error.status === 409) setConflict(true); } return false; }
    finally { submitting.current = false; if (alive.current) setBusy(false); }
  };

  // A lost save response is not a licence to resend. Read and compare without
  // replacing the local draft; only identical bytes can adopt the server revision.
  const verifyServer = async () => {
    if (!document || submitting.current) return;
    submitting.current = true; setBusy(true); setError('');
    const state = textRequest.current; state.controller?.abort();
    const controller = new AbortController(); state.controller = controller; const sequence = ++state.sequence;
    try {
      const current = await filesRequest<TextDocument>(base, `/text?${new URLSearchParams({ path: document.path })}`, 'GET', undefined, controller.signal);
      if (!alive.current || controller.signal.aborted || sequence !== state.sequence) return;
      if (current.content === originalText(document, value)) {
        setDocument(current); setConflict(false); setNotice('已核对：服务器内容与当前编辑一致'); await refreshSelectedMetadata(current.path);
      } else { setServerCopy(current); }
    } catch (error) { if (alive.current && !controller.signal.aborted) setError(failureMessage(error)); }
    finally { submitting.current = false; if (alive.current) setBusy(false); }
  };

  const hasSearchInput = !!query.trim() || !!include.trim();
  const search = async () => {
    const payload = buildSearchPayload(query, include, includeLogs);
    if (!payload || submitting.current) return;
    setSidebarTab('search');
    const state = searchRequest.current; state.controller?.abort(); const controller = new AbortController(); state.controller = controller; const sequence = ++state.sequence;
    setSearching(true); setResults(null); setError('');
    try {
      const result = await filesRequest<SearchResults>(base, '/search', 'POST', payload, controller.signal);
      if (!controller.signal.aborted && sequence === state.sequence) setResults(result);
    } catch (error) { if (!controller.signal.aborted && sequence === state.sequence) setError(failureMessage(error)); }
    finally { if (!controller.signal.aborted && sequence === state.sequence) setSearching(false); }
  };

  const beginOperation = (
    kind: Operation['kind'],
    entry?: FileEntry,
    targetDirPath?: string,
    targetDirNode?: Directory,
  ) => guard(() => {
    if (submitting.current || transferBusy || listing) return;
    if (!writable) {
      return;
    }
    const source = entry && selectedRef.current?.path === entry.path ? selectedRef.current : entry;
    if (source && (source.path === 'server.properties' || source.readonly_reason)) {
      setNotice(source.readonly_reason || '此项受保护，仅供只读查看；修改请前往对应专用管理页面');
      return;
    }
    if (source) {
      if (kind === 'delete' && !source.capabilities.delete) {
        setNotice(entryReadOnlyReason(source, writable) || '此项当前不可删除');
        return;
      }
      if ((kind === 'move' || kind === 'rename') && !source.capabilities.move) {
        setNotice(entryReadOnlyReason(source, writable) || '此项当前不可移动或重命名');
        return;
      }
    }

    const resolvedParentPath =
      kind === 'file' || kind === 'directory' || kind === 'upload'
        ? (targetDirPath ?? path)
        : parentPath(source?.path || '');

    const openWithParent = (parentDir: Directory) => {
      if ((kind === 'file' || kind === 'directory' || kind === 'upload') && !parentDir.capabilities.create) {
        setNotice(parentDir.reason ? reasonLabel(parentDir.reason) : '目标目录当前不可创建或上传');
        return;
      }
      setOperationOutcome(null);
      setVerifiedNavigation(null);
      setOperation({ kind, entry: source, parent: parentDir });
      setInput(kind === 'rename' ? source?.name || '' : kind === 'move' ? source?.path || '' : '');
      setConfirmed(false);
      setOperationError('');
      setOperationConflict(false);
      setUpload(null);
      setProgress(0);
      setPicker(false);
    };

    if (targetDirNode && targetDirNode.path === resolvedParentPath) {
      openWithParent(targetDirNode);
      return;
    }
    if (directoryRef.current && directoryRef.current.path === resolvedParentPath) {
      openWithParent(directoryRef.current);
      return;
    }

    submitting.current = true;
    setBusy(true);
    setError('');
    void (async () => {
      try {
        const parentDir = await filesRequest<Directory>(
          base,
          `?${new URLSearchParams({ path: resolvedParentPath })}`,
        );
        if (!alive.current) return;
        openWithParent(parentDir);
      } catch (err) {
        if (alive.current) setError(failureMessage(err));
      } finally {
        submitting.current = false;
        if (alive.current) setBusy(false);
      }
    })();
  });

  const handleCopy = (entries: FileEntry[]) => {
    setClipboard({ mode: 'copy', entries });
  };

  const handleCut = (entries: FileEntry[]) => {
    setClipboard({ mode: 'move', entries });
  };

  const handlePaste = (targetDirPath: string, mode: 'copy' | 'move', targetDirNode?: Directory) => {
    if (submitting.current || transferBusy) return;
    if (!clipboard || !clipboard.entries.length) {
      setErrorDialog({ title: '操作限制', message: '剪贴板为空，请先复制或剪切文件' });
      return;
    }
    if (!writable) {
      setErrorDialog({ title: '只读限制', message: '实例运行中或状态未就绪，仅可浏览、下载与复制，不可粘贴' });
      return;
    }
    if (targetDirNode && !targetDirNode.capabilities.create) {
      setErrorDialog({ title: '只读限制', message: targetDirNode.reason ? reasonLabel(targetDirNode.reason) : '目标目录不可写入' });
      return;
    }
    for (const source of clipboard.entries) {
      if (parentPath(source.path) === targetDirPath) {
        if (mode === 'move') {
          setErrorDialog({ title: '原地操作限制', message: `「${source.name}」已在目标目录中，不可原地剪切` });
          return;
        }
        if (mode === 'copy') {
          setErrorDialog({ title: '原地操作限制', message: `「${source.name}」已在目标目录中，不可原地复制` });
          return;
        }
      }
    }
    const openTransfer = () => {
      setTransferRequest({
        mode,
        sources: clipboard.entries,
        targetDirectoryPath: targetDirPath,
      });
    };
    const isDestinationSubtree = (candidatePath: string) =>
      targetDirPath === '' ? !candidatePath.includes('/') : pathAffectedByChange(candidatePath, targetDirPath);
    if (
      dirty &&
      document &&
      ((mode === 'move' && clipboard.entries.some(source => pathAffectedByChange(document.path, source.path))) ||
        isDestinationSubtree(document.path))
    ) {
      guard(openTransfer);
      return;
    }
    openTransfer();
  };

  const treeActions: FileTreeActionCallbacks = {
    onOpenFile: entry => openFile(entry),
    onCreateFile: (targetDirPath, targetDirNode) => beginOperation('file', undefined, targetDirPath, targetDirNode),
    onCreateDirectory: (targetDirPath, targetDirNode) => beginOperation('directory', undefined, targetDirPath, targetDirNode),
    onUpload: (targetDirPath, targetDirNode) => beginOperation('upload', undefined, targetDirPath, targetDirNode),
    onRename: entry => beginOperation('rename', entry),
    onDelete: entry => beginOperation('delete', entry),
    onCopy: handleCopy,
    onCut: handleCut,
    onPaste: handlePaste,
    onCancelClipboard: () => {
      setClipboard(null);
    },
    onReadOnlyFeedback: message => {
      setNotice(message);
    },
    onErrorDialog: (title, message) => {
      setErrorDialog({ title, message });
    },
  };

  useEffect(() => {
    if (!picker) return;
    const controller = new AbortController(); const sequence = ++pickerSequence.current; setPickerDirectory(null); setPickerError('');
    filesRequest<Directory>(base, `?${new URLSearchParams({ path: pickerPath })}`, 'GET', undefined, controller.signal).then(result => { if (!controller.signal.aborted && sequence === pickerSequence.current) setPickerDirectory(result); }).catch(error => { if (!controller.signal.aborted && sequence === pickerSequence.current) setPickerError(failureMessage(error)); });
    return () => controller.abort();
  }, [base, picker, pickerPath]);

  const refreshOperation = async () => {
    if (!operation || submitting.current) return;
    submitting.current = true; setBusy(true); setOperationError('');
    const state = metadataRequest.current; state.controller?.abort();
    const controller = new AbortController(); state.controller = controller; const sequence = ++state.sequence;
    try {
      if (operationOutcome) {
        const sourcePath = operation.entry?.path;
        const sourceParentPath = sourcePath ? parentPath(sourcePath) : operation.parent.path;
        const parent = await filesRequest<Directory>(base, `?${new URLSearchParams({ path: sourceParentPath })}`, 'GET', undefined, controller.signal);
        const source = sourcePath ? parent.entries.find(item => item.path === sourcePath) : undefined;
        let target: FileEntry | undefined;
        let targetIncomplete = false;
        if (operation.kind !== 'delete') {
          const destinationParent = parentPath(operationOutcome.destination) === parent.path ? parent : await filesRequest<Directory>(base, `?${new URLSearchParams({ path: parentPath(operationOutcome.destination) })}`, 'GET', undefined, controller.signal);
          target = destinationParent.entries.find(item => item.path === operationOutcome.destination);
          targetIncomplete = destinationParent.incomplete;
        }
        if (!alive.current || controller.signal.aborted || sequence !== state.sequence) return;
        const sourceState = source ? '源路径仍存在' : parent.incomplete ? '源目录不完整，无法确认' : '源路径已不存在';
        const targetState = target ? '目标路径存在，请检查内容' : targetIncomplete ? '目标目录不完整，无法确认' : '目标路径未找到';
        setOperationError(`${operationOutcome.unknown ? UNKNOWN_MUTATION_WARNING : outcomeWarning(operationOutcome.outcome)}。已刷新核对：${operation.kind === 'delete' ? sourceState : sourcePath ? `${sourceState}；${targetState}` : targetState}。此窗口不再重复提交；确认后可关闭并从最新目录重新发起操作。`);
        setConfirmed(false); setOperationConflict(true);
        if (parent.path === path) { directoryRef.current = parent; setDirectory(parent); }
        if (sourcePath && !source && !parent.incomplete) {
          if (operation.kind === 'delete' && pathAffectedByChange(path, sourcePath)) setVerifiedNavigation(parent.path);
          else if (sourcePath === path) setVerifiedNavigation(target && isDirectory(target) ? target.path : parent.path);
        }
        return;
      }
      const parent = await filesRequest<Directory>(base, `?${new URLSearchParams({ path: operation.parent.path })}`, 'GET', undefined, controller.signal);
      let entry = operation.entry;
      if (entry) {
        const sourceParent = parent.path === parentPath(entry.path) ? parent : await filesRequest<Directory>(base, `?${new URLSearchParams({ path: parentPath(entry.path) })}`, 'GET', undefined, controller.signal);
        entry = sourceParent.entries.find(item => item.path === operation.entry!.path);
        if (!entry) throw new FileFailure(404);
      }
      if (!alive.current || controller.signal.aborted || sequence !== state.sequence) return;
      setOperation({ ...operation, parent, entry }); setConfirmed(false); setOperationConflict(false);
      setOperationError('版本已刷新；请重新核对路径、文件和确认项后提交。不会自动重试或覆盖。');
    } catch (error) { if (alive.current && !controller.signal.aborted) setOperationError(failureMessage(error)); }
    finally { submitting.current = false; if (alive.current) setBusy(false); }
  };

  const submitOperation = async () => {
    if (submitting.current || !operation || !writable || operationConflict || operationOutcome) return;
    const { kind, entry, parent } = operation;
    const destination = kind === 'move' ? input : kind === 'rename' ? joinPath(parentPath(entry!.path), input) : joinPath(parent.path, kind === 'upload' ? upload?.name || '' : input);
    if (destination === 'server.properties' || entry?.path === 'server.properties') {
      setOperationError('根目录 server.properties 为受保护核心配置文件，仅供只读查看；修改请前往「服务配置」页面');
      return;
    }
    if (kind !== 'delete' && (!validPath(destination) || (kind !== 'move' && kind !== 'upload' && input.includes('/')))) { setOperationError('请输入有效的实例内相对路径，不可使用 / 开头、.. 或反斜杠'); return; }
    if (kind === 'delete' && (!entry || !entry.capabilities.delete)) { setOperationError('当前项不可删除'); return; }
    if (kind === 'rename' && (!input.trim() || destination === entry?.path)) { setOperationError('目标不可与原路径相同'); return; }
    if (kind === 'move' && (!input.trim() || destination === entry?.path)) { setOperationError('目标路径不可与原路径相同'); return; }
    if (kind === 'upload' && (!upload || upload.size > 64 * 1024 * 1024)) { setOperationError('请选择一个不超过 64 MiB 的文件'); return; }
    submitting.current = true; setBusy(true); setOperationError(''); setProgress(0);

    let mutationDispatched = false;
    try {
      let result: MutationOutcome;
      if (kind === 'upload') {
        mutationDispatched = true;
        result = await uploadFile(base, destination, parent.revision, upload!, percent => { if (alive.current) setProgress(percent); });
      } else if (kind === 'file' || kind === 'directory') {
        mutationDispatched = true;
        result = await filesRequest<MutationOutcome>(base, '/create', 'POST', { path: destination, kind, expected_revision: parent.revision });
      } else if (kind === 'delete') {
        mutationDispatched = true;
        result = await filesRequest<MutationOutcome>(base, '/delete', 'POST', { path: entry!.path, expected_revision: entry!.revision, confirmed: true });
      }
      else {
        const target = await filesRequest<Directory>(base, `?${new URLSearchParams({ path: parentPath(destination) })}`);
        if (!target.capabilities.create) throw new FileFailure(403);
        mutationDispatched = true;
        result = await filesRequest<MutationOutcome>(base, '/move', 'POST', { path: entry!.path, destination, expected_revision: entry!.revision, destination_revision: target.revision, confirmed: true });
      }
      if (!alive.current) return;
      if (result.audit_pending) setAuditWarning('操作已提交 · 操作日志待核对');
      if (result.requires_review) {
        setDurabilityWarning(outcomeWarning(result)); setOperationOutcome({ outcome: result, destination }); setOperationConflict(true); setConfirmed(false);
        setOperationError(outcomeWarning(result)); return;
      }
      setOperation(null); setError(''); cancelSearch();
      if (entry) {
        if (
          pathAffectedByChange(selected?.path, entry.path) ||
          pathAffectedByChange(viewerEntry?.path, entry.path) ||
          pathAffectedByChange(openTarget, entry.path)
        ) {
          clearEditor();
        }
        setSelectedEntries(prev => (prev ? prev.filter(item => !pathAffectedByChange(item.path, entry.path)) : null));
        setClipboard(prev => {
          if (!prev) return null;
          const remaining = prev.entries.filter(item => !pathAffectedByChange(item.path, entry.path));
          return remaining.length ? { ...prev, entries: remaining } : null;
        });
      }
      if (kind === 'file' || kind === 'directory' || kind === 'upload') {
        setTreeRevealOverride(parent.path);
      } else if (kind === 'rename' || kind === 'move') {
        setTreeRevealOverride(parentPath(destination));
      }
      setTreeRevision(value => value + 1);
      if (entry && isDirectory(entry) && pathAffectedByChange(path, entry.path)) {
        clearEditor();
        if (kind === 'delete') {
          setPath(parentPath(entry.path));
        } else {
          setPath(remapPathAfterRename(path, entry.path, destination) ?? parentPath(destination));
        }
      } else {
        void loadDirectory();
      }
    } catch (error) {
      if (alive.current) {
        const uncertainResponse = !(error instanceof FileFailure) || error.status >= 500 || error.status === 408 || error.status === 0;
        if (mutationDispatched && uncertainResponse) {
          setOperationOutcome({ destination, unknown: true, outcome: { revision: null, committed: false, requires_review: true, audit_pending: false } });
          setOperationConflict(true); setConfirmed(false);
          setOperationError(UNKNOWN_MUTATION_WARNING); setDurabilityWarning(UNKNOWN_MUTATION_WARNING);
        } else {
          const isNaming = kind === 'file' || kind === 'directory' || kind === 'rename';
          if (isNaming) {
            setErrorDialog({
              title: '操作失败',
              message: failureMessage(error),
            });
            setOperationError(failureMessage(error));
          } else {
            setOperation(null);
            setErrorDialog({
              title: '操作失败',
              message: failureMessage(error),
            });
            setError(failureMessage(error));
          }
        }
      }
    }
    finally { submitting.current = false; if (alive.current) setBusy(false); }
  };

  const download = () => {
    const target = viewerEntry || selected;
    if (!target?.capabilities.download || submitting.current) return;
    const anchor = window.document.createElement('a');
    anchor.href = `${base}/download?${new URLSearchParams({ path: target.path })}`;
    anchor.target = '_blank'; anchor.rel = 'noopener noreferrer';
    window.document.body.appendChild(anchor); anchor.click(); anchor.remove();
  };

  const rowCount = sidebarTab === 'search' ? results?.hits.length || 0 : 0;
  const lastPage = Math.max(0, Math.ceil(rowCount / 100) - 1);
  const visiblePage = Math.min(page, lastPage);
  const pickerEntries = pickerDirectory?.entries.filter(entry => isDirectory(entry) && entry.capabilities.browse) || [];
  const lastPickerPage = Math.max(0, Math.ceil(pickerEntries.length / 100) - 1);
  const visiblePickerPage = Math.min(pickerPage, lastPickerPage);
  const operationAllowed =
    !!operation &&
    writable &&
    (operation.kind === 'delete'
      ? !!operation.entry?.capabilities.delete
      : operation.kind === 'rename'
      ? !!operation.entry?.capabilities.move && !!input.trim() && input.trim() !== operation.entry?.name
      : operation.kind === 'move'
      ? !!operation.entry?.capabilities.move && !!input.trim() && input.trim() !== operation.entry?.path
      : !!operation.parent.capabilities.create && (operation.kind === 'upload' ? !!upload && upload.size <= 64 * 1024 * 1024 : !!input.trim()));
  const closeOperation = () => { if (!submitting.current) { setOperation(null); setPicker(false); if (verifiedNavigation !== null) { clearEditor(); setPath(verifiedNavigation); } else if (operationOutcome) { cancelSearch(); void loadDirectory(); } if (operationOutcome) setTreeRevision(value => value + 1); setOperationOutcome(null); setVerifiedNavigation(null); } };
  const dismissEditor = () => guard(() => { clearEditor(); setMobileView('sidebar'); });

  const imageSequence = textRequest.current.sequence;
  const activeEntry = viewerEntry || selected;
  const ui = (
    <div className="instance-files" onKeyDown={event => { if (!event.defaultPrevented && document && (event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'f') { event.preventDefault(); setEditorSearchOpen(true); event.currentTarget.querySelector<HTMLInputElement>('.file-editor-find-input')?.focus(); } }}>


      {/* Workspace Grid */}
      <div {...workspaceProps}>
        {/* Left Column: File Browser */}
        <section id={sidebarId} className={`file-browser file-sidebar ${mobileView === 'editor' ? 'mobile-hidden' : ''}`} aria-label="目录和文件列表">
          <div className="file-sidebar-tabs" aria-label="侧栏视图">
            <button type="button" aria-pressed={sidebarTab === 'explorer'} className={`file-sidebar-tab ${sidebarTab === 'explorer' ? 'is-active' : ''}`} onClick={() => { cancelSearch(); setSidebarTab('explorer'); setPage(0); }}><Folder size={13} />文件浏览</button>
            {(selected || document) && <button type="button" className="file-sidebar-tab file-mobile-back" onClick={() => setMobileView('editor')} aria-label="返回已打开的文件">编辑器{dirty ? ' ●' : ''}</button>}
            <button type="button" aria-pressed={sidebarTab === 'search'} className={`file-sidebar-tab ${sidebarTab === 'search' ? 'is-active' : ''}`} onClick={() => { setSidebarTab('search'); setPage(0); }}><Search size={13} />搜索</button>
            <PatchToolbar key={instanceId} instanceId={instanceId} writable={serverState === 'STOPPED' && !recoveryNeeded && !effectiveBusy} onFinished={() => { setTreeRevision(v => v + 1); void loadDirectory(); }} />
          </div>

          {sidebarTab === 'search' && <>
      {/* Recursive Search Panel */}
      <div className="file-search-panel">
        <div className="file-search-bar">
          <div className="file-search-input-group">
            <Search size={13} className="file-search-icon" />
            <input
              aria-label="搜索文件内容"
              className="file-search-input font-mono-code"
              placeholder="搜索文件内容或路径… [回车]"
              value={query}
              onChange={event => {
                cancelSearch();
                setQuery(event.target.value);
              }}
              onKeyDown={event => {
                if (event.key === 'Enter') void search();
              }}
            />
            {query && (
              <button
                type="button"
                className="file-search-clear-btn"
                onClick={() => {
                  setQuery('');
                  cancelSearch();
                }}
                aria-label="清除搜索输入"
                title="清除"
              >
                <X size={12} />
              </button>
            )}
          </div>

          <div className="file-search-options">
            <button
              type="button"
              className={`file-button mc-btn mc-btn-gray file-search-include-toggle ${include.trim() ? 'has-value' : ''}`}
              aria-expanded={includeOpen}
              onClick={() => setIncludeOpen(open => !open)}
            >
              {includeOpen ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
              <span>路径筛选 (include)</span>
              {include.trim() && <span className="file-search-include-dot" aria-label="已设置路径筛选">●</span>}
            </button>

            <label className="file-search-checkbox font-mono-code" title="勾选包含 logs/ 与 crash-reports/ 目录的文本内容">
              <input
                type="checkbox"
                checked={includeLogs}
                onChange={event => {
                  cancelSearch();
                  setIncludeLogs(event.target.checked);
                }}
              />
              <span>含日志</span>
            </label>

            <button
              type="button"
              className="file-button mc-btn mc-btn-cyan file-search-submit"
              disabled={!hasSearchInput || busy || searching}
              title={searching ? '正在检索文件' : busy ? '当前有操作进行中' : !hasSearchInput ? '请输入搜索关键词或路径筛选条件' : '开始搜索'}
              onClick={() => void search()}
            >
              <Search size={12} />
              <span>{searching ? '检索中…' : '搜索'}</span>
            </button>

            {(searching || results) && (
              <button
                type="button"
                className="file-button mc-btn mc-btn-gray file-search-cancel"
                onClick={() => { cancelSearch(); setSidebarTab('explorer'); setPage(0); }}
              >
                <span>{searching ? '取消搜索' : '返回目录'}</span>
              </button>
            )}
          </div>

          {includeOpen && (
            <div className="file-search-include-box">
              <div className="file-search-input-group">
                <input
                  aria-label="路径筛选 include"
                  className="file-search-input font-mono-code"
                  placeholder="如 config/**/*.toml, *.json（逗号分隔）"
                  value={include}
                  onChange={event => {
                    cancelSearch();
                    setInclude(event.target.value);
                  }}
                  onKeyDown={event => {
                    if (event.key === 'Enter') void search();
                  }}
                />
                {include && (
                  <button
                    type="button"
                    className="file-search-clear-btn"
                    onClick={() => {
                      setInclude('');
                      cancelSearch();
                    }}
                    aria-label="清除 include 筛选"
                    title="清除"
                  >
                    <X size={12} />
                  </button>
                )}
              </div>
              <p className="file-search-include-hint font-mono-code">
                {query.trim()
                  ? '非空关键词：按文本内容检索，并用 include 限定路径。'
                  : '关键词留空：按 include 检索匹配的实例文件与目录。'}
              </p>
            </div>
          )}
        </div>

        {searching && (
          <div className="file-search-status is-searching" role="status">
            <div className="flex items-center gap-2">
              <RefreshCw size={12} className="spin" />
              <span className="font-mono-code">正在检索文件…</span>
            </div>
          </div>
        )}

        {results && !searching && (
          <div
            className={`file-search-status ${results.partial ? 'is-partial' : 'is-complete'}`}
            role="status"
          >
            <span className="file-search-status-text font-mono-code">
              搜索结果：已扫描 <strong>{results.scanned}</strong> 项，命中 <strong>{results.hits.length}</strong> 条
              {results.partial && (
                <span className="partial-badge font-pixel"> · 达到上限，结果已截断</span>
              )}
            </span>
            <button
              type="button"
              className="file-search-exit-link font-pixel"
              onClick={() => { cancelSearch(); setSidebarTab('explorer'); setPage(0); }}
            >
              [返回目录]
            </button>
          </div>
        )}
      </div>
          </>}

          <div className="file-tree-pane" style={{ display: sidebarTab === 'explorer' ? 'flex' : 'none' }}>
            <FileTree
              base={base}
              selectedPaths={selectedEntries !== null ? selectedEntries.map(item => item.path) : selected?.path ? [selected.path] : []}
              selectedEntries={selectedEntries !== null ? selectedEntries : selected ? [selected] : []}
              onSelectionChange={entries => {
                setSelectedEntries(entries);
              }}
              revealPath={treeRevealOverride || (selected ? (isDirectory(selected) ? selected.path : parentPath(selected.path)) : path)}
              currentPath={path}
              writable={writable}
              busy={effectiveBusy}
              refreshKey={`${treeRevision}:${writable}`}
              clipboard={clipboard}
              onDirectory={next => { if (!submitting.current && !snapshot.current.operation) { setTreeRevealOverride(''); setPath(next); } }}
              onRefresh={() => { setTreeRevision(value => value + 1); void loadDirectory(); }}
              actions={treeActions}
            />
          </div>
          {sidebarTab === 'search' && <div className="file-entries mc-scrollbar" aria-busy={searching}>
            {!results && !searching && <p className="file-hint">输入关键词按内容搜索，或展开 include 筛选路径检索文件与目录。内容搜索不包含受保护配置。</p>}
            {searching && <p className="file-hint">搜索中…</p>}
            {results?.hits.slice(visiblePage * 100, (visiblePage + 1) * 100).map((hit, index) => (
              <SearchHitRow
                key={`${hit.kind || 'file'}:${hit.path}:${hit.line ?? 0}:${index}`}
                path={hit.path}
                kind={hit.kind}
                line={hit.line}
                snippet={hit.snippet}
                isSelected={selected?.path === hit.path}
                disabled={busy}
                onClick={() => {
                  const action = resolveSearchHitAction(hit);
                  if (action.type === 'directory') openSearchDirectory(action.path);
                  else openFile(action.path, action.line, action.targetMode);
                }}
              />
            ))}
            {results && !results.hits.length && <p className="file-hint">{results.partial ? '当前已扫描范围没有匹配项' : '没有搜索匹配项'}</p>}
          </div>}

          {/* Pagination Toolbar */}
          {rowCount > 0 && (
            <div className="file-pagination">
              <span className="file-pagination-info font-mono-code">
                已{results ? '返回' : '加载'} {rowCount} 项 · 第 {visiblePage * 100 + 1}–{Math.min((visiblePage + 1) * 100, rowCount)} 条
              </span>
              <div className="file-pagination-actions">
                <button
                  type="button"
                  className="file-button mc-btn mc-btn-gray"
                  disabled={visiblePage === 0 || busy}
                  onClick={() => setPage(visiblePage - 1)}
                >
                  上一页
                </button>
                <span className="file-pagination-page font-pixel">
                  {visiblePage + 1}/{lastPage + 1}
                </span>
                <button
                  type="button"
                  className="file-button mc-btn mc-btn-gray"
                  disabled={visiblePage === lastPage || busy}
                  onClick={() => setPage(visiblePage + 1)}
                >
                  下一页
                </button>
              </div>
            </div>
          )}

          {/* Empty Directory Actions */}
          {sidebarTab === 'explorer' && path &&
            directory?.path === path && !listing &&
            !directory.incomplete &&
            directory.entries.length === 0 &&
            writable &&
            (directory.capabilities.delete || directory.capabilities.move) && (
              <div className="file-empty-dir-actions file-toolbar">
                <span className="file-empty-dir-label font-mono-code">当前空目录：</span>
                {directory.capabilities.move && (
                  <button
                    type="button"
                    className="file-button mc-btn mc-btn-gray"
                    disabled={busy}
                    onClick={() =>
                      beginOperation('move', {
                        ...directory,
                        name: path.split('/').pop()!,
                        kind: 'directory',
                      })
                    }
                  >
                    移动 / 重命名
                  </button>
                )}
                {directory.capabilities.delete && (
                  <button
                    type="button"
                    className="file-button mc-btn mc-btn-red"
                    disabled={busy}
                    onClick={() =>
                      beginOperation('delete', {
                        ...directory,
                        name: path.split('/').pop()!,
                        kind: 'directory',
                      })
                    }
                  >
                    删除空目录
                  </button>
                )}
              </div>
            )}
        </section>

        {resizeHandle}
        {/* Right Column: Preview & Editor */}
        <section className={`file-preview ${mobileView === 'sidebar' ? 'mobile-hidden' : ''}`} aria-label="文件预览和编辑">
          <div className="file-toolbar file-preview-heading">
            <div className="file-preview-title">
              <button type="button" className="file-button mc-btn mc-btn-gray file-mobile-back" onClick={() => setMobileView('sidebar')} aria-label="返回文件列表"><ArrowLeft size={13} />列表</button>
              {activeEntry && (readOnlyEntry(activeEntry) || !writable) && <span className="file-tree-ro-tag">只读</span>}
              {activeEntry && dirty && <span className="file-warning-badge font-pixel">● 已修改</span>}
              <strong className="file-preview-path font-mono-code">
                {activeEntry?.path || openTarget || '文件预览'}
              </strong>
              {activeEntry?.readonly_reason && <span className="file-readonly-reason">{activeEntry.readonly_reason}</span>}
              {viewerMode === 'text' && document && !previewReason && !canEdit && !activeEntry?.readonly_reason && (
                <span className="file-readonly-reason">
                  {mixedNewlines(document)
                    ? '混合换行，仅可查看'
                    : document.truncated
                    ? '内容截断，仅可查看'
                    : !writable
                    ? '实例运行中，仅可查看'
                    : reasonLabel(document.reason)}
                </span>
              )}
            </div>
            {(activeEntry || openTarget) && (
              <div className="file-preview-actions">
                {viewerEntry && (
                  <OpenWith
                    entry={viewerEntry}
                    currentMode={viewerMode}
                    disabled={busy || reading}
                    onSelectMode={handleSelectMode}
                    onResetDefault={handleResetDefault}
                  />
                )}
                {viewerMode === 'text' && document && !previewReason && (
                  <>
                    {canEdit && !editing && (
                      <button
                        type="button"
                        className="file-button mc-btn mc-btn-green"
                        disabled={busy}
                        onClick={() => setEditing(true)}
                      >
                        编辑
                      </button>
                    )}
                    {editing && (
                      <>
                        <button
                          type="button"
                          className="file-button mc-btn mc-btn-gray"
                          disabled={!dirty || busy}
                          title={busy ? '正在处理中' : !dirty ? '文件未修改' : '比较当前改动'}
                          onClick={() => setCompare(true)}
                        >
                          比较改动
                        </button>
                        <button
                          type="button"
                          className="file-button mc-btn mc-btn-gray"
                          disabled={busy}
                          title={busy ? '正在处理中' : '退出编辑模式'}
                          onClick={() => guard(() => setEditing(false))}
                        >
                          放弃编辑
                        </button>
                        <button
                          type="button"
                          className="file-button mc-btn mc-btn-green"
                          disabled={!dirty || !canEdit || busy || conflict}
                          title={
                            busy
                              ? '正在保存中'
                              : conflict
                                ? '存在版本冲突，请先核对服务器内容'
                                : !canEdit
                                  ? '当前文件不可保存'
                                  : !dirty
                                    ? '文件未修改'
                                    : '保存文件修改'
                          }
                          onClick={() => void save()}
                        >
                          {busy ? '处理中…' : '保存'}
                        </button>
                      </>
                    )}
                  </>
                )}
                {viewerMode === 'image' && viewerEntry && !previewReason && (
                  <button
                    type="button"
                    className="file-button mc-btn mc-btn-gray"
                    disabled={busy || reading}
                    onClick={() => setImageFit(value => !value)}
                  >
                    {imageFit ? '原始尺寸' : '适应窗口'}
                  </button>
                )}
                {activeEntry?.capabilities.download && (
                  <button type="button" className="file-button mc-btn mc-btn-gray" disabled={busy} onClick={download}>
                    <Download size={12} />下载
                  </button>
                )}
                {document && viewerMode === 'text' && (
                  <button type="button" className="file-button mc-btn mc-btn-gray" aria-label="文件内查找" title="查找 (Ctrl/Cmd+F)" aria-expanded={editorSearchOpen} onClick={() => setEditorSearchOpen(open => !open)}>
                    <Search size={12} />
                  </button>
                )}
                <button type="button" className="file-button mc-btn mc-btn-gray" disabled={busy || reading} onClick={() => openFile(activeEntry || openTarget, 1, viewerMode)} title="重新读取文件">
                  <RefreshCw size={12} />重新读取
                </button>
                <button type="button" className="file-button mc-btn mc-btn-gray" disabled={busy} onClick={dismissEditor} aria-label="关闭文件" title="关闭预览">
                  ×
                </button>
              </div>
            )}
          </div>

          {reading ? (
            <p className="file-empty font-mono-code">读取文件中…</p>
          ) : viewerMode === 'image' && viewerEntry && !previewReason ? (
            <>
              <ImagePreview
                key={`${base}:${viewerEntry.path}:${viewerSequence}`}
                base={base}
                path={viewerEntry.path}
                revision={viewerEntry.revision}
                fit={imageFit}
                onDimensions={setImageDimensions}
                onFailure={reason => {
                  if (textRequest.current.sequence === imageSequence) {
                    setPreviewReason(reason);
                  }
                }}
              />
              <div className="file-editor-status font-mono-code">
                <span>图片预览 · {imageDimensions || '正在读取图片…'}</span>
                <span>{sizeLabel(viewerEntry.size)}</span>
              </div>
            </>
          ) : viewerMode === 'nbt' && viewerEntry && !previewReason ? (
            <NbtPreview
              key={`${base}:${viewerEntry.path}:${viewerSequence}`}
              base={base}
              path={viewerEntry.path}
              revision={viewerEntry.revision}
              onGuard={registerNbtGuard}
              editBase={serverState === 'STOPPED' && !recoveryNeeded && !effectiveBusy && !viewerEntry.readonly_reason &&
                viewerEntry.path.split('/')[0] !== 'world' ? base : undefined}
              onSaved={() => { setTreeRevision(v => v + 1); void loadDirectory(); }}
              initialSlot={nbtResumeSlot}
              onReload={slot => openFile(viewerEntry, 1, 'nbt', slot)}
              onFailure={reason => {
                if (textRequest.current.sequence === imageSequence) {
                  setPreviewReason(reason);
                }
              }}
            />
          ) : viewerMode === 'text' && document && !previewReason ? (
            <>

              {conflict && (
                <div className="file-conflict-panel">
                  <p className="file-warning font-mono-code">
                    版本冲突或提交结果待核对：编辑内容已保留。请复制需要保留的内容，或比较改动后重新读取；不提供强制覆盖。
                  </p>
                  <div>
                    <button
                      type="button"
                      className="file-button mc-btn mc-btn-gray"
                      disabled={busy}
                      onClick={() => void verifyServer()}
                    >
                      核对服务器内容
                    </button>
                  </div>
                </div>
              )}

              <TextEditor
                key={document.path}
                value={value}
                onChange={setValue}
                editable={editing && canEdit && !busy}
                line={line}
                onSave={() => void save()}
                searchOpen={editorSearchOpen}
                onOpenSearch={() => setEditorSearchOpen(true)}
                onCloseSearch={() => setEditorSearchOpen(false)}
                info={`${sizeLabel(viewerEntry?.size || selected?.size)} · ${document.encoding} · ${document.bom ? 'BOM' : '无 BOM'} · ${document.newline.toUpperCase()}`}
              />
            </>
          ) : (
            activeEntry ? (
              <div className="file-info mc-scrollbar">
                <h3>文件基本信息</h3>
                <dl>
                  <dt>名称</dt><dd>{activeEntry.name}</dd>
                  <dt>路径</dt><dd>{activeEntry.path}</dd>
                  <dt>类型</dt><dd>{isDirectory(activeEntry) ? '目录' : activeEntry.kind === 'restricted' ? '受保护项目' : '文件'}</dd>
                  <dt>大小</dt><dd>{activeEntry.kind === 'restricted' ? '—' : sizeLabel(activeEntry.size)}</dd>
                  <dt>修改时间</dt><dd>{formatMtime(activeEntry.mtime)}</dd>
                  <dt>访问</dt><dd>{(readOnlyEntry(activeEntry) || !writable) ? '只读' : '按当前文件权限操作'}</dd>
                </dl>
                <p>{previewReason || (activeEntry.reason ? reasonLabel(activeEntry.reason) : (viewerMode === 'info' ? '当前以文件信息模式查看。可在上方选择其他打开方式。' : '此文件不提供文本预览。'))}</p>
              </div>
            ) : openTarget && previewReason ? (
              <div className="file-info mc-scrollbar">
                <h3>读取文件失败</h3>
                <dl>
                  <dt>路径</dt><dd>{openTarget}</dd>
                </dl>
                <p className="file-error font-mono-code mt-4">{previewReason}</p>
                <div className="file-toolbar mt-4">
                  <button
                    type="button"
                    className="file-button mc-btn mc-btn-green"
                    onClick={() => openFile(openTarget)}
                  >
                    <RefreshCw size={12} />重试
                  </button>
                  <button
                    type="button"
                    className="file-button mc-btn mc-btn-gray"
                    onClick={dismissEditor}
                  >
                    关闭
                  </button>
                </div>
              </div>
            ) : (
              <p className="file-empty font-mono-code">从左侧选择文件查看。</p>
            )
          )}
        </section>
      </div>

      {/* Bottom Status / Feedback Bar */}
      {(durabilityWarning || auditWarning || error || notice || !writable) && (
        <div className="file-bottom-bar" role="status">
          {!writable && <p className="file-hint">实例运行中或状态未就绪，仅可浏览和下载。</p>}
          {durabilityWarning && durabilityWarning !== error && <p className="file-warning" role="status">{durabilityWarning}</p>}
          {auditWarning && <p className="file-warning" role="status">{auditWarning}</p>}
          {error && <p className="file-error" role="alert">{error}</p>}
          {notice && <p className="file-notice" role="status">{notice}</p>}
        </div>
      )}
    </div>
  );

  return (
    <div className="file-manager-host">
      {ui}

      {compare && document && (
        <WorkspaceDialog title="比较改动" wide onClose={() => setCompare(false)}>
          <ChangeComparison original={editorText(document)} changed={value} />
        </WorkspaceDialog>
      )}

      {serverCopy && (
        <WorkspaceDialog title="服务器版本与本地编辑" wide onClose={() => setServerCopy(null)}>
          <p className="file-warning">
            只比较，不覆盖本地编辑。需要重新读取时，关闭此窗口后使用「重新读取」。
          </p>
          <ChangeComparison original={editorText(serverCopy)} changed={value} />
        </WorkspaceDialog>
      )}

      {pendingLeave && (
        <WorkspaceDialog
          title="未保存的修改"
          compact
          danger
          onClose={() => {
            if (!submitting.current) setPendingLeave(null);
          }}
          footer={<>
              <button
                type="button"
                className="ui-btn mc-btn mc-btn-gray"
                disabled={busy}
                onClick={() => setPendingLeave(null)}
              >
                留在此处
              </button>
              <button
                type="button"
                className="ui-btn mc-btn mc-btn-red"
                disabled={busy}
                onClick={() => {
                  const next = pendingLeave;
                  setPendingLeave(null);
                  if (document) setValue(editorText(document));
                  setEditing(false);
                  next();
                }}
              >
                放弃并继续
              </button>
              <button
                type="button"
                className="ui-btn mc-btn mc-btn-green"
                disabled={busy || !canEdit || conflict}
                onClick={async () => {
                  if (await save()) {
                    const next = pendingLeave;
                    setPendingLeave(null);
                    next();
                  }
                }}
              >
                保存并继续
              </button>
          </>}
        >
          <div className="instance-files file-modal">
            <div className="file-modal-alert-card is-danger">
              <AlertTriangle size={18} className="text-[#f08570] shrink-0 mt-0.5" />
              <div className="file-modal-alert-content">
                <p className="font-semibold text-[#ffc5b8]">当前文件有未保存的修改</p>
                <p className="text-xs text-[#d19c90] mt-1">离开前如何处理当前编辑内容？</p>
              </div>
            </div>
            {auditWarning && <p className="file-warning">{auditWarning}</p>}
            {error && <p className="file-error" role="alert">{error}</p>}

            {(!canEdit || conflict) && (
              <p className="file-hint">当前无法保存，可留在此处复制内容或放弃修改。</p>
            )}
          </div>
        </WorkspaceDialog>
      )}

      {operation && (
        <WorkspaceDialog
          title={
            ({
              file: '新建文件',
              directory: '新建目录',
              upload: '上传文件',
              delete: '删除确认',
              rename: '重命名',
              move: '移动文件 / 空目录',
            })[operation.kind]
          }
          compact={operation.kind !== 'move'}
          danger={operation.kind === 'delete'}
          onClose={closeOperation}
          footer={<>
            {operationConflict && (
              <button
                type="button"
                className="ui-btn mc-btn mc-btn-gray"
                disabled={busy}
                onClick={() => void refreshOperation()}
              >
                {operationOutcome ? '刷新并核对提交结果' : '刷新版本并重新核对'}
              </button>
            )}

              <button
                type="button"
                className="ui-btn mc-btn mc-btn-gray"
                disabled={busy}
                onClick={closeOperation}
              >
                取消
              </button>
              <button
                type="button"
                className={`ui-btn ${operation.kind === 'delete' ? 'mc-btn mc-btn-red' : 'mc-btn mc-btn-green'}`}
                disabled={
                  busy || !operationAllowed || operationConflict || !!operationOutcome
                }
                title={
                  busy
                    ? '正在提交操作'
                    : operationOutcome
                      ? '提交结果待核对，请先刷新核对'
                      : operationConflict
                        ? '版本已变化，请先刷新核对'
                        : !writable
                          ? '请先停止实例后再执行文件修改'
                          : !operationAllowed
                            ? (operation.kind === 'upload'
                                ? '请选择一个不超过 64 MiB 的文件'
                                : operation.kind === 'rename' || operation.kind === 'move'
                                  ? '请输入与原路径不同的有效目标'
                                  : '请输入有效名称')
                            : undefined
                }
                onClick={() => void submitOperation()}
              >
                {busy
                  ? '处理中，请勿关闭…'
                  : operationOutcome
                  ? '提交结果待核对'
                  : operationError
                  ? '核对后重试'
                  : operation.kind === 'delete'
                  ? '永久删除'
                  : operation.kind === 'rename'
                  ? '重命名'
                  : operation.kind === 'upload'
                  ? '上传'
                  : operation.kind === 'move'
                  ? '移动'
                  : '创建'}
              </button>
          </>}
        >
          <div className={operation.kind === 'rename' ? 'file-modal file-rename-form' : 'instance-files file-modal'}>
            {operation.kind === 'rename' ? (
                <div className="file-modal-field">
                  <label className="file-modal-label" htmlFor="rename-input">新名称</label>
                  <input
                    id="rename-input"
                    ref={renameInput}
                    disabled={busy}
                    value={input}
                    className="file-modal-input"
                    autoComplete="off"
                    spellCheck={false}
                    onChange={event => {
                      setInput(event.target.value);
                      setOperationError('');
                    }}
                    onKeyDown={event => {
                      if (event.nativeEvent.isComposing || event.key === 'Process' || event.keyCode === 229) return;
                      if (event.key === 'Enter' && !busy && operationAllowed) {
                        event.preventDefault();
                        void submitOperation();
                      }
                    }}
                  />
                </div>
            ) : operation.kind === 'file' || operation.kind === 'directory' ? (
              <div className="file-modal-create-section">
                <div className="file-modal-card mb-2">
                  <div className="file-modal-meta">
                    <span className="text-[#8fa085]">所在目录：</span>
                    <span className="file-modal-meta-value font-mono-code text-[#bed0ac] break-all">
                      {operation.parent.path ? operation.parent.path : '实例根目录 (/)'}
                    </span>
                  </div>
                </div>
                <div className="file-modal-field">
                  <label className="file-modal-label" htmlFor="create-input">
                    {operation.kind === 'directory' ? '目录名称' : '文件名称'}
                  </label>
                  <input
                    id="create-input"
                    autoFocus
                    disabled={busy}
                    value={input}
                    className="file-modal-input font-mono-code"
                    aria-label="名称或目标路径"
                    placeholder={operation.kind === 'directory' ? '新建文件夹名称' : 'example.txt'}
                    onChange={event => {
                      setInput(event.target.value);
                      setOperationError('');
                    }}
                    onKeyDown={event => {
                      if (event.nativeEvent.isComposing || event.key === 'Process' || event.keyCode === 229) return;
                      if (event.key === 'Enter' && !busy && operationAllowed) {
                        event.preventDefault();
                        void submitOperation();
                      }
                    }}
                  />
                </div>
              </div>
            ) : operation.kind === 'upload' ? (
              <div className="file-modal-upload-section">
                <div className="file-modal-card mb-2">
                  <div className="file-modal-meta">
                    <span className="text-[#8fa085]">上传目标目录：</span>
                    <span className="file-modal-meta-value font-mono-code text-[#bed0ac] break-all">
                      {operation.parent.path ? operation.parent.path : '实例根目录 (/)'}
                    </span>
                  </div>
                </div>

                <label
                  className={`file-upload-dropzone ${upload ? 'has-file' : ''} ${busy ? 'is-busy' : ''}`}
                >
                  <input
                    type="file"
                    aria-label="选择上传文件"
                    disabled={busy}
                    className="file-hidden-input visually-hidden"
                    onChange={event => {
                      setUpload(event.target.files?.[0] || null);
                      setProgress(0);
                      setOperationError('');
                    }}
                  />
                  {!upload ? (
                    <div className="file-upload-prompt">
                      <Upload size={22} className="text-[#7da86b] mx-auto mb-1.5" />
                      <p className="text-xs text-[#dce8d3] font-medium">选择本地文件</p>
                      <p className="text-[11px] text-[#8fa085] mt-1">单文件最大 64 MiB</p>
                    </div>
                  ) : (
                    <div className="file-upload-file-info">
                      <div className="flex items-center gap-2 min-w-0">
                        <File size={16} className="text-[#7da86b] shrink-0" />
                        <div className="min-w-0 text-left">
                          <p className="font-mono-code text-xs text-[#e5eedf] font-semibold truncate">
                            {upload.name}
                          </p>
                          <p className="text-[11px] text-[#8fa085]">
                            {sizeLabel(upload.size)}
                            {upload.size > 64 * 1024 * 1024 && (
                              <span className="text-[#ff8080] ml-2 font-bold">超出 64 MiB 限制</span>
                            )}
                          </p>
                        </div>
                      </div>
                      <span className="text-[11px] text-[#7da86b] hover:underline shrink-0">重新选择</span>
                    </div>
                  )}
                </label>

                {busy && (
                  <div className="file-upload-progress mt-3">
                    <div className="flex items-center justify-between text-xs font-mono-code mb-1">
                      <span className="text-[#dce8d3]">
                        {progress === 100 ? '正在服务端校验与提交，请勿关闭…' : '正在上传中…'}
                      </span>
                      <span className="text-[#7da86b] font-bold">{progress}%</span>
                    </div>
                    <div className="mc-progress-bar w-full" role="progressbar" aria-label="文件上传进度" aria-valuemin={0} aria-valuemax={100} aria-valuenow={progress}>
                      <div className="mc-progress-fill-running" style={{ width: `${progress}%` }} />
                    </div>
                  </div>
                )}
              </div>
            ) : operation.kind === 'move' ? (
              <div className="file-modal-move-section">
                <div className="file-modal-card mb-2">
                  <div className="file-modal-meta">
                    <span className="text-[#8fa085]">当前源路径：</span>
                    <span className="file-modal-meta-value font-mono-code text-[#bed0ac] break-all">
                      {operation.entry?.path}
                    </span>
                  </div>
                </div>

                <div className="file-modal-field">
                  <label className="file-modal-label" htmlFor="move-target-input">
                    目标相对路径（相对于实例根目录）
                  </label>
                  <div className="flex gap-2">
                    <input
                      id="move-target-input"
                      autoFocus
                      disabled={busy}
                      value={input}
                      className="file-modal-input flex-1 font-mono-code"
                      aria-label="名称或目标路径"
                      placeholder="config/example.txt"
                      onChange={event => {
                        setInput(event.target.value);
                        setOperationError('');
                      }}
                      onKeyDown={event => {
                        if (event.nativeEvent.isComposing || event.key === 'Process' || event.keyCode === 229) return;
                        if (event.key === 'Enter' && !busy && operationAllowed) {
                          event.preventDefault();
                          void submitOperation();
                        }
                      }}
                    />
                    <button
                      type="button"
                      className="file-button mc-btn mc-btn-gray shrink-0 !text-xs !px-3"
                      disabled={busy}
                      onClick={() => {
                        setPickerPath(parentPath(input));
                        setPicker(true);
                      }}
                    >
                      浏览目录
                    </button>
                  </div>
                </div>

                <div className="file-modal-hint-box text-xs text-[#8fa085] leading-relaxed">
                  目标路径必须不存在；仅支持文件和空目录，不覆盖或合并目录。移动非空目录内容请使用剪切和粘贴。
                </div>
              </div>
            ) : (
              <div className="file-modal-delete-section">
                <div className="file-modal-alert-card is-danger">
                  <AlertTriangle size={18} className="text-[#f08570] shrink-0 mt-0.5" />
                  <div className="file-modal-alert-content">
                    <p className="font-semibold text-[#ffc5b8]">
                      确定要永久删除此{operation.entry?.kind === 'directory' ? '目录' : '文件'}吗？
                    </p>
                    <p className="text-xs text-[#d19c90] mt-1 leading-relaxed">
                      此操作不可恢复。{operation.entry?.kind === 'directory' ? '此目录下的所有文件和子目录也将被永久删除。' : ''}
                    </p>
                  </div>
                </div>
                <div className="file-modal-card mt-2">
                  <div className="file-modal-meta">
                    <span className="text-[#8fa085]">目标条目：</span>
                    <span className="file-modal-meta-value font-mono-code text-[#e5eedf] font-semibold break-all">
                      {operation.entry?.name}
                    </span>
                  </div>
                  <div className="file-modal-meta mt-1">
                    <span className="text-[#8fa085]">完整路径：</span>
                    <span className="file-modal-meta-value font-mono-code text-[#bed0ac] text-[11px] break-all">
                      {operation.entry?.path}
                    </span>
                  </div>
                </div>
              </div>
            )}

            {operationError && (
              <div className="file-modal-alert-card is-danger" role="alert">
                <AlertCircle size={16} className="text-[#f08570] shrink-0 mt-0.5" />
                <div className="file-modal-alert-content">
                  <p className="file-error-text text-xs leading-relaxed">{operationError}</p>
                </div>
              </div>
            )}


          </div>
        </WorkspaceDialog>
      )}

      {picker && operation && (
        <WorkspaceDialog title="选择目标目录" onClose={() => setPicker(false)} footer={<>
          <button type="button" className="ui-btn mc-btn mc-btn-gray" onClick={() => setPicker(false)}>取消</button>
              <button
                type="button"
                className="ui-btn mc-btn mc-btn-green"
                disabled={!pickerDirectory?.capabilities.create}
                onClick={() => {
                  setInput(joinPath(pickerPath, operation.entry!.name));
                  setConfirmed(false);
                  setPicker(false);
                }}
              >
                使用此目录
              </button>
        </>}>
          <div className="instance-files file-modal">
            <div className="file-modal-card">
              <div className="file-modal-meta">
                <span className="text-[#8fa085]">当前浏览位置：</span>
                <span className="file-modal-meta-value font-mono-code text-[#bed0ac] break-all">
                  {pickerPath ? `实例 / ${pickerPath}` : '实例根目录 (/)'}
                </span>
              </div>
            </div>
            <div className="file-toolbar">
              <button
                type="button"
                className="file-button mc-btn mc-btn-gray"
                onClick={() => setPickerPath('')}
              >
                根目录
              </button>
              <button
                type="button"
                className="file-button mc-btn mc-btn-gray"
                disabled={!pickerPath}
                onClick={() => setPickerPath(parentPath(pickerPath))}
              >
                上级
              </button>
            </div>

            {pickerError && (
              <div className="file-modal-alert-card is-danger" role="alert">
                <AlertCircle size={16} className="text-[#f08570] shrink-0 mt-0.5" />
                <div className="file-modal-alert-content">
                  <p className="file-error-text text-xs leading-relaxed">{pickerError}</p>
                </div>
              </div>
            )}
            {!pickerDirectory && !pickerError && <p>读取中…</p>}

            <div className="file-picker-list mc-scrollbar">
              {pickerEntries
                .slice(visiblePickerPage * 100, (visiblePickerPage + 1) * 100)
                .map(entry => (
                  <button
                    type="button"
                    className="file-entry"
                    key={entry.path}
                    onClick={() => setPickerPath(entry.path)}
                  >
                    <div className="file-entry-primary">
                      <Folder size={14} className="file-entry-icon text-[#e5c158]" />
                      <span className="file-entry-name font-mono-code truncate">{entry.name}</span>
                      <span className="file-entry-arrow" aria-hidden="true">›</span>
                    </div>
                  </button>
                ))}
            </div>

            {pickerEntries.length > 0 && (
              <div className="file-pagination file-toolbar">
                <span className="file-pagination-info font-mono-code">
                  已加载 {pickerEntries.length} 个可浏览目录 · 第 {visiblePickerPage + 1}/{lastPickerPage + 1} 页
                </span>
                <div className="file-pagination-actions">
                  <button
                    type="button"
                    className="file-button mc-btn mc-btn-gray"
                    disabled={visiblePickerPage === 0}
                    onClick={() => setPickerPage(visiblePickerPage - 1)}
                  >
                    上一页
                  </button>
                  <button
                    type="button"
                    className="file-button mc-btn mc-btn-gray"
                    disabled={visiblePickerPage === lastPickerPage}
                    onClick={() => setPickerPage(visiblePickerPage + 1)}
                  >
                    下一页
                  </button>
                </div>
              </div>
            )}

            {pickerDirectory?.incomplete && <p className="file-warning">目录列表不完整</p>}
            {pickerDirectory && !pickerDirectory.capabilities.create && (
              <p className="file-hint">此目录不可写；可继续进入允许的子目录。</p>
            )}
          </div>
        </WorkspaceDialog>
      )}

      {pendingModeConfirm && viewerEntry &&
        pendingModeConfirm.path === viewerEntry.path &&
        pendingModeConfirm.revision === viewerEntry.revision && (
        <WorkspaceDialog
          title="确认打开方式"
          compact
          onClose={() => setPendingModeConfirm(null)}
          footer={<>
              <button
                type="button"
                className="ui-btn mc-btn mc-btn-gray"
                onClick={() => setPendingModeConfirm(null)}
              >
                取消
              </button>
              <button
                type="button"
                className="ui-btn mc-btn mc-btn-green"
                onClick={() => {
                  const mode = pendingModeConfirm.mode;
                  setPendingModeConfirm(null);
                  openFile(viewerEntry, 1, mode);
                }}
              >
                确认切换
              </button>
          </>}
        >
          <div className="space-y-3">
            <p className="font-mono-code text-sm leading-relaxed" style={{ color: '#dce8d3' }}>
              该文件默认推荐以「<strong style={{ color: '#7be068' }}>{VIEWER_LABELS[viewerEntry.default_viewer || 'info']}</strong>」打开。
            </p>
            <p className="font-mono-code text-sm leading-relaxed" style={{ color: '#ffaaaa' }}>
              确定要以「<strong style={{ color: '#e5c158' }}>{VIEWER_LABELS[pendingModeConfirm.mode]}</strong>」打开吗？若文件格式不匹配可能无法正常显示。
            </p>

          </div>
        </WorkspaceDialog>
      )}

      <TransferConfirmDialog
        open={!!transferRequest}
        base={base}
        mode={transferRequest?.mode || 'copy'}
        sources={transferRequest?.sources || []}
        targetDirectoryPath={transferRequest?.targetDirectoryPath || ''}
        writable={writable}
        onClose={() => {
          if (!transferBusy) setTransferRequest(null);
        }}
        onBusyChange={setTransferBusy}
        onCompleted={result => {
          const completedMode = transferRequest?.mode;
          const completedSources = transferRequest?.sources || [];
          const destDir = transferRequest?.targetDirectoryPath || '';
          setTransferRequest(null);
          setTransferBusy(false);
          if (result.audit_pending) {
            setAuditWarning('批量操作已提交 · 操作日志待核对');
          }
          if (result.requires_review) {
            setNotice('部分或全部传输结果待核对，已刷新目录；请核对后勿重复提交');
          }
          setClipboard(null);
          setSelected(null);
          setSelectedEntries(null);
          if (completedMode === 'move') {
            setSelectedEntries(prev =>
              prev ? prev.filter(item => !completedSources.some(src => pathAffectedByChange(item.path, src.path))) : null,
            );
          }
          const previewPath = selectedRef.current?.path || viewerEntry?.path || openTarget || document?.path || '';
          const previewInMovedSource =
            completedMode === 'move' &&
            completedSources.some(src => pathAffectedByChange(previewPath, src.path));
          const previewInDestSubtree =
            !!previewPath &&
            (destDir === '' ? !previewPath.includes('/') : pathAffectedByChange(previewPath, destDir));
          if (previewInMovedSource || previewInDestSubtree) {
            clearEditor();
          }
          cancelSearch();
          setTreeRevealOverride(destDir);
          setTreeRevision(value => value + 1);
          const movedCurrentDir =
            completedMode === 'move'
              ? completedSources.find(src => pathAffectedByChange(path, src.path))
              : undefined;
          if (movedCurrentDir) {
            setPath(destDir || parentPath(movedCurrentDir.path));
          } else {
            void loadDirectory();
          }
        }}
      />

      {errorDialog && (
        <WorkspaceDialog
          title={errorDialog.title || '操作失败'}
          compact
          danger
          onClose={() => setErrorDialog(null)}
          footer={<>
              <button
                type="button"
                className="ui-btn mc-btn mc-btn-green"
                onClick={() => setErrorDialog(null)}
              >
                确定
              </button>
          </>}
        >
          <div className="instance-files file-modal">
            <div className="file-modal-alert-card is-danger">
              <AlertCircle size={20} className="text-[#f08570] shrink-0 mt-0.5" />
              <div className="file-modal-alert-content">
                <p className="file-error-dialog-text font-mono-code" role="alert">
                  {errorDialog.message}
                </p>
              </div>
            </div>

          </div>
        </WorkspaceDialog>
      )}
    </div>
  );
}
