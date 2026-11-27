import React, { useEffect, useRef, useState } from 'react';
import { ModCatalogDialog } from '../catalog/ModCatalogDialog';
import type { CatalogProvider } from '../catalog/catalog-api';
import type { AdditionPlan, AdditionTask } from './modAdditionsTypes';
import { useAdditionBatch, type InstancePendingRequests } from './additions/useAdditionBatch';
import { useAdditionReadGate } from './additions/useAdditionReadGate';
import type { BatchView } from './additions/batchTypes';
import { isBatchActivePhase, resolveInitialRecoverySeed } from './additions/additionsApi';
import {
  useAdditionPlanPolling,
  type AdditionView,
  type PlanLifecycle,
  type PlanSource,
} from './additions/useAdditionPlanPolling';
import { useAdditionPlanActions } from './additions/useAdditionPlanActions';
import { useAdditionTaskAndBatchSync } from './additions/useAdditionTaskPolling';
import { useManualUpload } from './additions/useManualUpload';
import { AdditionsBatchView } from './additions/AdditionsBatchView';
import { AdditionsPreparingView } from './additions/AdditionsPreparingView';
import { AdditionsPlanView } from './additions/AdditionsPlanView';
import { AdditionsUploadView } from './additions/AdditionsUploadView';
import { AdditionsMenuView } from './additions/AdditionsMenuView';

interface Props {
  instanceId: string;
  mcVersion: string;
  loader: string;
  onClose: () => void;
  /** Visibility only: the owner must keep this dialog mounted with the same key. */
  minimized?: boolean;
  onMinimize: () => void;
  onTaskStarted: (task: AdditionTask) => void;
  initialMode?: 'menu' | 'catalog' | 'upload';
  initialProject?: { provider: CatalogProvider; project_id: string };
  initialRelease?: { provider: CatalogProvider; project_id: string; version_id: string };
  initialTaskId?: string;
  initialBatchId?: string;
  /** Instance-scoped additions invalidation; undefined means no live signal. */
  streamPaused?: boolean;
  taskChangeKey?: string | number;
  batchChangeKey?: string | number;
  onBatchSnapshot?: (batch: BatchView | null) => void;
  initialPendingLocks?: InstancePendingRequests;
  onPendingLocksChange?: (locks: InstancePendingRequests) => void;
}

