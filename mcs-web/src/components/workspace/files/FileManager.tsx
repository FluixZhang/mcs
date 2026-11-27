import { useCallback, useEffect, useRef, useState } from 'react';
import { Folder, Search } from 'lucide-react';
import {
  filesRequest,
  buildSearchPayload,
  parentPath,
  failureMessage,
  reasonLabel,
  type Directory,
  type FileEntry,
  type SearchResults,
} from './api';
import { editorText } from './TextEditor';
import { FileTree, type FileTreeActionCallbacks } from './FileTree';
import { PatchToolbar } from './PatchToolbar';
import { TransferConfirmDialog } from './TransferConfirmDialog';
import { pathAffectedByChange, type ClipboardState } from './fileSelection';
import { useFileSidebarResize } from './useFileSidebarResize';
import { isDirectory, type LeaveGuard } from './fileManagerTypes';
import { useFileOperations } from './useFileOperations';
import { useFileViewer } from './useFileViewer';
import { FileSearchPanel } from './FileSearchPanel';
import { FilePreviewPane } from './FilePreviewPane';
import { FileOperationDialog } from './FileOperationDialog';
import { FileManagerDialogs } from './FileManagerDialogs';
import './files.css';

export type { LeaveGuard };

type Props = {
  instanceId: string;
  serverState?: string;
  recoveryNeeded?: boolean;
  onGuard: (guard: LeaveGuard | null) => void;
};

