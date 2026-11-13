import { useCallback, useEffect, useRef, useState } from 'react';
import {
  ArrowLeft,
  Folder,
  Maximize2,
  RefreshCw,
  Search,
  Upload,
  Download,
  X,
} from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import {
  filesRequest,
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
import { FileTree, readOnlyEntry } from './FileTree';
import { ImagePreview } from './ImagePreview';
import { OpenWith, VIEWER_LABELS } from './OpenWith';
import { NbtPreview } from './NbtPreview';
import type { ViewerMode } from './api';
import './files.css';

export type LeaveGuard = (next: () => void) => boolean;
type Operation = { kind: 'file' | 'directory' | 'upload' | 'delete' | 'rename' | 'move'; entry?: FileEntry; parent: Directory };
type Props = { instanceId: string; serverState?: string; recoveryNeeded?: boolean; onGuard: (guard: LeaveGuard | null) => void };
const sizeLabel = (size?: number) => typeof size !== 'number' || !Number.isFinite(size) ? '—' : size < 1024 ? `${size} B` : size < 1048576 ? `${(size / 1024).toFixed(1)} KB` : `${(size / 1048576).toFixed(1)} MB`;
const isDirectory = (entry: FileEntry) => entry.kind === 'directory';
const UNKNOWN_MUTATION_WARNING = '请求已发出，但提交结果未知，请核对；请勿重复提交';

export function FileManager({ instanceId, serverState, recoveryNeeded, onGuard }: Props) {
  const base = `/api/instances/${encodeURIComponent(instanceId)}/files`;
  const [path, setPath] = useState('');
  const [treeRevision, setTreeRevision] = useState(0);
  const [previewReason, setPreviewReason] = useState('');
  const [editorSearchOpen, setEditorSearchOpen] = useState(false);
  const [viewerEntry, setViewerEntry] = useState<FileEntry | null>(null);
  const [viewerMode, setViewerMode] = useState<ViewerMode>('info');
  const [viewerSequence, setViewerSequence] = useState(0);
  const [pendingModeConfirm, setPendingModeConfirm] = useState<{ path: string; revision: string; mode: ViewerMode } | null>(null);
  const [openTarget, setOpenTarget] = useState<string>('');
  const [directory, setDirectory] = useState<Directory | null>(null);
  const directoryRef = useRef(directory); directoryRef.current = directory;
  const [listing, setListing] = useState(false);
  const [page, setPage] = useState(0);
  const [pickerPage, setPickerPage] = useState(0);
  const [selected, setSelected] = useState<FileEntry | null>(null);
  const selectedRef = useRef(selected); selectedRef.current = selected;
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
  const [fullscreen, setFullscreen] = useState(false);
  const [compare, setCompare] = useState(false);
  const [pendingLeave, setPendingLeave] = useState<(() => void) | null>(null);
  const [operation, setOperation] = useState<Operation | null>(null);
  const [input, setInput] = useState('');
  const [confirmed, setConfirmed] = useState(false);
  const [operationError, setOperationError] = useState('');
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
  const [mode, setMode] = useState('name');
  const [scope, setScope] = useState('directory');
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
  const snapshot = useRef({ dirty, operation: false, canEdit });
  snapshot.current = { dirty, operation: !!operation, canEdit };
  const guard = useCallback<LeaveGuard>((next) => {
    if (submitting.current) return false;
    if (snapshot.current.dirty) setPendingLeave(() => next);
    else if (snapshot.current.operation) { setOperationError('请先完成或取消当前操作'); return false; }
    else next();
    return true;
  }, []);
  useEffect(() => { onGuard(guard); return () => onGuard(null); }, [guard, onGuard]);
  useEffect(() => {
    alive.current = true;
    const beforeUnload = (event: BeforeUnloadEvent) => { if (snapshot.current.dirty || submitting.current) { event.preventDefault(); event.returnValue = ''; } };
    const preventFileNavigation = (event: DragEvent) => {
      if (event.dataTransfer?.types.includes('Files') && !(event.target instanceof HTMLInputElement && event.target.type === 'file')) {
        event.preventDefault();
        if (event.type === 'drop') setNotice('请使用上传按钮选择文件；不会用拖入的文件替换当前页面。');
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
    cancelSearch(); setPath(next); setSidebarTab('explorer'); setMobileView('sidebar');
  };

  const openFile = (entryOrPath: FileEntry | string, hitLine = 1, targetMode?: ViewerMode) => guard(() => {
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
          if (hitLine > 1) setNotice('搜索行号仅供参考；已重新读取当前文件内容');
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
      } else { setServerCopy(current); setNotice('服务器内容不同；本地编辑仍完整保留'); }
    } catch (error) { if (alive.current && !controller.signal.aborted) setError(failureMessage(error)); }
    finally { submitting.current = false; if (alive.current) setBusy(false); }
  };

  const search = async () => {
    if (!query.trim() || submitting.current) return;
    setSidebarTab('search');
    const state = searchRequest.current; state.controller?.abort(); const controller = new AbortController(); state.controller = controller; const sequence = ++state.sequence;
    setSearching(true); setResults(null); setError('');
    try {
      const result = await filesRequest<SearchResults>(base, '/search', 'POST', { path: scope === 'instance' ? '' : path, query, mode, include_logs: includeLogs }, controller.signal);
      if (!controller.signal.aborted && sequence === state.sequence) setResults(result);
    } catch (error) { if (!controller.signal.aborted && sequence === state.sequence) setError(failureMessage(error)); }
    finally { if (!controller.signal.aborted && sequence === state.sequence) setSearching(false); }
  };

  const beginOperation = (kind: Operation['kind'], entry?: FileEntry) => guard(() => {
    const parent = directoryRef.current;
    if (!parent || parent.path !== path || listing || !writable || (!parent.path && (kind === 'file' || kind === 'upload'))) return;
    const source = entry && selectedRef.current?.path === entry.path ? selectedRef.current : entry;
    if (source?.path === 'server.properties') {
      setOperationError('根目录 server.properties 为受保护核心配置文件，仅供只读查看；修改请前往「服务配置」页面');
      return;
    }
    setOperationOutcome(null); setVerifiedNavigation(null); setOperation({ kind, entry: source, parent }); setInput(kind === 'rename' ? source?.name || '' : kind === 'move' ? source?.path || '' : ''); setConfirmed(false); setOperationError(''); setOperationConflict(false); setUpload(null); setProgress(0); setPicker(false);
  });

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
        if (sourcePath === path && !source && !parent.incomplete) setVerifiedNavigation(operation.kind !== 'delete' && target && isDirectory(target) ? target.path : parent.path);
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
    if (kind === 'delete' && (!confirmed || input !== entry?.name)) { setOperationError('请输入完整名称并确认不可恢复'); return; }
    if ((kind === 'move' || kind === 'rename') && (!confirmed || destination === entry?.path)) { setOperationError('请核对新路径并确认，目标不可与原路径相同'); return; }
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
      setOperation(null); setNotice('操作完成'); setError(''); cancelSearch();
      if (entry?.path === selected?.path) clearEditor();
      setTreeRevision(value => value + 1);
      if (entry?.path === path && isDirectory(entry)) { clearEditor(); setPath(kind === 'delete' ? parentPath(path) : destination); }
      else void loadDirectory();
    } catch (error) {
      if (alive.current) {
        const uncertainResponse = !(error instanceof FileFailure) || error.status >= 500 || error.status === 408 || error.status === 0;
        if (mutationDispatched && uncertainResponse) {
          setOperationOutcome({ destination, unknown: true, outcome: { revision: null, committed: false, requires_review: true, audit_pending: false } });
          setOperationConflict(true); setConfirmed(false);
          setOperationError(UNKNOWN_MUTATION_WARNING); setDurabilityWarning(UNKNOWN_MUTATION_WARNING);
        } else {
          setOperationError(failureMessage(error));
          if (!(error instanceof FileFailure) || error.status === 409 || error.status === 428) setOperationConflict(true);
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
    setNotice('已交给浏览器处理下载；请查看下载记录，错误响应会在独立页面显示。');
  };

  const rowCount = sidebarTab === 'search' ? results?.hits.length || 0 : 0;
  const lastPage = Math.max(0, Math.ceil(rowCount / 100) - 1);
  const visiblePage = Math.min(page, lastPage);
  const pickerEntries = pickerDirectory?.entries.filter(entry => isDirectory(entry) && entry.capabilities.browse) || [];
  const lastPickerPage = Math.max(0, Math.ceil(pickerEntries.length / 100) - 1);
  const visiblePickerPage = Math.min(pickerPage, lastPickerPage);
  const operationAllowed = !!operation && writable && (operation.kind === 'delete' ? operation.entry?.capabilities.delete : operation.kind === 'move' || operation.kind === 'rename' ? operation.entry?.capabilities.move : operation.parent.capabilities.create);
  const closeOperation = () => { if (!submitting.current) { setOperation(null); setPicker(false); if (verifiedNavigation !== null) { clearEditor(); setPath(verifiedNavigation); } else if (operationOutcome) { cancelSearch(); void loadDirectory(); } if (operationOutcome) setTreeRevision(value => value + 1); setOperationOutcome(null); setVerifiedNavigation(null); } };
  const dismissEditor = () => guard(() => { clearEditor(); setMobileView('sidebar'); });

  const imageSequence = textRequest.current.sequence;
  const activeEntry = viewerEntry || selected;
  const ui = (
    <div className={`instance-files ${fullscreen ? 'is-fullscreen' : ''}`} onKeyDown={event => { if (!event.defaultPrevented && document && (event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'f') { event.preventDefault(); setEditorSearchOpen(true); event.currentTarget.querySelector<HTMLInputElement>('.file-editor-find-input')?.focus(); } }}>

      {!writable && <p className="file-hint">实例运行中或状态未就绪，仅可浏览和下载。</p>}
      {error && <p className="file-error" role="alert">{error}</p>}
      {durabilityWarning && <p className="file-warning" role="status">{durabilityWarning}</p>}
      {auditWarning && <p className="file-warning" role="status">{auditWarning}</p>}
      {notice && <p className="file-notice" role="status">{notice}</p>}

      {/* Workspace Grid */}
      <div className="file-workspace">
        {/* Left Column: File Browser */}
        <section className={`file-browser file-sidebar ${mobileView === 'editor' ? 'mobile-hidden' : ''}`} aria-label="目录和文件列表">
          <div className="file-sidebar-tabs" aria-label="侧栏视图">
            <button type="button" aria-pressed={sidebarTab === 'explorer'} className={`file-sidebar-tab ${sidebarTab === 'explorer' ? 'is-active' : ''}`} onClick={() => { cancelSearch(); setSidebarTab('explorer'); setPage(0); }}><Folder size={13} />文件浏览</button>
            <button type="button" aria-pressed={sidebarTab === 'search'} className={`file-sidebar-tab ${sidebarTab === 'search' ? 'is-active' : ''}`} onClick={() => { setSidebarTab('search'); setPage(0); }}><Search size={13} />搜索</button>
            {(selected || document) && <button type="button" className="file-sidebar-tab file-mobile-back" onClick={() => setMobileView('editor')} aria-label="返回已打开的文件">编辑器{dirty ? ' ●' : ''}</button>}
            {!fullscreen && <button type="button" className="file-sidebar-tab" disabled={busy} onClick={() => setFullscreen(true)} aria-label="展开为全屏窗口" title="展开为全屏窗口"><Maximize2 size={13} /></button>}
          </div>

          {sidebarTab === 'search' && <>
      {/* Recursive Search Panel */}
      <div className="file-search-panel">
        <p className="file-hint">搜索范围：{scope === 'instance' ? '整个实例' : path || '实例根目录'}</p>
        <div className="file-search-bar">
          <div className="file-search-input-group">
            <Search size={13} className="file-search-icon" />
            <input
              aria-label="递归搜索"
              className="file-search-input font-mono-code"
              placeholder={
                scope === 'instance'
                  ? '递归搜索整个实例的文件名或文本… [回车]'
                  : '递归搜索当前目录及子目录… [回车]'
              }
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
            <select
              aria-label="搜索模式"
              className="file-search-select font-mono-code"
              value={mode}
              onChange={event => {
                cancelSearch();
                setMode(event.target.value);
              }}
            >
              <option value="name">按名称/路径</option>
              <option value="content">按文本内容</option>
            </select>

            <select
              aria-label="搜索范围"
              className="file-search-select font-mono-code"
              value={scope}
              onChange={event => {
                cancelSearch();
                setScope(event.target.value);
              }}
            >
              <option value="directory">当前目录及子目录</option>
              <option value="instance">整个实例</option>
            </select>

            {mode === 'content' && (
              <label className="file-search-checkbox font-mono-code" title="勾选包含 logs/ 目录">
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
            )}

            <button
              type="button"
              className="file-button mc-btn mc-btn-green file-search-submit"
              disabled={!query.trim() || busy || searching}
              onClick={() => void search()}
            >
              <Search size={12} />
              <span>{searching ? '检索中…' : '递归搜索'}</span>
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
        </div>

        {searching && (
          <div className="file-search-status is-searching" role="status">
            <div className="flex items-center gap-2">
              <RefreshCw size={12} className="spin" />
              <span className="font-mono-code">正在递归检索文件（最深32层，最多20000项或5秒）…</span>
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

          {/* Create Bar */}
          {sidebarTab === 'explorer' && directory?.path === path && !listing && directory?.capabilities.create && writable && (
            <>
              <div className="file-toolbar file-create-bar">
                  <button
                    type="button"
                    className="file-button mc-btn mc-btn-green"
                    disabled={busy}
                    onClick={() => beginOperation('file')}
                  >
                    + 新建文件
                  </button>
                <button
                  type="button"
                  className="file-button mc-btn mc-btn-green"
                  disabled={busy}
                  onClick={() => beginOperation('directory')}
                >
                  + 新建目录
                </button>
                  <button
                    type="button"
                    className="file-button mc-btn mc-btn-green"
                    disabled={busy}
                    onClick={() => beginOperation('upload')}
                  >
                    <Upload size={12} />
                    <span>上传</span>
                  </button>
              </div>
            </>
          )}

          <div className="file-tree-pane" style={{ display: sidebarTab === 'explorer' ? 'flex' : 'none' }}>
            <FileTree base={base} selectedPath={selected?.path} revealPath={selected ? isDirectory(selected) ? selected.path : parentPath(selected.path) : ''}
              currentPath={path} busy={busy} refreshKey={`${treeRevision}:${writable}`} onFile={openFile}
              onDirectory={next => { if (!submitting.current && !snapshot.current.operation) setPath(next); }}
              onRefresh={() => { setTreeRevision(value => value + 1); void loadDirectory(); }} />
          </div>
          {sidebarTab === 'search' && <div className="file-entries mc-scrollbar" aria-busy={searching}>
            {!results && !searching && <p className="file-hint">输入关键词，搜索文件名或文本内容。内容搜索不包含受保护配置。</p>}
            {searching && <p className="file-hint">搜索中…</p>}
            {results?.hits.slice(visiblePage * 100, (visiblePage + 1) * 100).map((hit, index) => (
              <SearchHitRow key={`${hit.path}:${index}`} path={hit.path} line={hit.line} snippet={hit.snippet}
                isSelected={selected?.path === hit.path} disabled={busy} onClick={() => openFile(hit.path, hit.line || 1)} />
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

        {/* Right Column: Preview & Editor */}
        <section className={`file-preview ${mobileView === 'sidebar' ? 'mobile-hidden' : ''}`} aria-label="文件预览和编辑">
          <div className="file-toolbar file-preview-heading">
            <div className="file-preview-title">
              <button type="button" className="file-button mc-btn mc-btn-gray file-mobile-back" onClick={() => setMobileView('sidebar')} aria-label="返回文件列表"><ArrowLeft size={13} />列表</button>
              {activeEntry && (readOnlyEntry(activeEntry) || !writable) && <span className="file-tree-ro-tag">只读</span>}
              <strong className="file-preview-path font-mono-code">
                {activeEntry?.path || openTarget || '文件预览'}
              </strong>
              {activeEntry?.readonly_reason && <span className="file-readonly-reason">{activeEntry.readonly_reason}</span>}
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
                {activeEntry.capabilities.download && (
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

          {activeEntry && (dirty || (writable && (activeEntry.capabilities.move || activeEntry.capabilities.delete))) && (
            <div className="file-preview-meta-bar">
              {dirty && <span className="file-warning-badge font-pixel">● 已修改</span>}
              {activeEntry.capabilities.move && writable && (
                <>
                  <button
                    type="button"
                    className="file-button mc-btn mc-btn-gray"
                    disabled={busy}
                    onClick={() => beginOperation('rename', activeEntry)}
                  >
                    重命名
                  </button>
                  <button
                    type="button"
                    className="file-button mc-btn mc-btn-gray"
                    disabled={busy}
                    onClick={() => beginOperation('move', activeEntry)}
                  >
                    移动
                  </button>
                </>
              )}
              {activeEntry.capabilities.delete && writable && (
                <button
                  type="button"
                  className="file-button mc-btn mc-btn-red"
                  disabled={busy}
                  onClick={() => beginOperation('delete', activeEntry)}
                >
                  删除
                </button>
              )}
            </div>
          )}

          {reading ? (
            <p className="file-empty font-mono-code">读取文件中…</p>
          ) : viewerMode === 'image' && viewerEntry && !previewReason ? (
            <>
              <ImagePreview
                key={`${base}:${viewerEntry.path}:${viewerSequence}`}
                base={base}
                path={viewerEntry.path}
                revision={viewerEntry.revision}
                onFailure={reason => {
                  if (textRequest.current.sequence === imageSequence) {
                    setPreviewReason(reason);
                  }
                }}
              />
              <div className="file-editor-status font-mono-code">
                <span>图片预览</span>
                <span>{sizeLabel(viewerEntry.size)}</span>
              </div>
            </>
          ) : viewerMode === 'nbt' && viewerEntry && !previewReason ? (
            <NbtPreview
              key={`${base}:${viewerEntry.path}:${viewerSequence}`}
              base={base}
              path={viewerEntry.path}
              revision={viewerEntry.revision}
              onReload={() => openFile(viewerEntry, 1, 'nbt')}
              onFailure={reason => {
                if (textRequest.current.sequence === imageSequence) {
                  setPreviewReason(reason);
                }
              }}
            />
          ) : viewerMode === 'text' && document && !previewReason ? (
            <>
              {(canEdit || editing || !activeEntry?.readonly_reason) && (
                <div className="file-toolbar">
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
                        onClick={() => setCompare(true)}
                      >
                        比较改动
                      </button>
                      <button
                        type="button"
                        className="file-button mc-btn mc-btn-gray"
                        disabled={busy}
                        onClick={() => guard(() => setEditing(false))}
                      >
                        放弃编辑
                      </button>
                      <button
                        type="button"
                        className="file-button mc-btn mc-btn-green"
                        disabled={!dirty || !canEdit || busy || conflict}
                        onClick={() => void save()}
                      >
                        {busy ? '处理中…' : '保存'}
                      </button>
                    </>
                  )}
                  {!canEdit && !activeEntry?.readonly_reason && (
                    <span className="file-hint font-mono-code">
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
              )}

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
    </div>
  );

  return (
    <div className="file-manager-host">
      {fullscreen ? (
        <WorkspaceDialog
          title="实例文件"
          fullscreen
          layout="detail"
          onClose={() => guard(() => setFullscreen(false))}
        >
          {ui}
        </WorkspaceDialog>
      ) : (
        ui
      )}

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
        >
          <div className="instance-files file-modal">
            <p>当前文件有未保存的修改。离开前如何处理？</p>
            {auditWarning && <p className="file-warning">{auditWarning}</p>}
            {error && <p className="file-error" role="alert">{error}</p>}
            <div className="file-toolbar">
              <button
                type="button"
                className="file-button mc-btn mc-btn-gray"
                disabled={busy}
                onClick={() => setPendingLeave(null)}
              >
                留在此处
              </button>
              <button
                type="button"
                className="file-button mc-btn mc-btn-red"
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
                className="file-button mc-btn mc-btn-green"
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
            </div>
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
        >
          <div className="instance-files file-modal">
            <p className="file-path">{operation.entry?.path || operation.parent.path || '实例根目录'}</p>
            {operation.kind === 'upload' ? (
              <>
                <p>单文件最大 64 MiB，不解压、不覆盖同名项。</p>
                <input
                  type="file"
                  aria-label="选择上传文件"
                  disabled={busy}
                  onChange={event => {
                    setUpload(event.target.files?.[0] || null);
                    setProgress(0);
                    setOperationError('');
                  }}
                />
                {upload && <p>{upload.name} · {sizeLabel(upload.size)}</p>}
                {busy && (
                  <>
                    <progress max="100" value={progress} />
                    <p>
                      {progress}%
                      {progress === 100
                        ? ' · 正在服务端校验与提交，请勿关闭'
                        : ' · 上传中'}
                    </p>
                  </>
                )}
              </>
            ) : (
              <label>
                {operation.kind === 'delete'
                  ? '输入完整名称以确认删除'
                  : operation.kind === 'move'
                  ? '目标路径（相对于实例根目录）'
                  : '名称'}
                <input
                  autoFocus
                  disabled={busy}
                  value={input}
                  onChange={event => {
                    setInput(event.target.value);
                    if (operation.kind !== 'delete') setConfirmed(false);
                  }}
                  aria-label="名称或目标路径"
                  placeholder={
                    operation.kind === 'delete'
                      ? operation.entry?.name
                      : operation.kind === 'move'
                      ? 'config/example.txt'
                      : 'example.txt'
                  }
                />
              </label>
            )}

            {(operation.kind === 'move' || operation.kind === 'rename') && (
              <>
                <p>
                  目标：
                  <code>
                    {operation.kind === 'move'
                      ? input
                      : joinPath(parentPath(operation.entry!.path), input)}
                  </code>
                </p>
                <p>目标必须不存在；仅支持文件和空目录，不覆盖或合并目录。</p>
                {operation.kind === 'move' && (
                  <button
                    type="button"
                    className="file-button mc-btn mc-btn-gray"
                    disabled={busy}
                    onClick={() => {
                      setPickerPath(parentPath(input));
                      setPicker(true);
                    }}
                  >
                    选择目标目录
                  </button>
                )}
                <label>
                  <input
                    type="checkbox"
                    checked={confirmed}
                    disabled={busy}
                    onChange={event => setConfirmed(event.target.checked)}
                  />
                  我已核对源路径与目标路径
                </label>
              </>
            )}

            {operation.kind === 'delete' && (
              <>
                <p className="file-warning">
                  将永久删除「{operation.entry?.name}」，不可恢复。目录必须为空，不会递归删除。
                </p>
                <label>
                  <input
                    type="checkbox"
                    checked={confirmed}
                    disabled={busy}
                    onChange={event => setConfirmed(event.target.checked)}
                  />
                  我理解删除不可恢复
                </label>
              </>
            )}

            {operationError && <p className="file-error" role="alert">{operationError}</p>}
            {operationConflict && (
              <button
                type="button"
                className="file-button mc-btn mc-btn-gray"
                disabled={busy}
                onClick={() => void refreshOperation()}
              >
                {operationOutcome ? '刷新并核对提交结果' : '刷新版本并重新核对'}
              </button>
            )}

            <div className="file-toolbar">
              <button
                type="button"
                className="file-button mc-btn mc-btn-gray"
                disabled={busy}
                onClick={closeOperation}
              >
                取消
              </button>
              <button
                type="button"
                className={`file-button ${operation.kind === 'delete' ? 'mc-btn mc-btn-red' : 'mc-btn mc-btn-green'}`}
                disabled={
                  busy || !operationAllowed || operationConflict || !!operationOutcome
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
                  : '确认提交'}
              </button>
            </div>
          </div>
        </WorkspaceDialog>
      )}

      {picker && operation && (
        <WorkspaceDialog title="选择目标目录" onClose={() => setPicker(false)}>
          <div className="instance-files file-modal">
            <p className="file-path">实例 / {pickerPath}</p>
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
              <button
                type="button"
                className="file-button mc-btn mc-btn-green"
                disabled={!pickerDirectory?.capabilities.create}
                onClick={() => {
                  setInput(joinPath(pickerPath, operation.entry!.name));
                  setConfirmed(false);
                  setPicker(false);
                }}
              >
                使用此目录
              </button>
            </div>

            {pickerError && <p className="file-error">{pickerError}</p>}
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
        >
          <div className="space-y-3">
            <p className="font-mono-code text-sm leading-relaxed" style={{ color: '#dce8d3' }}>
              该文件默认推荐以「<strong style={{ color: '#55ff55' }}>{VIEWER_LABELS[viewerEntry.default_viewer || 'info']}</strong>」打开。
            </p>
            <p className="font-mono-code text-sm leading-relaxed" style={{ color: '#ffaaaa' }}>
              确定要以「<strong style={{ color: '#e5c158' }}>{VIEWER_LABELS[pendingModeConfirm.mode]}</strong>」打开吗？若文件格式不匹配可能无法正常显示。
            </p>
            <div className="file-dialog-actions mt-4">
              <button
                type="button"
                className="file-button mc-btn mc-btn-gray"
                onClick={() => setPendingModeConfirm(null)}
              >
                取消
              </button>
              <button
                type="button"
                className="file-button mc-btn mc-btn-green"
                onClick={() => {
                  const mode = pendingModeConfirm.mode;
                  setPendingModeConfirm(null);
                  openFile(viewerEntry, 1, mode);
                }}
              >
                确认切换
              </button>
            </div>
          </div>
        </WorkspaceDialog>
      )}
    </div>
  );
}