export const ModAdditionsDialog: React.FC<Props> = ({
  instanceId,
  mcVersion,
  loader,
  onClose,
  minimized = false,
  onMinimize,
  onTaskStarted,
  initialMode = 'menu',
  initialProject,
  initialRelease,
  initialTaskId,
  initialBatchId,
  streamPaused = false,
  taskChangeKey,
  batchChangeKey,
  onBatchSnapshot,
  initialPendingLocks,
  onPendingLocksChange,
}) => {
  const base = `/api/instances/${encodeURIComponent(instanceId)}/mods/additions`;

  // Capture the initial recovery seed ONCE per instance scope mount.
  // Never re-derive dynamically from live in-flight mutation updates in this session!
  const lastSeedInstanceIdRef = useRef<string | null>(null);
  const initialRecoverySeedRef = useRef<{ batchId?: string; hasLocks: boolean }>({ hasLocks: false });
  if (lastSeedInstanceIdRef.current !== instanceId) {
    lastSeedInstanceIdRef.current = instanceId;
    initialRecoverySeedRef.current = resolveInitialRecoverySeed(instanceId, initialBatchId, initialPendingLocks);
  }

  const [view, setView] = useState<AdditionView>(
    initialBatchId || initialRecoverySeedRef.current.hasLocks
      ? 'batch'
      : initialTaskId
      ? 'preparing'
      : initialProject
      ? 'catalog'
      : initialMode,
  );

  // Synchronous guards & cancellation refs
  const busyRef = useRef(false);
  const epoch = useRef(0);
  const mountedRef = useRef(true);
  const abortRef = useRef<AbortController | null>(null);
  const taskReads = useAdditionReadGate(taskChangeKey, streamPaused);
  const planRevisionRef = useRef(0);
  const planPollAbortRef = useRef<AbortController | null>(null);
  const planConflictAbortRef = useRef<AbortController | null>(null);
  const planReads = useAdditionReadGate(taskChangeKey, streamPaused);
  const planReadKey = useRef(planReads.revision);
  const planPollInFlightRef = useRef(false);
  const committingRef = useRef(false);
  const togglingDepsRef = useRef(false);
  const commitLockedRef = useRef(false);
  const planSourceRef = useRef<PlanSource>(null);
  const planRef = useRef<AdditionPlan | null>(null);
  const successfullyLoadedBatchIdRef = useRef<string | null>(null);

  const [catalogOpen, setCatalogOpen] = useState(initialMode === 'catalog' || Boolean(initialProject));
  const [activeTask, setActiveTask] = useState<AdditionTask | null>(null);
  const [prepareError, setPrepareError] = useState('');
  const [retryingTaskRead, setRetryingTaskRead] = useState(false);

  const [plan, setPlan] = useState<AdditionPlan | null>(null);
  const [planLifecycle, setPlanLifecycle] = useState<PlanLifecycle>('ready');
  const [reverifyRequired, setReverifyRequired] = useState(false);
  const [planCheckError, setPlanCheckError] = useState('');
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [togglingDeps, setTogglingDeps] = useState(false);
  const [acknowledgedRisks, setAcknowledgedRisks] = useState<Set<string>>(new Set());
  const [commitError, setCommitError] = useState('');
  const [cancellingPlan, setCancellingPlan] = useState(false);
  const [committing, setCommitting] = useState(false);
  const [commitLocked, setCommitLocked] = useState(false);

  const stopPlanPolling = () => {
    planPollAbortRef.current?.abort();
    planPollAbortRef.current = null;
    planPollInFlightRef.current = false;
    planReads.cancel();
  };

  const transitionToNonReadyPlan = (lifecycle: Exclude<PlanLifecycle, 'ready'>, errorMsg = '') => {
    planRevisionRef.current += 1;
    stopPlanPolling();
    setPlan(null);
    setAcknowledgedRisks(new Set());
    setReverifyRequired(false);
    setPlanCheckError('');
    setPlanLifecycle(lifecycle);
    setCommitError(errorMsg);
    setView('plan');
  };

  const { handleBatchUpdated, pollTask } = useAdditionTaskAndBatchSync({
    base, view, activeTask, commitLocked, taskReads, planReadKey,
    mountedRef, epochRef: epoch, abortRef, commitLockedRef, planSourceRef, planRef, planRevisionRef,
    stopPlanPolling, transitionToNonReadyPlan, onTaskStarted, onClose,
    setView, setActiveTask, setPrepareError, setRetryingTaskRead, setPlan, setPlanLifecycle,
    setReverifyRequired, setPlanCheckError, setAcknowledgedRisks, setCommitError, setNowMs,
  });

  const {
    batch,
    loading: batchLoading,
    actionError: batchActionError,
    inFlightAction: batchInFlightAction,
    unknownPostLocked,
    unknownCancelLocked,
    createBatch,
    loadBatchById,
    selectOptional,
    startAcquisition,
    retryFiles,
    syncModrinth,
    uploadSingleFile,
    cancelBatch,
    resolveUnknownPost,
    setActionError: setBatchActionError,
    stopPolling: stopBatchPolling,
  } = useAdditionBatch({
    instanceId,
    batchChangeKey,
    streamPaused,
    initialPendingLocks,
    onPendingLocksChange,
    onBatchUpdated: handleBatchUpdated,
  });

  const snapshotSink = useRef(onBatchSnapshot);
  useEffect(() => { snapshotSink.current = onBatchSnapshot; }, [onBatchSnapshot]);
  useEffect(() => { snapshotSink.current?.(batch); }, [batch]);

  const isBatchUnknownLocked = unknownPostLocked || unknownCancelLocked;

  const {
    selectedFile,
    uploadProgress,
    uploading,
    uploadError,
    fileInputRef,
    handleFileSelect,
    handleUploadSubmit,
    resetUpload,
    abortUpload,
  } = useManualUpload({
    base, batch, batchInFlightAction, isBatchUnknownLocked, committing, commitLocked, togglingDeps,
    mountedRef, epochRef: epoch, busyRef, committingRef, commitLockedRef, togglingDepsRef, planSourceRef,
    onActiveBatchBlocked: message => {
      setBatchActionError(message);
      setView('batch');
    },
    onUploadTaskStarted: (task, currentEpoch) => {
      stopPlanPolling();
      planRevisionRef.current += 1;
      setPlan(null);
      planRef.current = null;
      planSourceRef.current = 'upload';
      setPlanLifecycle('ready');
      setReverifyRequired(false);
      setPlanCheckError('');
      setPrepareError('');
      onTaskStarted(task);
      setActiveTask(task);
      setView('preparing');
      void pollTask(task.id, currentEpoch);
    },
  });

  useAdditionPlanPolling({
    base, view, plan, activeTaskId: activeTask?.id, cancellingPlan, committing, togglingDeps,
    commitLocked, planCheckError, planReads, planReadKey,
    mountedRef, epochRef: epoch, busyRef, committingRef, togglingDepsRef, commitLockedRef,
    planSourceRef, planRevisionRef, planPollAbortRef, planPollInFlightRef,
    stopPlanPolling, transitionToNonReadyPlan, setActiveTask, setPlan, setPlanLifecycle,
    setAcknowledgedRisks, setReverifyRequired, setPlanCheckError, setCommitError, setNowMs,
  });

  const {
    isBatchPlan,
    isBatchCommitBlocked,
    canCancelPlan,
    handleToggleIncludeDeps,
    handleCancelPlan,
    handleCommit,
  } = useAdditionPlanActions({
    base, plan, planLifecycle, activeTask, batch, batchInFlightAction, isBatchUnknownLocked,
    reverifyRequired, planCheckError, nowMs, togglingDeps, acknowledgedRisks, cancellingPlan,
    committing, commitLocked, mountedRef, epochRef: epoch, busyRef, abortRef, committingRef,
    togglingDepsRef, commitLockedRef, planSourceRef, planRevisionRef, planConflictAbortRef,
    stopPlanPolling, transitionToNonReadyPlan, cancelBatch, onTaskStarted, onClose,
    setActiveTask, setPlan, setPlanLifecycle, setReverifyRequired, setPlanCheckError,
    setAcknowledgedRisks, setCommitError, setTogglingDeps, setCancellingPlan, setCommitting,
    setCommitLocked, setNowMs,
  });

  useEffect(() => {
    epoch.current += 1;
    const currentEpoch = epoch.current;
    mountedRef.current = true;

    if (initialTaskId) {
      setView('preparing');
      void pollTask(initialTaskId, currentEpoch);
    }

    return () => {
      mountedRef.current = false;
      epoch.current += 1;
      abortRef.current?.abort();
      stopPlanPolling();
      planConflictAbortRef.current?.abort();
      abortUpload();
      taskReads.cancel();
      busyRef.current = false;
      committingRef.current = false;
      togglingDepsRef.current = false;
      commitLockedRef.current = false;
    };
  }, [initialTaskId, instanceId]);

  useEffect(() => {
    const seedBatchId = initialRecoverySeedRef.current.batchId;
    if (!seedBatchId) return;

    let active = true;
    if (successfullyLoadedBatchIdRef.current !== seedBatchId) {
      setView('batch');
      stopPlanPolling();
      planSourceRef.current = 'batch';
      void loadBatchById(seedBatchId).then(() => {
        if (active) {
          successfullyLoadedBatchIdRef.current = seedBatchId;
        }
      });
    }

    return () => {
      active = false;
    };
  }, [instanceId, loadBatchById]);

  // Guarded transition to fresh manual upload
  const handleTransitionToUpload = () => {
    const isTaskTerminal = Boolean(
      activeTask && ['succeeded', 'failed', 'cancelled', 'interrupted'].includes(activeTask.status),
    );
    const isTaskActive = Boolean(
      activeTask && !isTaskTerminal && ['queued', 'running'].includes(activeTask.status),
    );

    if (
      commitLockedRef.current || commitLocked || busyRef.current || committingRef.current ||
      committing || uploading || batchInFlightAction !== null || isBatchUnknownLocked || isTaskActive
    ) {
      return;
    }

    if (isBatchActivePhase(batch?.phase)) {
      setBatchActionError('请先完成或取消正在添加的模组，再上传文件');
      setView('batch');
      return;
    }

    planSourceRef.current = null;
    stopBatchPolling();
    epoch.current += 1;
    planRevisionRef.current += 1;
    stopPlanPolling();
    if (planConflictAbortRef.current) {
      planConflictAbortRef.current.abort();
      planConflictAbortRef.current = null;
    }
    taskReads.cancel();
    abortRef.current?.abort();
    abortRef.current = null;

    setActiveTask(null);
    setPrepareError('');
    setPlan(null);
    setPlanLifecycle('ready');
    setReverifyRequired(false);
    setPlanCheckError('');
    setCommitError('');
    setAcknowledgedRisks(new Set());
    resetUpload();
    setView('upload');
  };

  // Community version selected from catalog
  const handleSelectVersion = async (
    target: { provider: CatalogProvider; project_id: string; version_id: string },
    installIntent?: 'world_squaremap',
  ) => {
    if (
      commitLockedRef.current || commitLocked || committingRef.current || committing ||
      busyRef.current || uploading || batchInFlightAction !== null || isBatchUnknownLocked
    ) {
      return;
    }

    if (isBatchActivePhase(batch?.phase)) {
      setBatchActionError('请先完成或取消正在添加的模组，再选其他模组');
      setView('batch');
      return;
    }

    setCatalogOpen(false);
    setView('batch');
    stopPlanPolling();
    planSourceRef.current = 'batch';
    void createBatch(target.provider, target.project_id, target.version_id, installIntent);
  };

  // Consume an explicit world-toolbar click once. Deferring one tick lets a
  // StrictMode probe or a synchronous unmount cancel before issuing the POST.
  const releaseSeed = useRef(
    !initialBatchId && !initialTaskId && !initialRecoverySeedRef.current.hasLocks ? initialRelease : undefined,
  );
  useEffect(() => {
    const seed = releaseSeed.current;
    if (!seed) return;
    const timer = setTimeout(() => {
      releaseSeed.current = undefined;
      void handleSelectVersion(seed, 'world_squaremap');
    }, 0);
    return () => clearTimeout(timer);
  }, []);

  if (view === 'catalog' || catalogOpen) {
    return (
      <ModCatalogDialog
        hidden={minimized}
        onMinimize={onMinimize}
        key={`${instanceId}:${mcVersion}:${loader}:${initialProject ? `${initialProject.provider}:${initialProject.project_id}` : 'browse'}`}
        onClose={() => {
          setCatalogOpen(false);
          if (initialProject) onClose();
          else setView('menu');
        }}
        installContext={{ instanceId, mcVersion, loader, onSelectVersion: handleSelectVersion, initialProject }}
      />
    );
  }

  if (view === 'batch') {
    return (
      <AdditionsBatchView
        minimized={minimized}
        batch={batch}
        batchLoading={batchLoading}
        batchActionError={batchActionError}
        batchInFlightAction={batchInFlightAction}
        isBatchUnknownLocked={isBatchUnknownLocked}
        unknownCancelLocked={unknownCancelLocked}
        onMinimize={onMinimize}
        onClose={onClose}
        onSelectOptional={selectOptional}
        onStartAcquisition={startAcquisition}
        onRetryFiles={retryFiles}
        onSyncModrinth={syncModrinth}
        onUploadSingleFile={uploadSingleFile}
        onCancelBatch={cancelBatch}
        onResolveUnknownPost={resolveUnknownPost}
        onResetToCatalog={() => {
          stopBatchPolling();
          setCatalogOpen(true);
          setView('catalog');
        }}
      />
    );
  }

  if (view === 'preparing') {
    return (
      <AdditionsPreparingView
        minimized={minimized}
        mcVersion={mcVersion}
        loader={loader}
        activeTask={activeTask}
        prepareError={prepareError}
        retryingTaskRead={retryingTaskRead}
        commitLocked={commitLocked}
        onMinimize={onMinimize}
        onClose={onClose}
        onReselect={() => {
          taskReads.cancel();
          abortRef.current?.abort();
          setPrepareError('');
          if (initialProject) {
            setCatalogOpen(true);
            setView('catalog');
          } else {
            setView('menu');
          }
        }}
        onTransitionToUpload={handleTransitionToUpload}
      />
    );
  }

  if (view === 'plan') {
    return (
      <AdditionsPlanView
        minimized={minimized}
        plan={plan}
        planLifecycle={planLifecycle}
        reverifyRequired={reverifyRequired}
        planCheckError={planCheckError}
        nowMs={nowMs}
        togglingDeps={togglingDeps}
        acknowledgedRisks={acknowledgedRisks}
        commitError={commitError}
        cancellingPlan={cancellingPlan}
        committing={committing}
        commitLocked={commitLocked}
        isBatchPlan={isBatchPlan}
        isBatchCommitBlocked={isBatchCommitBlocked}
        canCancelPlan={canCancelPlan}
        batch={batch}
        batchActionError={batchActionError}
        isBatchUnknownLocked={isBatchUnknownLocked}
        unknownCancelLocked={unknownCancelLocked}
        onMinimize={onMinimize}
        onClose={onClose}
        onReselect={() => {
          planRevisionRef.current += 1;
          stopPlanPolling();
          setPlan(null);
          planConflictAbortRef.current?.abort();
          setPlanLifecycle('ready');
          setReverifyRequired(false);
          setPlanCheckError('');
          setCommitError('');
          if (initialProject) {
            setCatalogOpen(true);
            setView('catalog');
          } else {
            setView('menu');
          }
        }}
        onCancelPlan={() => void handleCancelPlan()}
        onCommit={() => void handleCommit()}
        onToggleIncludeDeps={nextInclude => void handleToggleIncludeDeps(nextInclude)}
        onSetRiskChecked={(code, checked) => {
          setAcknowledgedRisks(previous => {
            const next = new Set(previous);
            if (checked) next.add(code);
            else next.delete(code);
            return next;
          });
        }}
        onAcknowledgeReverify={() => {
          setReverifyRequired(false);
          setCommitError('');
        }}
        onResolveUnknownPost={resolveUnknownPost}
      />
    );
  }

  if (view === 'upload') {
    return (
      <AdditionsUploadView
        minimized={minimized}
        selectedFile={selectedFile}
        uploadProgress={uploadProgress}
        uploading={uploading}
        uploadError={uploadError}
        fileInputRef={fileInputRef}
        commitLocked={commitLocked}
        batch={batch}
        batchInFlightAction={batchInFlightAction}
        isBatchUnknownLocked={isBatchUnknownLocked}
        unknownCancelLocked={unknownCancelLocked}
        onMinimize={onMinimize}
        onClose={onClose}
        onBack={() => setView('menu')}
        onOpenBatch={() => setView('batch')}
        onFileSelect={handleFileSelect}
        onUploadSubmit={handleUploadSubmit}
      />
    );
  }

  return (
    <AdditionsMenuView
      minimized={minimized}
      mcVersion={mcVersion}
      loader={loader}
      batch={batch}
      batchInFlightAction={batchInFlightAction}
      isBatchUnknownLocked={isBatchUnknownLocked}
      unknownCancelLocked={unknownCancelLocked}
      onMinimize={onMinimize}
      onClose={onClose}
      onOpenCatalog={() => setView('catalog')}
      onOpenUpload={handleTransitionToUpload}
      onOpenBatch={() => setView('batch')}
    />
  );
};