export function FileManager({ instanceId, serverState, recoveryNeeded, onGuard }: Props) {
  const { sidebarId, workspaceProps, resizeHandle } = useFileSidebarResize();
  const base = `/api/instances/${encodeURIComponent(instanceId)}/files`;
  const [path, setPath] = useState('');
  const [treeRevision, setTreeRevision] = useState(0);
  const [directory, setDirectory] = useState<Directory | null>(null);
  const directoryRef = useRef(directory); directoryRef.current = directory;
  const [listing, setListing] = useState(false);
  const [page, setPage] = useState(0);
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
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [auditWarning, setAuditWarning] = useState('');
  const [durabilityWarning, setDurabilityWarning] = useState('');
  const [busy, setBusy] = useState(false);
  const submitting = useRef(false);
  const alive = useRef(true);
  const [pendingLeave, setPendingLeave] = useState<(() => void) | null>(null);
  const [errorDialog, setErrorDialog] = useState<{ title: string; message: string } | null>(null);
  const [query, setQuery] = useState('');
  const [include, setInclude] = useState('');
  const [includeOpen, setIncludeOpen] = useState(false);
  const [includeLogs, setIncludeLogs] = useState(false);
  const [results, setResults] = useState<SearchResults | null>(null);
  const [searching, setSearching] = useState(false);
  const [sidebarTab, setSidebarTab] = useState<'explorer' | 'search'>('explorer');
  const [mobileView, setMobileView] = useState<'sidebar' | 'editor'>('sidebar');

  useEffect(() => setPage(0), [results]);
  const listRequest = useRef<{ controller?: AbortController; sequence: number }>({ sequence: 0 });
  const textRequest = useRef<{ controller?: AbortController; sequence: number }>({ sequence: 0 });
  const searchRequest = useRef<{ controller?: AbortController; sequence: number }>({ sequence: 0 });
  const metadataRequest = useRef<{ controller?: AbortController; sequence: number }>({ sequence: 0 });

  const writable = ['STOPPED', 'CRASHED'].includes(serverState || '') && !recoveryNeeded;
  const effectiveBusy = busy || transferBusy;

  const setOperationErrorRef = useRef<(message: string) => void>(() => {});
  const snapshot = useRef({ dirty: false, operation: false, transferBusy: false, canEdit: false });
  const nbtGuard = useRef<LeaveGuard | null>(null);
  const registerNbtGuard = useCallback((handler: LeaveGuard | null) => { nbtGuard.current = handler; }, []);

  const guard = useCallback<LeaveGuard>((next) => {
    if (submitting.current || snapshot.current.transferBusy) return false;
    if (nbtGuard.current) return nbtGuard.current(next);
    if (snapshot.current.dirty) setPendingLeave(() => next);
    else if (snapshot.current.operation) {
      setOperationErrorRef.current('请先完成或取消当前操作');
      return false;
    } else next();
    return true;
  }, []);

  useEffect(() => { onGuard(guard); return () => onGuard(null); }, [guard, onGuard]);
  useEffect(() => {
    alive.current = true;
    const beforeUnload = (event: BeforeUnloadEvent) => {
      if (snapshot.current.dirty || submitting.current || snapshot.current.transferBusy) {
        event.preventDefault();
        event.returnValue = '';
      }
    };
    const preventFileNavigation = (event: DragEvent) => {
      if (event.dataTransfer?.types.includes('Files') && !(event.target instanceof HTMLInputElement && event.target.type === 'file')) {
        event.preventDefault();
      }
    };
    window.addEventListener('dragover', preventFileNavigation);
    window.addEventListener('drop', preventFileNavigation);
    window.addEventListener('beforeunload', beforeUnload);
    return () => {
      alive.current = false;
      window.removeEventListener('beforeunload', beforeUnload);
      window.removeEventListener('dragover', preventFileNavigation);
      window.removeEventListener('drop', preventFileNavigation);
      [listRequest, textRequest, searchRequest, metadataRequest].forEach(request => {
        request.current.controller?.abort();
        request.current.sequence++;
      });
    };
  }, []);

  const cancelSearch = () => {
    searchRequest.current.controller?.abort();
    searchRequest.current.sequence++;
    setSearching(false);
    setResults(null);
  };

  const loadDirectory = useCallback(async () => {
    const state = listRequest.current;
    state.controller?.abort();
    const controller = new AbortController();
    state.controller = controller;
    const sequence = ++state.sequence;
    setListing(true);
    setError('');
    try {
      const result = await filesRequest<Directory>(base, `?${new URLSearchParams({ path })}`, 'GET', undefined, controller.signal);
      if (controller.signal.aborted || sequence !== state.sequence) return;
      directoryRef.current = result;
      setDirectory(result);
      setSelected(previous =>
        previous && parentPath(previous.path) === result.path
          ? result.entries.find(entry => entry.path === previous.path) || previous
          : previous,
      );
    } catch (err) {
      if (!controller.signal.aborted && sequence === state.sequence) {
        setDirectory(null);
        setError(failureMessage(err));
      }
    } finally {
      if (!controller.signal.aborted && sequence === state.sequence) setListing(false);
    }
  }, [base, path]);

  useEffect(() => {
    setDirectory(null);
    void loadDirectory();
    return () => {
      listRequest.current.controller?.abort();
      listRequest.current.sequence++;
    };
  }, [loadDirectory]);

  const navigate = (next: string) => {
    if (submitting.current || snapshot.current.operation) return;
    cancelSearch();
    setTreeRevealOverride('');
    setPath(next);
    setSidebarTab('explorer');
    setMobileView('sidebar');
  };

  const viewer = useFileViewer({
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
  });

  const ops = useFileOperations({
    base,
    path,
    writable,
    listing,
    transferBusy,
    selected,
    viewerEntry: viewer.viewerEntry,
    openTarget: viewer.openTarget,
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
    clearEditor: viewer.clearEditor,
    cancelSearch,
    loadDirectory,
  });

  setOperationErrorRef.current = ops.setOperationError;
  snapshot.current = {
    dirty: viewer.dirty,
    operation: !!ops.operation || !!transferRequest,
    transferBusy,
    canEdit: viewer.canEdit,
  };

  const openSearchDirectory = (targetPath: string) => guard(() => {
    viewer.clearEditor();
    setTreeRevealOverride('');
    navigate(targetPath);
  });

  const search = async () => {
    const payload = buildSearchPayload(query, include, includeLogs);
    if (!payload || submitting.current) return;
    setSidebarTab('search');
    const state = searchRequest.current;
    state.controller?.abort();
    const controller = new AbortController();
    state.controller = controller;
    const sequence = ++state.sequence;
    setSearching(true);
    setResults(null);
    setError('');
    try {
      const result = await filesRequest<SearchResults>(base, '/search', 'POST', payload, controller.signal);
      if (!controller.signal.aborted && sequence === state.sequence) setResults(result);
    } catch (err) {
      if (!controller.signal.aborted && sequence === state.sequence) setError(failureMessage(err));
    } finally {
      if (!controller.signal.aborted && sequence === state.sequence) setSearching(false);
    }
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
      setTransferRequest({ mode, sources: clipboard.entries, targetDirectoryPath: targetDirPath });
    };
    const isDestinationSubtree = (candidatePath: string) =>
      targetDirPath === '' ? !candidatePath.includes('/') : pathAffectedByChange(candidatePath, targetDirPath);
    if (
      viewer.dirty &&
      viewer.document &&
      ((mode === 'move' && clipboard.entries.some(source => pathAffectedByChange(viewer.document!.path, source.path))) ||
        isDestinationSubtree(viewer.document.path))
    ) {
      guard(openTransfer);
      return;
    }
    openTransfer();
  };

  const treeActions: FileTreeActionCallbacks = {
    onOpenFile: entry => viewer.openFile(entry),
    onCreateFile: (targetDirPath, targetDirNode) => ops.beginOperation('file', undefined, targetDirPath, targetDirNode),
    onCreateDirectory: (targetDirPath, targetDirNode) => ops.beginOperation('directory', undefined, targetDirPath, targetDirNode),
    onUpload: (targetDirPath, targetDirNode) => ops.beginOperation('upload', undefined, targetDirPath, targetDirNode),
    onRename: entry => ops.beginOperation('rename', entry),
    onDelete: entry => ops.beginOperation('delete', entry),
    onCopy: entries => setClipboard({ mode: 'copy', entries }),
    onCut: entries => setClipboard({ mode: 'move', entries }),
    onPaste: handlePaste,
    onCancelClipboard: () => setClipboard(null),
    onReadOnlyFeedback: message => setNotice(message),
    onErrorDialog: (title, message) => setErrorDialog({ title, message }),
  };

  return (
    <div className="file-manager-host">
      <div
        className="instance-files"
        onKeyDown={event => {
          if (!event.defaultPrevented && viewer.document && (event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'f') {
            event.preventDefault();
            viewer.setEditorSearchOpen(true);
            event.currentTarget.querySelector<HTMLInputElement>('.file-editor-find-input')?.focus();
          }
        }}
      >
        <div {...workspaceProps}>
          {/* Left Column: File Browser */}
          <section
            id={sidebarId}
            className={`file-browser file-sidebar ${mobileView === 'editor' ? 'mobile-hidden' : ''}`}
            aria-label="目录和文件列表"
          >
            <div className="file-sidebar-tabs" aria-label="侧栏视图">
              <button
                type="button"
                aria-pressed={sidebarTab === 'explorer'}
                className={`file-sidebar-tab ${sidebarTab === 'explorer' ? 'is-active' : ''}`}
                onClick={() => { cancelSearch(); setSidebarTab('explorer'); setPage(0); }}
              >
                <Folder size={13} />文件浏览
              </button>
              {(selected || viewer.document) && (
                <button
                  type="button"
                  className="file-sidebar-tab file-mobile-back"
                  onClick={() => setMobileView('editor')}
                  aria-label="返回已打开的文件"
                >
                  编辑器{viewer.dirty ? ' ●' : ''}
                </button>
              )}
              <button
                type="button"
                aria-pressed={sidebarTab === 'search'}
                className={`file-sidebar-tab ${sidebarTab === 'search' ? 'is-active' : ''}`}
                onClick={() => { setSidebarTab('search'); setPage(0); }}
              >
                <Search size={13} />搜索
              </button>
              <PatchToolbar
                key={instanceId}
                instanceId={instanceId}
                writable={serverState === 'STOPPED' && !recoveryNeeded && !effectiveBusy}
                onFinished={() => { setTreeRevision(v => v + 1); void loadDirectory(); }}
              />
            </div>

            {sidebarTab === 'search' && (
              <FileSearchPanel
                query={query}
                include={include}
                includeOpen={includeOpen}
                includeLogs={includeLogs}
                results={results}
                searching={searching}
                busy={busy}
                selectedPath={selected?.path}
                page={page}
                onQueryChange={next => { cancelSearch(); setQuery(next); }}
                onIncludeChange={next => { cancelSearch(); setInclude(next); }}
                onToggleIncludeOpen={() => setIncludeOpen(open => !open)}
                onIncludeLogsChange={checked => { cancelSearch(); setIncludeLogs(checked); }}
                onSearch={() => void search()}
                onCancelToExplorer={() => { cancelSearch(); setSidebarTab('explorer'); setPage(0); }}
                onPageChange={setPage}
                onOpenDirectory={openSearchDirectory}
                onOpenFile={(targetPath, hitLine, targetMode) => viewer.openFile(targetPath, hitLine, targetMode)}
              />
            )}

            <div className="file-tree-pane" style={{ display: sidebarTab === 'explorer' ? 'flex' : 'none' }}>
              <FileTree
                base={base}
                selectedPaths={selectedEntries !== null ? selectedEntries.map(item => item.path) : selected?.path ? [selected.path] : []}
                selectedEntries={selectedEntries !== null ? selectedEntries : selected ? [selected] : []}
                onSelectionChange={setSelectedEntries}
                revealPath={treeRevealOverride || (selected ? (isDirectory(selected) ? selected.path : parentPath(selected.path)) : path)}
                currentPath={path}
                writable={writable}
                busy={effectiveBusy}
                refreshKey={`${treeRevision}:${writable}`}
                clipboard={clipboard}
                onDirectory={next => {
                  if (!submitting.current && !snapshot.current.operation) {
                    setTreeRevealOverride('');
                    setPath(next);
                  }
                }}
                onRefresh={() => { setTreeRevision(v => v + 1); void loadDirectory(); }}
                actions={treeActions}
              />
            </div>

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
                      onClick={() => ops.beginOperation('move', { ...directory, name: path.split('/').pop()!, kind: 'directory' })}
                    >
                      移动 / 重命名
                    </button>
                  )}
                  {directory.capabilities.delete && (
                    <button
                      type="button"
                      className="file-button mc-btn mc-btn-red"
                      disabled={busy}
                      onClick={() => ops.beginOperation('delete', { ...directory, name: path.split('/').pop()!, kind: 'directory' })}
                    >
                      删除空目录
                    </button>
                  )}
                </div>
              )}
          </section>

          {resizeHandle}

          <FilePreviewPane
            base={base}
            mobileHidden={mobileView === 'sidebar'}
            activeEntry={viewer.activeEntry}
            viewerEntry={viewer.viewerEntry}
            selected={selected}
            openTarget={viewer.openTarget}
            viewerMode={viewer.viewerMode}
            viewerSequence={viewer.viewerSequence}
            previewReason={viewer.previewReason}
            document={viewer.document}
            value={viewer.value}
            editing={viewer.editing}
            reading={viewer.reading}
            line={viewer.line}
            dirty={viewer.dirty}
            canEdit={viewer.canEdit}
            writable={writable}
            busy={busy}
            effectiveBusy={effectiveBusy}
            conflict={viewer.conflict}
            serverState={serverState}
            recoveryNeeded={recoveryNeeded}
            editorSearchOpen={viewer.editorSearchOpen}
            imageFit={viewer.imageFit}
            imageDimensions={viewer.imageDimensions}
            nbtResumeSlot={viewer.nbtResumeSlot}
            onMobileBack={() => setMobileView('sidebar')}
            onSelectMode={viewer.handleSelectMode}
            onResetDefault={viewer.handleResetDefault}
            onStartEdit={() => viewer.setEditing(true)}
            onCompare={() => viewer.setCompare(true)}
            onDiscardEdit={() => guard(() => viewer.setEditing(false))}
            onSave={() => void viewer.save()}
            onToggleImageFit={() => viewer.setImageFit(v => !v)}
            onImageDimensions={viewer.setImageDimensions}
            onPreviewFailure={reason => {
              if (textRequest.current.sequence === viewer.imageSequence) viewer.setPreviewReason(reason);
            }}
            onRegisterNbtGuard={registerNbtGuard}
            onNbtSaved={() => { setTreeRevision(v => v + 1); void loadDirectory(); }}
            onNbtReload={slot => { if (viewer.viewerEntry) viewer.openFile(viewer.viewerEntry, 1, 'nbt', slot); }}
            onVerifyServer={() => void viewer.verifyServer()}
            onValueChange={viewer.setValue}
            onToggleEditorSearch={() => viewer.setEditorSearchOpen(open => !open)}
            onOpenEditorSearch={() => viewer.setEditorSearchOpen(true)}
            onCloseEditorSearch={() => viewer.setEditorSearchOpen(false)}
            onDownload={viewer.download}
            onReload={() => viewer.openFile(viewer.activeEntry || viewer.openTarget, 1, viewer.viewerMode)}
            onRetryOpen={target => viewer.openFile(target)}
            onDismiss={viewer.dismissEditor}
          />
        </div>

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

      <FileManagerDialogs
        compare={viewer.compare}
        document={viewer.document}
        value={viewer.value}
        serverCopy={viewer.serverCopy}
        pendingLeave={pendingLeave}
        pendingModeConfirm={viewer.pendingModeConfirm}
        viewerEntry={viewer.viewerEntry}
        errorDialog={errorDialog}
        busy={busy}
        canEdit={viewer.canEdit}
        conflict={viewer.conflict}
        auditWarning={auditWarning}
        error={error}
        onCloseCompare={() => viewer.setCompare(false)}
        onCloseServerCopy={() => viewer.setServerCopy(null)}
        onClosePendingLeave={() => { if (!submitting.current) setPendingLeave(null); }}
        onDiscardAndLeave={() => {
          const next = pendingLeave;
          setPendingLeave(null);
          if (viewer.document) viewer.setValue(editorText(viewer.document));
          viewer.setEditing(false);
          next?.();
        }}
        onSaveAndLeave={() => {
          void (async () => {
            if (await viewer.save()) {
              const next = pendingLeave;
              setPendingLeave(null);
              next?.();
            }
          })();
        }}
        onClosePendingModeConfirm={() => viewer.setPendingModeConfirm(null)}
        onConfirmModeSwitch={mode => {
          viewer.setPendingModeConfirm(null);
          if (viewer.viewerEntry) viewer.openFile(viewer.viewerEntry, 1, mode);
        }}
        onCloseErrorDialog={() => setErrorDialog(null)}
      />

      {ops.operation && (
        <FileOperationDialog
          base={base}
          operation={ops.operation}
          input={ops.input}
          upload={ops.upload}
          progress={ops.progress}
          busy={busy}
          writable={writable}
          operationAllowed={ops.operationAllowed}
          operationError={ops.operationError}
          operationConflict={ops.operationConflict}
          operationOutcome={ops.operationOutcome}
          onInputChange={next => { ops.setInput(next); ops.setOperationError(''); }}
          onUploadChange={file => { ops.setUpload(file); ops.setProgress(0); ops.setOperationError(''); }}
          onRefresh={() => void ops.refreshOperation()}
          onSubmit={() => void ops.submitOperation()}
          onClose={ops.closeOperation}
        />
      )}

      <TransferConfirmDialog
        open={!!transferRequest}
        base={base}
        mode={transferRequest?.mode || 'copy'}
        sources={transferRequest?.sources || []}
        targetDirectoryPath={transferRequest?.targetDirectoryPath || ''}
        writable={writable}
        onClose={() => { if (!transferBusy) setTransferRequest(null); }}
        onBusyChange={setTransferBusy}
        onCompleted={result => {
          const completedMode = transferRequest?.mode;
          const completedSources = transferRequest?.sources || [];
          const destDir = transferRequest?.targetDirectoryPath || '';
          setTransferRequest(null);
          setTransferBusy(false);
          if (result.audit_pending) setAuditWarning('批量操作已提交 · 操作日志待核对');
          if (result.requires_review) setNotice('部分或全部传输结果待核对，已刷新目录；请核对后勿重复提交');
          setClipboard(null);
          setSelected(null);
          setSelectedEntries(null);
          if (completedMode === 'move') {
            setSelectedEntries(prev =>
              prev ? prev.filter(item => !completedSources.some(src => pathAffectedByChange(item.path, src.path))) : null,
            );
          }
          const previewPath = selectedRef.current?.path || viewer.viewerEntry?.path || viewer.openTarget || viewer.document?.path || '';
          const previewInMovedSource =
            completedMode === 'move' &&
            completedSources.some(src => pathAffectedByChange(previewPath, src.path));
          const previewInDestSubtree =
            !!previewPath &&
            (destDir === '' ? !previewPath.includes('/') : pathAffectedByChange(previewPath, destDir));
          if (previewInMovedSource || previewInDestSubtree) viewer.clearEditor();
          cancelSearch();
          setTreeRevealOverride(destDir);
          setTreeRevision(v => v + 1);
          const movedCurrentDir =
            completedMode === 'move'
              ? completedSources.find(src => pathAffectedByChange(path, src.path))
              : undefined;
          if (movedCurrentDir) setPath(destDir || parentPath(movedCurrentDir.path));
          else void loadDirectory();
        }}
      />
    </div>
  );
}
