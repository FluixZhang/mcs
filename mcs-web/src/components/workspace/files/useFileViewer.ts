import { useState, type Dispatch, type MutableRefObject, type SetStateAction } from 'react';
import {
  filesRequest,
  outcomeWarning,
  parentPath,
  failureMessage,
  FileFailure,
  type Directory,
  type FileEntry,
  type MutationOutcome,
  type TextDocument,
  type ViewerMode,
} from './api';
import { editorText, originalText, mixedNewlines } from './TextEditor';
import { isDirectory, type LeaveGuard } from './fileManagerTypes';

type RequestRef = MutableRefObject<{ controller?: AbortController; sequence: number }>;

type UseFileViewerParams = {
  base: string;
  path: string;
  writable: boolean;
  selected: FileEntry | null;
  selectedRef: MutableRefObject<FileEntry | null>;
  directoryRef: MutableRefObject<Directory | null>;
  submitting: MutableRefObject<boolean>;
  alive: MutableRefObject<boolean>;
  listRequest: RequestRef;
  textRequest: RequestRef;
  metadataRequest: RequestRef;
  guard: LeaveGuard;
  navigate: (next: string) => void;
  setBusy: Dispatch<SetStateAction<boolean>>;
  setDirectory: Dispatch<SetStateAction<Directory | null>>;
  setSelected: Dispatch<SetStateAction<FileEntry | null>>;
  setSelectedEntries: Dispatch<SetStateAction<FileEntry[] | null>>;
  setTreeRevealOverride: Dispatch<SetStateAction<string>>;
  setTreeRevision: Dispatch<SetStateAction<number>>;
  setMobileView: Dispatch<SetStateAction<'sidebar' | 'editor'>>;
  setError: Dispatch<SetStateAction<string>>;
  setNotice: Dispatch<SetStateAction<string>>;
  setAuditWarning: Dispatch<SetStateAction<string>>;
  setDurabilityWarning: Dispatch<SetStateAction<string>>;
};

