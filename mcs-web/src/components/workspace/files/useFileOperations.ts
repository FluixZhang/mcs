import { useState, type Dispatch, type MutableRefObject, type SetStateAction } from 'react';
import {
  filesRequest,
  uploadFile,
  outcomeWarning,
  parentPath,
  joinPath,
  validPath,
  failureMessage,
  reasonLabel,
  FileFailure,
  type Directory,
  type FileEntry,
  type MutationOutcome,
} from './api';
import {
  entryReadOnlyReason,
  pathAffectedByChange,
  remapPathAfterRename,
  type ClipboardState,
} from './fileSelection';
import {
  isDirectory,
  UNKNOWN_MUTATION_WARNING,
  type FileOperation,
  type LeaveGuard,
  type OperationOutcomeState,
} from './fileManagerTypes';

type RequestRef = MutableRefObject<{ controller?: AbortController; sequence: number }>;

type UseFileOperationsParams = {
  base: string;
  path: string;
  writable: boolean;
  listing: boolean;
  transferBusy: boolean;
  selected: FileEntry | null;
  viewerEntry: FileEntry | null;
  openTarget: string;
  directoryRef: MutableRefObject<Directory | null>;
  selectedRef: MutableRefObject<FileEntry | null>;
  submitting: MutableRefObject<boolean>;
  alive: MutableRefObject<boolean>;
  metadataRequest: RequestRef;
  guard: LeaveGuard;
  setBusy: Dispatch<SetStateAction<boolean>>;
  setDirectory: Dispatch<SetStateAction<Directory | null>>;
  setPath: Dispatch<SetStateAction<string>>;
  setError: Dispatch<SetStateAction<string>>;
  setNotice: Dispatch<SetStateAction<string>>;
  setAuditWarning: Dispatch<SetStateAction<string>>;
  setDurabilityWarning: Dispatch<SetStateAction<string>>;
  setErrorDialog: Dispatch<SetStateAction<{ title: string; message: string } | null>>;
  setSelectedEntries: Dispatch<SetStateAction<FileEntry[] | null>>;
  setClipboard: Dispatch<SetStateAction<ClipboardState | null>>;
  setTreeRevealOverride: Dispatch<SetStateAction<string>>;
  setTreeRevision: Dispatch<SetStateAction<number>>;
  clearEditor: () => void;
  cancelSearch: () => void;
  loadDirectory: () => Promise<void>;
};