export function useFileViewer({
  base,
  path,
  writable,
  selected,
  selectedRef,
  directoryRef,
  submitting,
  alive,
  listRequest,
  textRequest,
  metadataRequest,
  guard,
  navigate,
  setBusy,
  setDirectory,
  setSelected,
  setSelectedEntries,
  setTreeRevealOverride,
  setTreeRevision,
  setMobileView,
  setError,
  setNotice,
  setAuditWarning,
  setDurabilityWarning,
}: UseFileViewerParams) {
  const [previewReason, setPreviewReason] = useState('');
  const [editorSearchOpen, setEditorSearchOpen] = useState(false);
  const [viewerEntry, setViewerEntry] = useState<FileEntry | null>(null);
  const [viewerMode, setViewerMode] = useState<ViewerMode>('info');
  const [nbtResumeSlot, setNbtResumeSlot] = useState<number>();
  const [viewerSequence, setViewerSequence] = useState(0);
  const [pendingModeConfirm, setPendingModeConfirm] = useState<{
    path: string;
    revision: string;
    mode: ViewerMode;
  } | null>(null);
  const [openTarget, setOpenTarget] = useState('');
  const [imageFit, setImageFit] = useState(true);
  const [imageDimensions, setImageDimensions] = useState('');
  const [document, setDocument] = useState<TextDocument | null>(null);
  const [value, setValue] = useState('');
  const [editing, setEditing] = useState(false);
  const [reading, setReading] = useState(false);
  const [line, setLine] = useState(1);
  const [conflict, setConflict] = useState(false);
  const [serverCopy, setServerCopy] = useState<TextDocument | null>(null);
  const [compare, setCompare] = useState(false);

  const isServerProperties =
    viewerEntry?.path === 'server.properties' ||
    selected?.path === 'server.properties' ||
    document?.path === 'server.properties';
  const dirty = !!document && value !== editorText(document);
  const canEdit =
    !isServerProperties &&
    !!document?.editable &&
    !document.truncated &&
    !mixedNewlines(document) &&
    writable;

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

  const openFile = (
    entryOrPath: FileEntry | string,
    hitLine = 1,
    targetMode?: ViewerMode,
    regionSlot?: number,
  ) =>
    guard(() => {
      setNbtResumeSlot(regionSlot);
      setTreeRevealOverride('');
      setMobileView('editor');
      const requestedPath = typeof entryOrPath === 'string' ? entryOrPath : entryOrPath.path;
      const state = textRequest.current;
      state.controller?.abort();
      const controller = new AbortController();
      state.controller = controller;
      const sequence = ++state.sequence;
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
          const parent = await filesRequest<Directory>(
            base,
            `?${new URLSearchParams({ path: parentPath(requestedPath) })}`,
            'GET',
            undefined,
            controller.signal,
          );
          const entry = parent.entries.find(item => item.path === requestedPath);
          if (!entry) throw new FileFailure(404);
          if (controller.signal.aborted || sequence !== state.sequence) return;
          if (isDirectory(entry) && entry.capabilities.browse) {
            setSelected(entry);
            setReading(false);
            navigate(entry.path);
            return;
          }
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
            const result = await filesRequest<TextDocument>(
              base,
              `/text?${new URLSearchParams({ path: entry.path, expected_revision: entry.revision })}`,
              'GET',
              undefined,
              controller.signal,
            );
            if (controller.signal.aborted || sequence !== state.sequence) return;
            setDocument(result);
            setValue(editorText(result));
          }
        } catch (err) {
          if (!controller.signal.aborted && sequence === state.sequence) {
            const msg =
              err instanceof FileFailure
                ? err.status === 413
                  ? '文件超过文本预览限制（1 MiB / 50000 行 / 单行 16 KiB），请下载后使用专用工具。'
                  : err.status === 415
                    ? err.message || '不支持此文件类型或编码（如二进制、非标准 UTF-8）。'
                    : err.status === 409
                      ? '文件版本已变化，请使用右上角重新读取。'
                      : err.message || '读取文件失败。'
                : '网络中断或请求失败，请重新选择文件重试。';
            setPreviewReason(msg);
            setError(msg);
          }
        } finally {
          if (!controller.signal.aborted && sequence === state.sequence) setReading(false);
        }
      })();
    });

  const handleSelectMode = (targetMode: ViewerMode) => {
    const entry = viewerEntry || selected;
    if (!entry || targetMode === viewerMode) return;
    const defaultMode: ViewerMode = entry.default_viewer || 'info';
    if (targetMode !== defaultMode) {
      setPendingModeConfirm({ path: entry.path, revision: entry.revision, mode: targetMode });
    } else {
      openFile(entry, 1, targetMode);
    }
  };

  const handleResetDefault = () => {
    const entry = viewerEntry || selected;
    if (entry) openFile(entry, 1);
  };

  const refreshSelectedMetadata = async (target: string) => {
    setTreeRevision(v => v + 1);
    const state = metadataRequest.current;
    state.controller?.abort();
    const controller = new AbortController();
    state.controller = controller;
    const sequence = ++state.sequence;
    // Never substitute the text hash revision for list/metadata revisions.
    setSelected(previous =>
      previous?.path === target
        ? { ...previous, capabilities: { ...previous.capabilities, delete: false, move: false } }
        : previous,
    );
    try {
      const parent = await filesRequest<Directory>(
        base,
        `?${new URLSearchParams({ path: parentPath(target) })}`,
        'GET',
        undefined,
        controller.signal,
      );
      if (!alive.current || controller.signal.aborted || sequence !== state.sequence) return;
      const entry = parent.entries.find(item => item.path === target);
      if (!entry) throw new FileFailure(404);
      if (selectedRef.current?.path === target) selectedRef.current = entry;
      setSelected(previous => (previous?.path === target ? entry : previous));
      if (parent.path === path) {
        directoryRef.current = parent;
        setDirectory(parent);
      }
    } catch {
      if (alive.current && !controller.signal.aborted) {
        setNotice('文本已核对保存；文件元信息刷新失败，请重新读取后再移动或删除');
      }
    }
  };

  const save = async (): Promise<boolean> => {
    if (submitting.current || !document || !dirty || !canEdit || !editing || conflict || isServerProperties) {
      return !dirty;
    }
    submitting.current = true;
    setBusy(true);
    setError('');
    setNotice('');
    listRequest.current.controller?.abort();
    listRequest.current.sequence++;
    const content = originalText(document, value);
    try {
      const result = await filesRequest<MutationOutcome>(base, '/text', 'PUT', {
        path: document.path,
        expected_revision: document.revision,
        content,
      });
      if (!alive.current) return false;
      if (result.audit_pending) setAuditWarning('内容已提交 · 操作日志待核对');
      if (result.requires_review || !result.revision) {
        setDurabilityWarning(outcomeWarning(result));
        setError(outcomeWarning(result));
        setConflict(true);
        return false;
      }
      setDocument({ ...document, content, revision: result.revision });
      setNotice('已保存 · 下次启动生效');
      setConflict(false);
      await refreshSelectedMetadata(document.path);
      return true;
    } catch (err) {
      if (alive.current) {
        setError(failureMessage(err));
        if (!(err instanceof FileFailure) || err.status === 409) setConflict(true);
      }
      return false;
    } finally {
      submitting.current = false;
      if (alive.current) setBusy(false);
    }
  };

  // A lost save response is not a licence to resend. Read and compare without
  // replacing the local draft; only identical bytes can adopt the server revision.
  const verifyServer = async () => {
    if (!document || submitting.current) return;
    submitting.current = true;
    setBusy(true);
    setError('');
    const state = textRequest.current;
    state.controller?.abort();
    const controller = new AbortController();
    state.controller = controller;
    const sequence = ++state.sequence;
    try {
      const current = await filesRequest<TextDocument>(
        base,
        `/text?${new URLSearchParams({ path: document.path })}`,
        'GET',
        undefined,
        controller.signal,
      );
      if (!alive.current || controller.signal.aborted || sequence !== state.sequence) return;
      if (current.content === originalText(document, value)) {
        setDocument(current);
        setConflict(false);
        setNotice('已核对：服务器内容与当前编辑一致');
        await refreshSelectedMetadata(current.path);
      } else {
        setServerCopy(current);
      }
    } catch (err) {
      if (alive.current && !controller.signal.aborted) setError(failureMessage(err));
    } finally {
      submitting.current = false;
      if (alive.current) setBusy(false);
    }
  };

  const download = () => {
    const target = viewerEntry || selected;
    if (!target?.capabilities.download || submitting.current) return;
    const anchor = window.document.createElement('a');
    anchor.href = `${base}/download?${new URLSearchParams({ path: target.path })}`;
    anchor.target = '_blank';
    anchor.rel = 'noopener noreferrer';
    window.document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
  };

  const dismissEditor = () => guard(() => { clearEditor(); setMobileView('sidebar'); });

  return {
    previewReason,
    setPreviewReason,
    editorSearchOpen,
    setEditorSearchOpen,
    viewerEntry,
    viewerMode,
    nbtResumeSlot,
    viewerSequence,
    pendingModeConfirm,
    setPendingModeConfirm,
    openTarget,
    imageFit,
    setImageFit,
    imageDimensions,
    setImageDimensions,
    document,
    value,
    setValue,
    editing,
    setEditing,
    reading,
    line,
    conflict,
    serverCopy,
    setServerCopy,
    compare,
    setCompare,
    dirty,
    canEdit,
    activeEntry: viewerEntry || selected,
    imageSequence: textRequest.current.sequence,
    clearEditor,
    openFile,
    handleSelectMode,
    handleResetDefault,
    save,
    verifyServer,
    download,
    dismissEditor,
  };
}