export function useFileOperations({
  base,
  path,
  writable,
  listing,
  transferBusy,
  selected,
  viewerEntry,
  openTarget,
  directoryRef,
  selectedRef,
  submitting,
  alive,
  metadataRequest,
  guard,
  setBusy,
  setDirectory,
  setPath,
  setError,
  setNotice,
  setAuditWarning,
  setDurabilityWarning,
  setErrorDialog,
  setSelectedEntries,
  setClipboard,
  setTreeRevealOverride,
  setTreeRevision,
  clearEditor,
  cancelSearch,
  loadDirectory,
}: UseFileOperationsParams) {
  const [operation, setOperation] = useState<FileOperation | null>(null);
  const [input, setInput] = useState('');
  const [operationError, setOperationError] = useState('');
  const [operationConflict, setOperationConflict] = useState(false);
  const [operationOutcome, setOperationOutcome] = useState<OperationOutcomeState | null>(null);
  const [verifiedNavigation, setVerifiedNavigation] = useState<string | null>(null);
  const [upload, setUpload] = useState<File | null>(null);
  const [progress, setProgress] = useState(0);

  const beginOperation = (
    kind: FileOperation['kind'],
    entry?: FileEntry,
    targetDirPath?: string,
    targetDirNode?: Directory,
  ) => guard(() => {
    if (submitting.current || transferBusy || listing) return;
    if (!writable) return;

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
      setOperationError('');
      setOperationConflict(false);
      setUpload(null);
      setProgress(0);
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

  const refreshOperation = async () => {
    if (!operation || submitting.current) return;
    submitting.current = true;
    setBusy(true);
    setOperationError('');
    const state = metadataRequest.current;
    state.controller?.abort();
    const controller = new AbortController();
    state.controller = controller;
    const sequence = ++state.sequence;
    try {
      if (operationOutcome) {
        const sourcePath = operation.entry?.path;
        const sourceParentPath = sourcePath ? parentPath(sourcePath) : operation.parent.path;
        const parent = await filesRequest<Directory>(
          base,
          `?${new URLSearchParams({ path: sourceParentPath })}`,
          'GET',
          undefined,
          controller.signal,
        );
        const source = sourcePath ? parent.entries.find(item => item.path === sourcePath) : undefined;
        let target: FileEntry | undefined;
        let targetIncomplete = false;
        if (operation.kind !== 'delete') {
          const destinationParent =
            parentPath(operationOutcome.destination) === parent.path
              ? parent
              : await filesRequest<Directory>(
                base,
                `?${new URLSearchParams({ path: parentPath(operationOutcome.destination) })}`,
                'GET',
                undefined,
                controller.signal,
              );
          target = destinationParent.entries.find(item => item.path === operationOutcome.destination);
          targetIncomplete = destinationParent.incomplete;
        }
        if (!alive.current || controller.signal.aborted || sequence !== state.sequence) return;
        const sourceState = source ? '源路径仍存在' : parent.incomplete ? '源目录不完整，无法确认' : '源路径已不存在';
        const targetState = target ? '目标路径存在，请检查内容' : targetIncomplete ? '目标目录不完整，无法确认' : '目标路径未找到';
        setOperationError(
          `${operationOutcome.unknown ? UNKNOWN_MUTATION_WARNING : outcomeWarning(operationOutcome.outcome)}。已刷新核对：${operation.kind === 'delete' ? sourceState : sourcePath ? `${sourceState}；${targetState}` : targetState}。此窗口不再重复提交；确认后可关闭并从最新目录重新发起操作。`,
        );
        setOperationConflict(true);
        if (parent.path === path) {
          directoryRef.current = parent;
          setDirectory(parent);
        }
        if (sourcePath && !source && !parent.incomplete) {
          if (operation.kind === 'delete' && pathAffectedByChange(path, sourcePath)) {
            setVerifiedNavigation(parent.path);
          } else if (sourcePath === path) {
            setVerifiedNavigation(target && isDirectory(target) ? target.path : parent.path);
          }
        }
        return;
      }
      const parent = await filesRequest<Directory>(
        base,
        `?${new URLSearchParams({ path: operation.parent.path })}`,
        'GET',
        undefined,
        controller.signal,
      );
      let entry = operation.entry;
      if (entry) {
        const sourceParent =
          parent.path === parentPath(entry.path)
            ? parent
            : await filesRequest<Directory>(
              base,
              `?${new URLSearchParams({ path: parentPath(entry.path) })}`,
              'GET',
              undefined,
              controller.signal,
            );
        entry = sourceParent.entries.find(item => item.path === operation.entry!.path);
        if (!entry) throw new FileFailure(404);
      }
      if (!alive.current || controller.signal.aborted || sequence !== state.sequence) return;
      setOperation({ ...operation, parent, entry });
      setOperationConflict(false);
      setOperationError('版本已刷新；请重新核对路径、文件和确认项后提交。不会自动重试或覆盖。');
    } catch (error) {
      if (alive.current && !controller.signal.aborted) setOperationError(failureMessage(error));
    } finally {
      submitting.current = false;
      if (alive.current) setBusy(false);
    }
  };

  const submitOperation = async () => {
    if (submitting.current || !operation || !writable || operationConflict || operationOutcome) return;
    const { kind, entry, parent } = operation;
    const destination =
      kind === 'move'
        ? input
        : kind === 'rename'
          ? joinPath(parentPath(entry!.path), input)
          : joinPath(parent.path, kind === 'upload' ? upload?.name || '' : input);
    if (destination === 'server.properties' || entry?.path === 'server.properties') {
      setOperationError('根目录 server.properties 为受保护核心配置文件，仅供只读查看；修改请前往「服务配置」页面');
      return;
    }
    if (kind !== 'delete' && (!validPath(destination) || (kind !== 'move' && kind !== 'upload' && input.includes('/')))) {
      setOperationError('请输入有效的实例内相对路径，不可使用 / 开头、.. 或反斜杠');
      return;
    }
    if (kind === 'delete' && (!entry || !entry.capabilities.delete)) {
      setOperationError('当前项不可删除');
      return;
    }
    if (kind === 'rename' && (!input.trim() || destination === entry?.path)) {
      setOperationError('目标不可与原路径相同');
      return;
    }
    if (kind === 'move' && (!input.trim() || destination === entry?.path)) {
      setOperationError('目标路径不可与原路径相同');
      return;
    }
    if (kind === 'upload' && (!upload || upload.size > 64 * 1024 * 1024)) {
      setOperationError('请选择一个不超过 64 MiB 的文件');
      return;
    }
    submitting.current = true;
    setBusy(true);
    setOperationError('');
    setProgress(0);

    let mutationDispatched = false;
    try {
      let result: MutationOutcome;
      if (kind === 'upload') {
        mutationDispatched = true;
        result = await uploadFile(base, destination, parent.revision, upload!, percent => {
          if (alive.current) setProgress(percent);
        });
      } else if (kind === 'file' || kind === 'directory') {
        mutationDispatched = true;
        result = await filesRequest<MutationOutcome>(base, '/create', 'POST', {
          path: destination,
          kind,
          expected_revision: parent.revision,
        });
      } else if (kind === 'delete') {
        mutationDispatched = true;
        result = await filesRequest<MutationOutcome>(base, '/delete', 'POST', {
          path: entry!.path,
          expected_revision: entry!.revision,
          confirmed: true,
        });
      } else {
        const target = await filesRequest<Directory>(base, `?${new URLSearchParams({ path: parentPath(destination) })}`);
        if (!target.capabilities.create) throw new FileFailure(403);
        mutationDispatched = true;
        result = await filesRequest<MutationOutcome>(base, '/move', 'POST', {
          path: entry!.path,
          destination,
          expected_revision: entry!.revision,
          destination_revision: target.revision,
          confirmed: true,
        });
      }
      if (!alive.current) return;
      if (result.audit_pending) setAuditWarning('操作已提交 · 操作日志待核对');
      if (result.requires_review) {
        setDurabilityWarning(outcomeWarning(result));
        setOperationOutcome({ outcome: result, destination });
        setOperationConflict(true);
        setOperationError(outcomeWarning(result));
        return;
      }
      setOperation(null);
      setError('');
      cancelSearch();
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
        const uncertainResponse =
          !(error instanceof FileFailure) || error.status >= 500 || error.status === 408 || error.status === 0;
        if (mutationDispatched && uncertainResponse) {
          setOperationOutcome({
            destination,
            unknown: true,
            outcome: { revision: null, committed: false, requires_review: true, audit_pending: false },
          });
          setOperationConflict(true);
          setOperationError(UNKNOWN_MUTATION_WARNING);
          setDurabilityWarning(UNKNOWN_MUTATION_WARNING);
        } else {
          const isNaming = kind === 'file' || kind === 'directory' || kind === 'rename';
          if (isNaming) {
            setErrorDialog({ title: '操作失败', message: failureMessage(error) });
            setOperationError(failureMessage(error));
          } else {
            setOperation(null);
            setErrorDialog({ title: '操作失败', message: failureMessage(error) });
            setError(failureMessage(error));
          }
        }
      }
    } finally {
      submitting.current = false;
      if (alive.current) setBusy(false);
    }
  };

  const operationAllowed =
    !!operation &&
    writable &&
    (operation.kind === 'delete'
      ? !!operation.entry?.capabilities.delete
      : operation.kind === 'rename'
        ? !!operation.entry?.capabilities.move && !!input.trim() && input.trim() !== operation.entry?.name
        : operation.kind === 'move'
          ? !!operation.entry?.capabilities.move && !!input.trim() && input.trim() !== operation.entry?.path
          : !!operation.parent.capabilities.create &&
            (operation.kind === 'upload' ? !!upload && upload.size <= 64 * 1024 * 1024 : !!input.trim()));

  const closeOperation = () => {
    if (!submitting.current) {
      setOperation(null);
      if (verifiedNavigation !== null) {
        clearEditor();
        setPath(verifiedNavigation);
      } else if (operationOutcome) {
        cancelSearch();
        void loadDirectory();
      }
      if (operationOutcome) setTreeRevision(value => value + 1);
      setOperationOutcome(null);
      setVerifiedNavigation(null);
    }
  };

  return {
    operation,
    input,
    setInput,
    operationError,
    setOperationError,
    operationConflict,
    operationOutcome,
    upload,
    setUpload,
    progress,
    setProgress,
    operationAllowed,
    beginOperation,
    refreshOperation,
    submitOperation,
    closeOperation,
  };
}
