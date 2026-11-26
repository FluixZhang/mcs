import React, { useCallback, useEffect, useRef, useState } from 'react';
import { AlertCircle, AlertTriangle, CheckCircle2, Download, ExternalLink, FileUp, Loader2, Package, ShieldAlert, Upload } from 'lucide-react';
import { WorkspaceDialog } from './WorkspaceDialog';
import { NeoForgeVersionRisk, NEOFORGE_VERSION_MISMATCH } from './additions/NeoForgeVersionRisk';
import { ModCatalogDialog } from '../catalog/ModCatalogDialog';
import { useAdditionBatch, type InstancePendingRequests } from './additions/useAdditionBatch';
import { useAdditionReadGate } from './additions/useAdditionReadGate';
import type { BatchView } from './additions/batchTypes';
import { BatchSelectionStage, BatchSelectionFooter, selectionShowsIssue } from './additions/BatchSelectionStage';
import { BatchAcquiringStage } from './additions/BatchAcquiringStage';
import { BatchAwaitingFilesStage } from './additions/BatchAwaitingFilesStage';
import { BatchUnavailableState, BatchUnavailableFooter } from './additions/BatchUnavailableState';
import type { CatalogProvider } from '../catalog/catalog-api';
import { AdditionPlan, AdditionTask, PlanDependency, isTrustedOfficialWebUrl, isCommunityManualDownloadEligible } from './modAdditionsTypes';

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

class ApiError extends Error {
  constructor(message: string, public status?: number) {
    super(message);
  }
}

async function requestJson<T>(url: string, method = 'GET', body?: unknown, signal?: AbortSignal): Promise<T> {
  const response = await fetch(url, {
    method,
    credentials: 'same-origin',
    signal,
    headers: {
      'X-MCS-Request': '1',
      ...(body === undefined ? {} : { 'Content-Type': 'application/json' }),
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (response.status === 204) return undefined as T;
  const value = await response.json().catch(() => null);
  if (!response.ok || !value) {
    throw new ApiError(value?.message || (response.status === 401 ? '请重新登录' : '请求失败'), response.status);
  }
  return value;
}

const safeIconSrc = (url?: string | null) => {
  if (!url) return undefined;
  if (/^\/api\/instances\/[A-Za-z0-9_-]+\/mod-assets\/[A-Za-z0-9._-]+$/.test(url)) return url;
  try {
    const parsed = new URL(url);
    if (['https:', 'http:'].includes(parsed.protocol)) return parsed.href;
  } catch {
    // invalid url
  }
  return undefined;
};

const ModIconSmall: React.FC<{ url?: string | null }> = ({ url }) => {
  const src = safeIconSrc(url);
  return (
    <span aria-hidden="true" className="relative flex h-8 w-8 shrink-0 items-center justify-center overflow-hidden border border-black bg-[#151813] text-[#718465]">
      <Package size={16} />
      {src && <img key={src} src={src} alt="" className="absolute inset-0 h-full w-full object-contain" onError={e => { e.currentTarget.style.display = 'none'; }} />}
    </span>
  );
};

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
  const [batchFooterTarget, setBatchFooterTarget] = useState<HTMLDivElement | null>(null);
  // Capture the initial recovery seed ONCE per instance scope mount.
  // Never re-derive dynamically from live in-flight mutation updates in this session!
  const lastSeedInstanceIdRef = useRef<string | null>(null);
  const initialRecoverySeedRef = useRef<{
    batchId?: string;
    hasLocks: boolean;
  }>({ hasLocks: false });

  if (lastSeedInstanceIdRef.current !== instanceId) {
    lastSeedInstanceIdRef.current = instanceId;
    const isMatchingScope = !initialPendingLocks?.instanceId || initialPendingLocks.instanceId === instanceId;
    const seedHasLocks = Boolean(
      isMatchingScope &&
      (initialPendingLocks?.postRequestId ||
        initialPendingLocks?.cancelRequestId ||
        initialPendingLocks?.postBatchId ||
        initialPendingLocks?.cancelBatchId)
    );
    // Any pending seed strictly prioritizes its own pending scope!
    // If pending locks exist, only load its pending batchId (if any); if it's an unknown create with no batchId,
    // seedBatchId is undefined so we only recover the receipt, never loading unrelated initialBatchId B!
    const pendingBatchId = isMatchingScope
      ? initialPendingLocks?.postBatchId || initialPendingLocks?.cancelBatchId || undefined
      : undefined;
    const seedBatchId = seedHasLocks ? pendingBatchId : initialBatchId;
    initialRecoverySeedRef.current = {
      batchId: seedBatchId,
      hasLocks: seedHasLocks,
    };
  }

  const [view, setView] = useState<'menu' | 'catalog' | 'upload' | 'preparing' | 'plan' | 'batch'>(
    initialBatchId || initialRecoverySeedRef.current.hasLocks
      ? 'batch'
      : initialTaskId
      ? 'preparing'
      : initialProject
      ? 'catalog'
      : initialMode
  );


  // Synchronous guards & cancellation refs
  const busyRef = useRef(false);
  const epoch = useRef(0);
  const mountedRef = useRef(true);
  const abortRef = useRef<AbortController | null>(null);
  const xhrRef = useRef<XMLHttpRequest | null>(null);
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

  // Community catalog context
  const [catalogOpen, setCatalogOpen] = useState(initialMode === 'catalog' || Boolean(initialProject));

  // Prepare & Task polling state
  const [activeTask, setActiveTask] = useState<AdditionTask | null>(null);
  const [prepareError, setPrepareError] = useState('');
  const [retryingTaskRead, setRetryingTaskRead] = useState(false);

  // Plan & Confirmation state
  const [plan, setPlan] = useState<AdditionPlan | null>(null);
  const [planLifecycle, setPlanLifecycle] = useState<'ready' | 'submitted' | 'expired' | 'cancelled' | 'unavailable'>('ready');
  const [reverifyRequired, setReverifyRequired] = useState(false);
  const [planCheckError, setPlanCheckError] = useState('');
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [togglingDeps, setTogglingDeps] = useState(false);
  const [acknowledgedRisks, setAcknowledgedRisks] = useState<Set<string>>(new Set());
  const [commitError, setCommitError] = useState('');
  const [cancellingPlan, setCancellingPlan] = useState(false);
  const [committing, setCommitting] = useState(false);
  const [commitLocked, setCommitLocked] = useState(false);

  // Upload state
  const [selectedFile, setSelectedFile] = useState<File | null>(null);
  const [uploadProgress, setUploadProgress] = useState(0);
  const [uploading, setUploading] = useState(false);
  const [uploadError, setUploadError] = useState('');
  const fileInputRef = useRef<HTMLInputElement>(null);

  const stopPlanPolling = () => {
    planPollAbortRef.current?.abort();
    planPollAbortRef.current = null;
    planPollInFlightRef.current = false;
    planReads.cancel();
  };

  const transitionToNonReadyPlan = (lifecycle: 'submitted' | 'expired' | 'cancelled' | 'unavailable', errorMsg = '') => {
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

  const planSourceRef = useRef<'batch' | 'upload' | null>(null);
  const planRef = useRef<AdditionPlan | null>(null);
  const successfullyLoadedBatchIdRef = useRef<string | null>(null);

  const handleBatchUpdated = useCallback((updatedBatch: BatchView | null) => {
    if (!updatedBatch) {
      // A newly unauthorized/missing batch must not leave its private plan on screen.
      if (planSourceRef.current === 'batch' && view === 'plan') {
        planRef.current = null;
        setPlan(null);
        setAcknowledgedRisks(new Set());
        setView('batch');
      }
      return;
    }
    // 1. If in upload view, or preparing from upload inspect, or legacy upload plan: ignore batch updates!
    if (view === 'upload' || (view === 'preparing' && activeTask?.kind === 'upload_inspect') || planSourceRef.current === 'upload') {
      return;
    }

    // 2. Handle non-ready or terminal batch phases: revoke plan and update lifecycle, but keep view === 'batch'
    // so BatchUnavailableState or batch completion card actually renders!
    const nonReadyPhases = ['submitted', 'completed', 'expired', 'stale', 'cancelled', 'unavailable', 'failed', 'recovery_required'];
    if (nonReadyPhases.includes(updatedBatch.phase)) {
      planRevisionRef.current += 1;
      stopPlanPolling();
      setPlan(null);
      planRef.current = null;
      setAcknowledgedRisks(new Set());
      setReverifyRequired(false);

      if (updatedBatch.phase === 'submitted' || updatedBatch.phase === 'completed') {
        setPlanLifecycle('submitted');
      } else if (updatedBatch.phase === 'expired') {
        setPlanLifecycle('expired');
      } else if (updatedBatch.phase === 'cancelled') {
        setPlanLifecycle('cancelled');
      } else {
        setPlanLifecycle('unavailable');
      }

      // Keep view in 'batch' so that the rich BatchUnavailableState and completion cards render!
      setView('batch');
      return;
    }

    if (view === 'plan' && planSourceRef.current === 'batch' &&
        (updatedBatch.phase !== 'final_review' || !updatedBatch.plan)) {
      planRevisionRef.current += 1;
      planRef.current = null;
      setPlan(null);
      setAcknowledgedRisks(new Set());
      setView('batch');
    }

    // 4. Batch reached final_review with an authoritative plan
    if (updatedBatch.phase === 'final_review' && updatedBatch.plan) {
      if (commitLockedRef.current || commitLocked) {
        setNowMs(Date.now());
        return;
      }
      const newPlan = updatedBatch.plan;
      const currentPlan = planRef.current;

      // Same token & plan_id: do NOT reset acknowledged risks or increment revision every tick!
      if (
        currentPlan &&
        currentPlan.plan_id === newPlan.plan_id &&
        currentPlan.confirmation_token === newPlan.confirmation_token
      ) {
        setPlan(newPlan);
        planRef.current = newPlan;
        setNowMs(Date.now());
        if (view !== 'plan') {
          setView('plan');
        }
        return;
      }

      // Identity or token changed: increment revision, reset risk acknowledgments, require re-verification!
      planRevisionRef.current += 1;
      stopPlanPolling();
      planSourceRef.current = 'batch';
      setPlan(newPlan);
      planRef.current = newPlan;
      setPlanLifecycle('ready');
      setAcknowledgedRisks(new Set());
      setReverifyRequired(Boolean(currentPlan));
      if (currentPlan) {
        setCommitError('安装计划已更新，原风险确认已重置，请重新核对计划内容。');
      } else {
        setCommitError('');
      }
      setView('plan');
    }
  }, [view, commitLocked, activeTask]);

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
      if (xhrRef.current) {
        xhrRef.current.abort();
        xhrRef.current = null;
      }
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

  // Local TTL expiry timer while plan confirmation window is open
  useEffect(() => {
    if (view !== 'plan' || !plan?.expires_at_ms) return;
    const remaining = plan.expires_at_ms - Date.now();
    if (remaining <= 0) {
      setNowMs(Date.now());
      return;
    }
    const timer = setTimeout(() => {
      setNowMs(Date.now());
    }, remaining + 25);
    return () => clearTimeout(timer);
  }, [view, plan?.plan_id, plan?.expires_at_ms]);

  // Bounded single-flight read-only poll while plan confirmation window is open
  useEffect(() => {
    if (
      view !== 'plan' ||
      !plan ||
      planSourceRef.current === 'batch' ||
      !activeTask?.id ||
      cancellingPlan ||
      committing ||
      togglingDeps ||
      commitLocked
    ) {
      stopPlanPolling();
      return;
    }

    const taskId = activeTask.id;
    const expectedEpoch = epoch.current;
    const expectedRevision = planRevisionRef.current;
    const expectedToken = plan.confirmation_token;
    const expectedPlanId = plan.plan_id;
    const planExpiresAt = plan.expires_at_ms ?? null;
    let postExpiryPolls = 0;

    const runPoll = async () => {
      if (
        !mountedRef.current ||
        epoch.current !== expectedEpoch ||
        planRevisionRef.current !== expectedRevision ||
        busyRef.current ||
        committingRef.current ||
        togglingDepsRef.current ||
        commitLockedRef.current ||
        planPollInFlightRef.current
      ) {
        return;
      }

      const observed = planReads.revision;
      planReadKey.current = observed;
      let retry = false;
      planPollInFlightRef.current = true;
      const controller = new AbortController();
      planPollAbortRef.current = controller;
      let timedOut = false;
      const requestTimeoutId = setTimeout(() => {
        timedOut = true;
        controller.abort();
      }, 8000);

      try {
        const latestTask = await requestJson<AdditionTask>(
          `${base}/tasks/${encodeURIComponent(taskId)}`,
          'GET',
          undefined,
          controller.signal
        );

        if (
          controller.signal.aborted ||
          planPollAbortRef.current !== controller ||
          !mountedRef.current ||
          epoch.current !== expectedEpoch ||
          planRevisionRef.current !== expectedRevision ||
          busyRef.current ||
          committingRef.current ||
          togglingDepsRef.current ||
          commitLockedRef.current
        ) {
          return;
        }

        setPlanCheckError('');
        setActiveTask(latestTask);
        setNowMs(Date.now());

        if (latestTask.phase === 'plan_submitted') {
          transitionToNonReadyPlan('submitted');
          return;
        }
        if (latestTask.phase === 'plan_expired') {
          transitionToNonReadyPlan('expired', latestTask.error || '');
          return;
        }
        if (latestTask.phase === 'plan_cancelled') {
          transitionToNonReadyPlan('cancelled', '计划已取消。');
          return;
        }
        if (
          latestTask.phase === 'plan_unavailable' ||
          latestTask.status !== 'succeeded' ||
          latestTask.phase !== 'plan_ready' ||
          !latestTask.plan
        ) {
          transitionToNonReadyPlan('unavailable', latestTask.error || '');
          return;
        }

        if (
          latestTask.plan.confirmation_token !== expectedToken ||
          latestTask.plan.plan_id !== expectedPlanId
        ) {
          planRevisionRef.current += 1;
          setPlan(latestTask.plan);
          setPlanLifecycle('ready');
          setAcknowledgedRisks(new Set());
          setReverifyRequired(true);
          setCommitError('安装计划已在其他窗口更新，已清空原风险勾选，请重新核对计划内容后再确认。');
          return;
        }
      } catch (err) {
        if (
          (!timedOut && controller.signal.aborted) ||
          planPollAbortRef.current !== controller ||
          !mountedRef.current ||
          epoch.current !== expectedEpoch ||
          planRevisionRef.current !== expectedRevision ||
          busyRef.current ||
          committingRef.current ||
          togglingDepsRef.current ||
          commitLockedRef.current
        ) {
          return;
        }
        if (err instanceof ApiError && err.status === 410) {
          transitionToNonReadyPlan('expired', err.message || '该安装计划已超过有效期，已清除失效计划，请重新选择。');
          return;
        }
        if (err instanceof ApiError && (err.status === 404 || err.status === 409)) {
          transitionToNonReadyPlan('unavailable', err.message || '当前安装计划已不存在或已失效，请重新选择。');
          return;
        }
        retry = true;
        setPlanCheckError('状态核对暂不可用，请稍候或检查网络连接；核对恢复前已暂停提交确认。');
      } finally {
        clearTimeout(requestTimeoutId);
        if (planPollAbortRef.current === controller) {
          planPollAbortRef.current = null;
          planPollInFlightRef.current = false;
          if (
            (timedOut || !controller.signal.aborted) &&
            mountedRef.current &&
            epoch.current === expectedEpoch &&
            planRevisionRef.current === expectedRevision &&
            !busyRef.current &&
            !committingRef.current &&
            !togglingDepsRef.current &&
            !commitLockedRef.current
          ) {
            if (planExpiresAt != null && Date.now() >= planExpiresAt) {
              postExpiryPolls += 1;
              const delay = postExpiryPolls <= 3 ? 1500 : undefined;
              planReads.wait(observed, runPoll, delay, delay);
            } else {
              planReads.wait(observed, runPoll, 3000, retry ? 3000 : planExpiresAt == null ? undefined : planExpiresAt - Date.now() + 25);
            }
          }
        }
      }
    };

    planReads.wait(planReadKey.current, runPoll, 3000, planCheckError ? 0 : planExpiresAt == null ? undefined : planExpiresAt - Date.now() + 25);
    return () => stopPlanPolling();
  }, [view, plan?.plan_id, plan?.confirmation_token, plan?.expires_at_ms, activeTask?.id, cancellingPlan, committing, togglingDeps, commitLocked, base]);

  // Poll task until plan_ready or terminal
  const pollTask = async (taskId: string, expectedEpoch: number) => {
    if (!mountedRef.current || epoch.current !== expectedEpoch) return;

    if (taskReads.deferIfPaused(() => void pollTask(taskId, expectedEpoch))) return;
    const observed = taskReads.revision;
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;

    try {
      const task = await requestJson<AdditionTask>(`${base}/tasks/${encodeURIComponent(taskId)}`, 'GET', undefined,
        AbortSignal.any([controller.signal, AbortSignal.timeout(10000)]));
      if (!mountedRef.current || epoch.current !== expectedEpoch) return;
      setPrepareError('');
      setRetryingTaskRead(false);
      setActiveTask(task);
      setNowMs(Date.now());
      if (task.kind === 'upload_inspect') {
        planSourceRef.current = 'upload';
      }

      if (task.status === 'failed' || task.status === 'cancelled' || task.status === 'interrupted') {
        setPrepareError(task.error || '任务处理失败，请查看任务日志');
        return;
      }

      if (task.phase === 'plan_submitted') {
        transitionToNonReadyPlan('submitted');
        return;
      }

      if (task.phase === 'plan_expired') {
        transitionToNonReadyPlan('expired', task.error || '');
        return;
      }

      if (task.phase === 'plan_cancelled') {
        transitionToNonReadyPlan('cancelled', '计划已取消。');
        return;
      }
      if (task.phase === 'plan_unavailable') {
        transitionToNonReadyPlan('unavailable', task.error || '');
        return;
      }

      if (task.status === 'succeeded' && task.phase === 'plan_ready') {
        if (!task.plan) {
          transitionToNonReadyPlan('unavailable', task.error || '当前安装计划已失效或不可用，请重新选择。');
          return;
        }
        if (task.kind === 'upload_inspect') {
          planSourceRef.current = 'upload';
        }
        planRevisionRef.current += 1;
        planReadKey.current = observed;
        setPlan(task.plan);
        planRef.current = task.plan;
        setPlanLifecycle('ready');
        setReverifyRequired(false);
        setPlanCheckError('');
        setAcknowledgedRisks(new Set());
        setCommitError('');
        setView('plan');
        return;
      }

      if (task.status === 'succeeded' && !task.plan) {
        if (task.kind === 'install' || task.kind === 'recovery_accept') {
          onTaskStarted(task);
          onClose();
          return;
        }
        transitionToNonReadyPlan('unavailable', task.error || '当前安装计划已失效，请重新选择。');
        return;
      }

      if (task.status === 'running' || task.status === 'queued') {
        taskReads.wait(observed, () => void pollTask(taskId, expectedEpoch), 1500);
      }
    } catch (err) {
      if (!mountedRef.current || epoch.current !== expectedEpoch || controller.signal.aborted) return;
      setPrepareError(err instanceof Error ? err.message : '无法获取任务状态');
      const retry = !(err instanceof ApiError && [401, 403, 404, 410].includes(err.status ?? 0));
      setRetryingTaskRead(retry);
      if (retry) {
        taskReads.wait(observed, () => void pollTask(taskId, expectedEpoch), 4000, 4000);
      }
    }
  };

  // Guarded transition to fresh manual upload
  const handleTransitionToUpload = () => {
    // Reject transition if there is an active queued/running task (closing is not cancelling)
    // Status is authoritative: terminal tasks (succeeded/failed/cancelled/interrupted) are never active,
    // and historical phase/cancel_requested residues must not override terminal status.
    const isTaskTerminal = Boolean(
      activeTask && ['succeeded', 'failed', 'cancelled', 'interrupted'].includes(activeTask.status)
    );
    const isTaskActive = Boolean(
      activeTask && !isTaskTerminal && ['queued', 'running'].includes(activeTask.status)
    );

    // Synchronous guards: never allow transitioning if locked by unknown commit/POST,
    // or if a request or upload is actively in flight, or if an active task is running/draining
    if (
      commitLockedRef.current ||
      commitLocked ||
      busyRef.current ||
      committingRef.current ||
      committing ||
      uploading ||
      batchInFlightAction !== null ||
      isBatchUnknownLocked ||
      isTaskActive
    ) {
      return;
    }

    if (
      batch &&
      ['resolving_metadata', 'selection_ready', 'acquiring', 'awaiting_files', 'inspecting', 'final_review'].includes(batch.phase)
    ) {
      setBatchActionError('请先完成或取消正在添加的模组，再上传文件');
      setView('batch');
      return;
    }

    // Invalidate plan source
    planSourceRef.current = null;
    stopBatchPolling();

    // Invalidate in-flight task polling by incrementing epoch
    epoch.current += 1;

    // Invalidate and cancel any in-flight prepare or plan polling & conflicts
    planRevisionRef.current += 1;
    stopPlanPolling();
    if (planConflictAbortRef.current) {
      planConflictAbortRef.current.abort();
      planConflictAbortRef.current = null;
    }
    taskReads.cancel();
    abortRef.current?.abort();
    abortRef.current = null;

    // Reset community task / guidance / plan states
    setActiveTask(null);
    setPrepareError('');
    setPlan(null);
    setPlanLifecycle('ready');
    setReverifyRequired(false);
    setPlanCheckError('');
    setCommitError('');
    setAcknowledgedRisks(new Set());

    // Reset old upload states & file picker
    setSelectedFile(null);
    setUploadError('');
    setUploadProgress(0);
    if (fileInputRef.current) {
      fileInputRef.current.value = '';
    }

    // Switch view to upload
    setView('upload');
  };
  // 1. Community version selected from catalog
  const handleSelectVersion = async (target: { provider: CatalogProvider; project_id: string; version_id: string }, installIntent?: 'world_squaremap') => {
    if (
      commitLockedRef.current ||
      commitLocked ||
      committingRef.current ||
      committing ||
      busyRef.current ||
      uploading ||
      batchInFlightAction !== null ||
      isBatchUnknownLocked
    ) {
      return;
    }

    if (
      batch &&
      ['resolving_metadata', 'selection_ready', 'acquiring', 'awaiting_files', 'inspecting', 'final_review'].includes(batch.phase)
    ) {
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
  const releaseSeed = useRef(!initialBatchId && !initialTaskId && !initialRecoverySeedRef.current.hasLocks ? initialRelease : undefined);
  useEffect(() => {
    const seed = releaseSeed.current;
    if (!seed) return;
    const timer = setTimeout(() => { releaseSeed.current = undefined; void handleSelectVersion(seed, 'world_squaremap'); }, 0);
    return () => clearTimeout(timer);
  }, []);
  // 2. Upload file selected
  const handleUploadSubmit = () => {
    if (
      !selectedFile ||
      busyRef.current ||
      uploading ||
      committingRef.current ||
      committing ||
      commitLockedRef.current ||
      commitLocked ||
      togglingDepsRef.current ||
      togglingDeps ||
      isBatchUnknownLocked ||
      batchInFlightAction !== null
    ) {
      return;
    }

    if (
      batch &&
      ['resolving_metadata', 'selection_ready', 'acquiring', 'awaiting_files', 'inspecting', 'final_review'].includes(batch.phase)
    ) {
      setBatchActionError('请先完成或取消正在添加的模组，再上传文件');
      setView('batch');
      return;
    }

    busyRef.current = true;
    planSourceRef.current = 'upload';
    const currentEpoch = epoch.current;

    setUploading(true);
    setUploadError('');
    setUploadProgress(0);

    if (xhrRef.current) {
      xhrRef.current.abort();
    }
    const xhr = new XMLHttpRequest();
    xhrRef.current = xhr;
    xhr.open('POST', `${base}/upload`);
    xhr.withCredentials = true;
    xhr.setRequestHeader('X-MCS-Request', '1');

    xhr.upload.onprogress = event => {
      if (event.lengthComputable && mountedRef.current && epoch.current === currentEpoch) {
        setUploadProgress(Math.round((event.loaded / event.total) * 100));
      }
    };

    xhr.onload = () => {
      if (!mountedRef.current || epoch.current !== currentEpoch) return;
      busyRef.current = false;
      setUploading(false);

      if (xhr.status < 200 || xhr.status >= 300) {
        let msg = '上传检验未确认';
        try {
          const body = JSON.parse(xhr.responseText);
          if (body?.message) msg = body.message;
        } catch { /* unknown outcome */ }
        setUploadError(`${msg}（服务端可能已接收并启动任务，请检查任务状态，切勿盲目重复上传）`);
        return;
      }

      try {
        const task: AdditionTask = JSON.parse(xhr.responseText);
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
      } catch {
        setUploadError('响应解析失败，但后台可能已接收并启动检查任务，请查看任务状态，切勿重复上传');
      }
    };

    xhr.onerror = () => {
      if (!mountedRef.current || epoch.current !== currentEpoch) return;
      busyRef.current = false;
      setUploading(false);
      setUploadError('网络连接中断，操作结果待核实（服务端可能已收完并启动检验任务，请检查任务状态，切勿盲目重复提交）');
    };

    xhr.onabort = () => {
      if (!mountedRef.current || epoch.current !== currentEpoch) return;
      busyRef.current = false;
      setUploading(false);
    };

    const formData = new FormData();
    formData.append('file', selectedFile);
    xhr.send(formData);
  };

  const handleConflictInvalidation = (err: ApiError, currentEpoch: number) => {
    const msg = err.message || '';
    const lower = msg.toLowerCase();
    if (msg.includes('已提交') || lower.includes('committed') || lower.includes('submitted')) {
      transitionToNonReadyPlan('submitted');
    } else if (err.status === 410 || msg.includes('过期') || lower.includes('expired')) {
      transitionToNonReadyPlan('expired', msg || '安装计划已超过有效期，已清除失效计划，请重新选择。');
    } else {
      transitionToNonReadyPlan('unavailable', msg || '安装计划已失效或环境已变化，已清除失效计划，请重新选择。');
    }
    if (activeTask?.id) {
      const checkRev = planRevisionRef.current;
      const controller = new AbortController();
      planConflictAbortRef.current?.abort();
      planConflictAbortRef.current = controller;
      const timeout = setTimeout(() => controller.abort(), 8000);
      void requestJson<AdditionTask>(`${base}/tasks/${encodeURIComponent(activeTask.id)}`, 'GET', undefined, controller.signal)
        .then(latest => {
          if (
            controller.signal.aborted ||
            planConflictAbortRef.current !== controller ||
            !mountedRef.current ||
            epoch.current !== currentEpoch ||
            planRevisionRef.current !== checkRev ||
            busyRef.current ||
            committingRef.current ||
            togglingDepsRef.current ||
            commitLockedRef.current
          ) {
            return;
          }
          setActiveTask(latest);
          if (latest.phase === 'plan_submitted') {
            setPlanLifecycle('submitted');
            setCommitError('');
          } else if (latest.phase === 'plan_expired') {
            setPlanLifecycle('expired');
          } else if (latest.phase === 'plan_cancelled') {
            setPlanLifecycle('cancelled');
          } else if (latest.phase === 'plan_unavailable') {
            setPlanLifecycle('unavailable');
          }
        })
        .catch(() => {
          // Ignore read-only check failure
        })
        .finally(() => {
          clearTimeout(timeout);
          if (planConflictAbortRef.current === controller) {
            planConflictAbortRef.current = null;
          }
        });
    }
  };

  // 3. Toggle include_dependencies in plan
  const handleToggleIncludeDeps = async (nextInclude: boolean) => {
    if (planSourceRef.current === 'batch') {
      return;
    }
    if (
      !plan ||
      busyRef.current ||
      togglingDeps ||
      committing ||
      commitLocked ||
      Boolean(planCheckError) ||
      Boolean(plan.expires_at_ms && Date.now() >= plan.expires_at_ms)
    ) {
      return;
    }
    busyRef.current = true;
    togglingDepsRef.current = true;
    planRevisionRef.current += 1;
    stopPlanPolling();
    const currentEpoch = epoch.current;

    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;

    setTogglingDeps(true);
    setCommitError('');
    try {
      const updatedPlan = await requestJson<AdditionPlan>(`${base}/plans/${encodeURIComponent(plan.plan_id)}/select`, 'POST', {
        include_dependencies: nextInclude,
      }, controller.signal);

      if (!mountedRef.current || epoch.current !== currentEpoch) return;
      planRevisionRef.current += 1;
      setPlan(updatedPlan);
      setPlanLifecycle('ready');
      setReverifyRequired(false);
      setPlanCheckError('');
      setAcknowledgedRisks(new Set());
      setNowMs(Date.now());
    } catch (err) {
      if (!mountedRef.current || epoch.current !== currentEpoch || controller.signal.aborted) return;
      if (err instanceof ApiError && (err.status === 409 || err.status === 410)) {
        busyRef.current = false;
        togglingDepsRef.current = false;
        setTogglingDeps(false);
        handleConflictInvalidation(err, currentEpoch);
      } else {
        setCommitError(err instanceof Error ? err.message : '更新依赖选择失败');
      }
    } finally {
      if (mountedRef.current && epoch.current === currentEpoch) {
        busyRef.current = false;
        togglingDepsRef.current = false;
        setTogglingDeps(false);
      }
    }
  };

  // Batch cancellation is a receipted mutation; a standalone plan belongs to
  // its preparation task and uses the existing bodyless task cancellation API.
  const batchReviewMatches = Boolean(plan && batch?.phase === 'final_review' &&
    batch.plan?.plan_id === plan.plan_id && batch.plan.confirmation_token === plan.confirmation_token);
  const isBatchPlan = planSourceRef.current === 'batch';
  const isBatchCommitBlocked = isBatchPlan &&
    (!batchReviewMatches || !batch?.capabilities.can_commit || batch.cancel_requested || batchInFlightAction !== null);
  const canCancelPlan = Boolean(plan && planLifecycle === 'ready' && !committing && !commitLocked &&
    !togglingDeps && !cancellingPlan && !isBatchUnknownLocked && !planCheckError && !batchInFlightAction &&
    (!plan.expires_at_ms || nowMs < plan.expires_at_ms) && (isBatchPlan
      ? batchReviewMatches && batch?.capabilities.can_cancel && !batch.cancel_requested
      : activeTask?.phase === 'plan_ready' && !activeTask.cancel_requested));
  const handleCancelPlan = async () => {
    if (!canCancelPlan || !plan || busyRef.current || (plan.expires_at_ms && Date.now() >= plan.expires_at_ms)) return;
    const currentEpoch = epoch.current;
    busyRef.current = true;
    setCancellingPlan(true);
    setCommitError('');
    try {
      if (isBatchPlan) {
        await cancelBatch();
        return;
      }
      if (!activeTask) return;
      planRevisionRef.current += 1;
      stopPlanPolling();
      const controller = new AbortController();
      abortRef.current = controller;
      const timer = setTimeout(() => controller.abort(), 10000);
      try {
        const receipt = await requestJson<{ id: string; cancelled: boolean }>(
          `${base}/tasks/${encodeURIComponent(activeTask.id)}/cancel`, 'POST', undefined, controller.signal
        );
        if (!mountedRef.current || currentEpoch !== epoch.current) return;
        if (receipt.id !== activeTask.id || receipt.cancelled !== true) throw new Error('未收到取消确认');
        transitionToNonReadyPlan('cancelled', '计划已取消，未开始安装。');
      } finally {
        clearTimeout(timer);
      }
    } catch (err) {
      if (!mountedRef.current || currentEpoch !== epoch.current) return;
      // A lost response or concurrent commit is not proof of cancellation.
      // Resume read-only plan polling before allowing another write.
      setPlanCheckError('取消结果待核实，正在核对服务端状态。');
      setCommitError(err instanceof Error ? err.message : '未收到取消确认');
    } finally {
      if (mountedRef.current && currentEpoch === epoch.current) {
        busyRef.current = false;
        setCancellingPlan(false);
      }
    }
  };

  // 4. Commit plan
  const handleCommit = async () => {

    if (
      !plan ||
      busyRef.current ||
      committing ||
      commitLocked ||
      isBatchUnknownLocked ||
      isBatchCommitBlocked ||
      plan.blockers.length > 0 ||
      plan.squaremap_config?.action === 'blocked' ||
      reverifyRequired ||
      Boolean(planCheckError)
    ) {
      return;
    }

    // Local TTL only disables confirmation without fabricating unconsumed expiry
    if (plan.expires_at_ms && Date.now() >= plan.expires_at_ms) {
      setNowMs(Date.now());
      return;
    }

    // Check all risks acknowledged
    if (plan.risks.some(r => !acknowledgedRisks.has(r.code))) {
      setCommitError('请先确认全部风险');
      return;
    }

    busyRef.current = true;
    committingRef.current = true;
    planRevisionRef.current += 1;
    stopPlanPolling();
    const currentEpoch = epoch.current;

    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;

    setCommitting(true);
    setCommitError('');

    try {
      const task = await requestJson<AdditionTask>(`${base}/commit`, 'POST', {
        plan_id: plan.plan_id,
        confirmation_token: plan.confirmation_token,
        acknowledge_risks: Array.from(acknowledgedRisks),
      }, controller.signal);

      if (!mountedRef.current || epoch.current !== currentEpoch) return;
      onTaskStarted(task);
      onClose();
    } catch (err) {
      if (!mountedRef.current || epoch.current !== currentEpoch) return;

      if (err instanceof ApiError && (err.status === 409 || err.status === 410)) {
        // Plan expired, invalidated, or already submitted in another tab
        busyRef.current = false;
        committingRef.current = false;
        setCommitting(false);
        handleConflictInvalidation(err, currentEpoch);
      } else {
        // Unknown outcome (network error, 5xx, or parse failure):
        // Lock duplicate submit to avoid blindly re-submitting!
        planRevisionRef.current += 1;
        stopPlanPolling();
        setPlan(null);
        committingRef.current = false;
        setCommitting(false);
        commitLockedRef.current = true;
        setCommitLocked(true);
        setCommitError(`提交结果待核实（${err instanceof Error ? err.message : '网络或服务异常'}）。为防重复操作已锁定提交，请前往任务日志查看实际处理状态。`);
      }
    }
  };

  // Catalog view (reuses ModCatalogDialog)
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
        installContext={{
          instanceId,
          mcVersion,
          loader,
          onSelectVersion: handleSelectVersion,
          initialProject,
        }}
      />
    );
  }

  // Batch workflow view (v2 selection, download, manual files, inspection)
  if (view === 'batch') {
    const batchPhaseTitle = () => {
      if (!batch) return '添加模组';
      switch (batch.phase) {
        case 'resolving_metadata': return '检查前置模组';
        case 'selection_ready': return '选择前置模组';
        case 'acquiring': return '下载模组';
        case 'awaiting_files': return '补齐模组文件';
        case 'inspecting': return '检查模组文件';
        case 'final_review': return '确认安装';
        case 'submitted': return '已提交安装';
        case 'completed': return '添加结果';
        case 'expired': return '本次添加已过期';
        case 'stale': return '服务器环境已变化';
        case 'cancelled': return '已取消添加';
        case 'recovery_required': return '请先恢复实例';
        case 'unavailable':
        default: return '添加模组';
      }
    };

    const isDynamic = Boolean(batch && ['resolving_metadata', 'acquiring', 'inspecting'].includes(batch.phase));
    const isUnavailable = Boolean(batch && ['unavailable', 'expired', 'stale', 'cancelled', 'failed', 'recovery_required'].includes(batch.phase));
    const resumableBatch = batch ? !isUnavailable && !['submitted', 'completed'].includes(batch.phase)
      : batchLoading || batchInFlightAction !== null || isBatchUnknownLocked;

    return (
      <WorkspaceDialog
        hidden={minimized}
        onMinimize={resumableBatch ? onMinimize : undefined}
        title={batchPhaseTitle()}
        minimizeOnly={resumableBatch}
        wide={batch?.phase === 'selection_ready' || batch?.phase === 'awaiting_files'}
        compact={!batch || isDynamic}
        onClose={onClose}
        footer={
          <div className="flex w-full flex-wrap items-center justify-end gap-3 text-xs text-[#8e9988]">
            <div className="flex items-center gap-2 empty:hidden">
              {batch && batch.capabilities.can_cancel && ['selection_ready', 'resolving_metadata', 'acquiring', 'inspecting'].includes(batch.phase) && (
                <button
                  type="button"
                  disabled={batchInFlightAction === 'cancel' || isBatchUnknownLocked}
                  onClick={cancelBatch}
                  className="ui-btn mc-btn mc-btn-gray text-[#e07a5f] hover:text-white"
                >
                  {batchInFlightAction === 'cancel' ? '正在取消…' : batch.phase === 'acquiring' ? '取消下载' : '取消添加'}
                </button>
              )}
            </div>
            {!isUnavailable && <div className="flex justify-end flex-wrap items-center gap-2 empty:hidden">
              {/* Keep cancellation in the upload stage so it can stop its local sequential queue immediately. */}
              {batch?.phase === 'awaiting_files' && <div className="flex justify-end flex-wrap gap-2 empty:hidden" ref={setBatchFooterTarget} />}
              {!resumableBatch && (
                <button type="button" onClick={onClose} className="ui-btn mc-btn mc-btn-gray">关闭</button>
              )}
            </div>}
            {batch?.phase === 'selection_ready' && <BatchSelectionFooter batch={batch} onConfirmAcquire={startAcquisition} isSubmitting={batchInFlightAction !== null || isBatchUnknownLocked} />}
            {batch && isUnavailable && <BatchUnavailableFooter batch={batch} onClose={onClose} onReset={() => {
              stopBatchPolling();
              setCatalogOpen(true);
              setView('catalog');
            }} />}
          </div>
        }
      >
        <div className="space-y-4">
          {isBatchUnknownLocked && (
            <div
              role="alert"
              className="border-2 border-[#802f2f] bg-[#291414] p-3 text-[#f09c9c] flex flex-wrap items-center justify-between gap-3"
            >
              <div className="flex items-center gap-2">
                <AlertTriangle size={16} className="shrink-0 text-[#f7adad]" />
                <span>
                  {unknownCancelLocked ? '取消请求' : '上一次操作'}的结果尚未确认。请先核实状态。
                </span>
              </div>
              <button
                type="button"
                onClick={resolveUnknownPost}
                className="mc-btn mc-btn-green !px-3 !py-1 text-xs font-bold shrink-0"
              >
                核实状态
              </button>
            </div>
          )}
          {batchLoading && !batch && (
            <div className="flex items-center gap-3 py-6 text-xs text-[#cad8c2]">
              <Loader2 size={20} className="animate-spin text-[#87cf69]" />
              <span>正在读取模组信息…</span>
            </div>
          )}

          {batchActionError && !selectionShowsIssue(batch, batchActionError) && (
            <div role="alert" className="border border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a]">
              {batchActionError}
            </div>
          )}

          {batch && batch.phase === 'resolving_metadata' && (
            <div className="flex items-center gap-3 py-6 text-xs text-[#cad8c2]">
              <Loader2 size={18} className="animate-spin text-[#5fd4f0]" />
              <span className="font-semibold text-sm text-[#e5c158]">正在查找前置模组…</span>
            </div>
          )}

          {batch && batch.phase === 'selection_ready' && (
            <BatchSelectionStage
              batch={batch}
              onToggleOptional={selectOptional}
              isSubmitting={batchInFlightAction !== null || isBatchUnknownLocked}
            />
          )}

          {batch && batch.phase === 'acquiring' && (
            <BatchAcquiringStage
              batch={batch}
            />
          )}

          {batch && batch.phase === 'awaiting_files' && (
            <BatchAwaitingFilesStage
              batch={batch}
              footerTarget={batchFooterTarget}
              onUploadFile={uploadSingleFile}
              onSyncModrinth={syncModrinth}
              onRetryFiles={retryFiles}
              onCancel={cancelBatch}
              isCancelling={batchInFlightAction === 'cancel'}
              inFlightAction={batchInFlightAction}
              unknownPostLocked={isBatchUnknownLocked}
            />
          )}

          {batch && batch.phase === 'inspecting' && (
            <div className="flex items-center gap-3 py-6 text-xs text-[#cad8c2]">
              <Loader2 size={20} className="animate-spin text-[#87cf69]" />
              <div>
                <div className="font-bold text-sm text-[#e5c158]">正在检查下载的文件…</div>
                <div className="text-[11px] text-[#8e9988] mt-1">
                  检查完成后即可查看安装内容。
                </div>
              </div>
            </div>
          )}

          {batch && (batch.phase === 'submitted' || batch.phase === 'completed') && (
            <div className="space-y-4 py-3 text-xs">
              <div role="status" className="border-2 border-[#3f6b32] bg-[#182316] p-4 text-xs text-[#c8edb6] space-y-2.5">
                <div className="flex items-center gap-2 font-bold text-sm text-[#9bd983]">
                  <CheckCircle2 size={18} className="shrink-0" />
                  <span>{batch.phase === 'completed' ? '处理完成' : '已提交安装'}</span>
                </div>
                <p className="leading-5 text-[11px] text-[#bdc7b7]">
                  {batch.phase === 'completed'
                    ? batch.changed_files && batch.changed_files.length > 0
                      ? '模组文件已放入服务器的 mods 目录。'
                      : batch.issues.some(i => i.code === 'already_satisfied')
                      ? '无需新增文件；未执行安装。'
                      : '没有文件改动。'
                    : '安装已在后台开始，可在任务列表查看结果。'}
                </p>

                {batch.changed_files && batch.changed_files.length > 0 && (
                  <div className="border border-[#2d4d24] bg-[#141d12] p-2.5 space-y-1">
                    <div className="font-bold text-[#87cf69]">实际写入文件：</div>
                    <div className="font-mono-code text-[11px] text-[#a4bd9b]">
                      {batch.changed_files.join('、')}
                    </div>
                  </div>
                )}

                {batch.refresh_error && (
                  <div className="border border-[#685333] bg-[#2b251a] p-2.5 text-[#ebd29a] space-y-1">
                    <div className="font-bold text-[#f2bf79]">前置检查未完成</div>
                    <div className="text-[11px] text-[#dec38c]">{batch.refresh_error}</div>
                    <div className="text-[10px] text-[#8e9988]">文件已就绪，但后续分析未完成。可稍后在模组管理点击“模组信息分析”。</div>
                  </div>
                )}

                {batch.issues.length > 0 && (
                  <div className="border-t border-[#2d4d24] pt-2 space-y-1 text-[11px]">
                    <div className="font-bold text-[#9bd983]">提示</div>
                    <ul className="list-disc pl-5 space-y-0.5 text-[#a4bd9b]">
                      {batch.issues.map((issue, idx) => (
                        <li key={idx}>{issue.message}</li>
                      ))}
                    </ul>
                  </div>
                )}
              </div>

            </div>
          )}

          {batch && ['unavailable', 'expired', 'stale', 'cancelled', 'failed', 'recovery_required'].includes(batch.phase) && (
            <BatchUnavailableState batch={batch} />
          )}
        </div>
      </WorkspaceDialog>
    );
  }

  // Preparing view (task polling progress)
  if (view === 'preparing') {
    const additionPhaseText = (task?: AdditionTask | null) => {
      if (!task) return '正在检查模组与依赖…';
      if (task.status === 'failed') return '准备失败';
      if (task.status === 'cancelled') return '已取消';
      if (task.status === 'interrupted') return '已中断';
      if (task.status === 'succeeded') {
        if (task.phase === 'plan_submitted') return '已提交安装';
        if (task.phase === 'plan_expired') return '计划已过期';
        if (task.phase === 'plan_cancelled') return '计划已取消';
        if (task.phase === 'plan_unavailable') return '计划已失效';
        return task.phase === 'plan_ready' ? '安装计划已就绪' : '已完成';
      }
      if (task.phase === 'draining_mod_scan' || (task.cancel_requested && task.phase === 'waiting_mod_scan')) {
        return '正在取消，等待扫描结束…';
      }
      if (task.cancel_requested) {
        return '正在取消…';
      }
      switch (task.phase) {
        case 'receiving_upload': return '正在接收上传模组文件…';
        case 'waiting_mod_scan': return '正在等待模组扫描完成…';
        case 'draining_mod_scan': return '正在取消，等待扫描结束…';
        case 'verifying_inventory': return '正在检查服务器已有的模组…';
        case 'staging_candidates': return '正在下载并检查模组文件…';
        case 'inspecting': return '正在读取模组信息与校验文件…';
        case 'diagnosing': return '正在检查环境兼容性与依赖关系…';
        case 'plan_ready': return '安装计划已就绪';
        case 'publishing': return '正在写入模组文件…';
        case 'saving': return '正在保存配置…';
        case 'finalizing': return '正在完成安装并更新配置…';
        case 'recovering': return '正在确认恢复状态…';
        case 'queued': return '正在排队等待处理…';
        case 'running': return '正在处理中，请稍候…';
        default: return '正在检查兼容性，请稍候…';
      }
    };
    const isFailedCommunityPrepare =
      !commitLocked &&
      activeTask?.status === 'failed' &&
      activeTask?.kind === 'community_prepare';
    const failure = isFailedCommunityPrepare ? activeTask?.community_failure : null;
    const isManualGuidanceEligible = isCommunityManualDownloadEligible(failure);
    const trustedProjectUrl = failure?.manual_download?.project_url
      ? isTrustedOfficialWebUrl(failure.provider, failure.manual_download.project_url)
      : null;
    const resumableTask = !prepareError || retryingTaskRead;

    return (
      <WorkspaceDialog
        hidden={minimized}
        minimizeOnly={resumableTask}
        onMinimize={resumableTask ? onMinimize : undefined}
        title={activeTask?.kind === 'recovery_accept' ? '确认模组恢复' : activeTask?.kind === 'install' ? '模组安装进度' : '检查模组'}
        compact
        onClose={onClose}
        footer={
          !resumableTask ? (
            <div className="flex w-full flex-wrap items-center justify-end gap-3">
              <div className="flex justify-end flex-wrap items-center gap-2">
                <button
                  type="button"
                  onClick={() => {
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
                  className="ui-btn mc-btn mc-btn-gray"
                >
                  返回重选
                </button>
                {isManualGuidanceEligible && (
                  <button
                    type="button"
                    onClick={handleTransitionToUpload}
                    className="ui-btn mc-btn mc-btn-green font-bold"
                  >
                    上传本地文件
                  </button>
                )}
              </div>
              <button type="button" onClick={onClose} className="ui-btn mc-btn mc-btn-gray">
                关闭
              </button>
            </div>
          ) : undefined
        }
      >
        <div className="space-y-4">
          <div className="flex items-center gap-3">
            {prepareError ? (
              <AlertCircle size={24} className="shrink-0 text-[#edb49a]" />
            ) : (
              <Loader2 size={24} className="shrink-0 animate-spin text-[#87cf69]" />
            )}
            <div>
              <h4 className="font-pixel text-sm text-[#e5c158]">
                {prepareError
                  ? (activeTask?.kind === 'install' ? '模组安装未完成' : '未能完成安装检查')
                  : additionPhaseText(activeTask)}
              </h4>
              {!prepareError && activeTask?.current_file && (
                <p className="mt-1 break-all text-xs text-[#8e9988]">{activeTask.current_file}</p>
              )}
            </div>
          </div>

          {isFailedCommunityPrepare && isManualGuidanceEligible && failure && (
            <div className="space-y-3">
              {failure.code === 'distribution_restricted' ? (
                <div className="border border-[#7a4833] bg-[#291b16] p-3 text-xs space-y-2">
                  <div className="flex items-center gap-2 font-bold text-[#e5aa95]">
                    <AlertCircle size={15} className="shrink-0" />
                    <span>CurseForge 不允许自动下载</span>
                  </div>
                  <p className="text-[#e8c3b5] leading-5">
                    该模组在 CurseForge 明确标记不允许第三方工具自动分发，服务端无法自动下载该版本。
                  </p>
                </div>
              ) : (
                <div className="border border-[#685333] bg-[#2b251a] p-3 text-xs space-y-2">
                  <div className="flex items-center gap-2 font-bold text-[#f2bf79]">
                    <AlertCircle size={15} className="shrink-0" />
                    <span>没有可用的下载链接</span>
                  </div>
                  <p className="text-[#ebd29a] leading-5">
                    请前往模组的官方页面，下载对应版本。
                  </p>
                </div>
              )}

              {/* Exact mod identity details for finding file */}
              <div className="border border-[#46543b] bg-[#1a2017] p-3 text-xs space-y-1.5 text-[#cad8c2]">
                <div className="font-bold text-[#e5c158]">需要下载的文件</div>
                <div className="text-[11px] text-[#8e9988]">
                  请前往官方项目页手动下载对应的模组文件后上传。核对信息如下：
                </div>
                <div className="space-y-1 font-mono-code text-[11px] text-[#a8bd99] pt-1">
                  {failure.file_name && (
                    <div>文件名称：<span className="text-white select-all">{failure.file_name}</span></div>
                  )}
                  <div>版本标识：<span className="text-white select-all">{failure.version_id}</span></div>
                  {(mcVersion || loader) && (
                    <div>当前环境：<span className="text-[#e5c158]">MC {mcVersion || '未知'} · {loader || '通用'}</span></div>
                  )}
                </div>

                <div className="pt-2 flex flex-wrap items-center gap-3">
                  {trustedProjectUrl ? (
                    <a
                      href={trustedProjectUrl}
                      target="_blank"
                      rel="noopener noreferrer"
                      className="inline-flex items-center gap-1.5 mc-btn mc-btn-green !px-3 !py-1 text-xs font-bold"
                    >
                      <ExternalLink size={13} />
                      <span>官方项目页</span>
                    </a>
                  ) : (
                    <span className="text-[11px] text-[#8e9988]">暂无官方项目直达链接，请自行前往平台访问</span>
                  )}
                </div>
              </div>
            </div>
          )}

          {prepareError && (
            <div role="alert" className="border border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a]">
              <p>{prepareError}</p>
            </div>
          )}
        </div>
      </WorkspaceDialog>
    );
  }

  // Plan confirmation view (also handles invalidated/expired plan or unknown-outcome lock when plan becomes null)
  if (view === 'plan') {
    const config = plan?.squaremap_config;
    const hasBlockers = Boolean(plan?.blockers.length || config?.action === 'blocked');
    const otherBlockers = plan?.blockers.filter(message => !config?.reason ||
      (message !== config.reason && message !== `${config.path}：${config.reason}`)) ?? [];
    const allRisksChecked = plan ? plan.risks.every(r => acknowledgedRisks.has(r.code)) : false;
    // The API acknowledges by code. Render one control for that same scope,
    // while keeping every distinct message visible rather than hiding details.
    const riskGroups = new Map<string, string[]>();
    for (const risk of plan?.risks ?? []) {
      const messages = riskGroups.get(risk.code) ?? [];
      if (!messages.includes(risk.message)) messages.push(risk.message);
      riskGroups.set(risk.code, messages);
    }
    const setRiskChecked = (code: string, checked: boolean) => {
      setAcknowledgedRisks(previous => {
        const next = new Set(previous);
        if (checked) next.add(code);
        else next.delete(code);
        return next;
      });
    };
    const isRequiredDep = (d: PlanDependency) => d.required ?? (d.relation === 'required');
    const isMissingDep = (d: PlanDependency) => {
      const s = d.state || d.status;
      return s === 'missing' || s === 'unknown';
    };
    const isDownloadableCandidate = (d: PlanDependency) => {
      const hasProvider = Boolean(d.provider && d.provider.trim());
      const hasTarget = Boolean((d.project_id && d.project_id.trim()) || (d.version_id && d.version_id.trim()));
      const hasFile = Boolean(d.file && d.file.trim());
      return (hasProvider && hasTarget && hasFile) || d.will_install;
    };

    const downloadableMissingDeps = plan
      ? plan.dependencies.filter(d => isRequiredDep(d) && isMissingDep(d) && isDownloadableCandidate(d))
      : [];
    const unresolvableMissingDeps = plan
      ? plan.dependencies.filter(d => isRequiredDep(d) && isMissingDep(d) && !isDownloadableCandidate(d))
      : [];
    const isPlanSubmitted = !commitLocked && planLifecycle === 'submitted';
    const isPlanExpired = !commitLocked && !isPlanSubmitted && planLifecycle === 'expired';
    const unavailableLabel = planLifecycle === 'cancelled' ? '计划已取消' : '计划已失效';
    const isPlanUnavailable =
      !commitLocked &&
      !isPlanSubmitted &&
      !isPlanExpired &&
      (planLifecycle === 'unavailable' || !plan);
    const isLocalTtlElapsed =
      !commitLocked &&
      !isPlanSubmitted &&
      !isPlanExpired &&
      !isPlanUnavailable &&
      Boolean(plan?.expires_at_ms && nowMs >= plan.expires_at_ms);
    const isCheckUnavailable =
      !commitLocked &&
      !isPlanSubmitted &&
      !isPlanExpired &&
      !isPlanUnavailable &&
      Boolean(planCheckError);
    const canReselect = !commitLocked && (isPlanExpired || isPlanUnavailable);

    return (
      <WorkspaceDialog
        hidden={minimized}
        onMinimize={plan ? onMinimize : undefined}
        minimizeOnly={Boolean(plan)}
        title={isPlanSubmitted ? '安装计划已提交' : plan ? '确认安装' : '安装计划状态'}
        wide
        onClose={onClose}
        footer={
          <div className="flex w-full flex-wrap items-center justify-end gap-3">
            <div className="mr-auto text-xs text-[#8e9988]">
              {commitLocked ? (
                <span className="text-[#e07a5f]">⚠️ 提交结果待核实，已锁定重复提交</span>
              ) : isPlanSubmitted ? (
                <span className="text-[#9bd983]">✓ 已提交安装，请在任务列表中查看进度</span>
              ) : isPlanExpired ? (
                <span className="text-[#e07a5f]">⚠️ 计划已过期，请重新选择</span>
              ) : isPlanUnavailable ? (
                <span className="text-[#e07a5f]">⚠️ {unavailableLabel}，请重新选择</span>
              ) : isLocalTtlElapsed ? (
                <span className="text-[#e5c158]">⚠️ 有效期已到，状态待核实</span>
              ) : isCheckUnavailable ? (
                <span className="text-[#e5c158]">⚠️ 状态核对暂不可用，已暂停提交</span>
              ) : cancellingPlan ? (
                <span role="status">正在取消计划，请等待服务端确认。</span>
              ) : hasBlockers ? (
                <span className="font-medium text-[#f09c9c]">⚠️ 请先处理阻止安装的问题</span>
              ) : reverifyRequired ? (
                <span className="text-[#e5aa95]">⚠️ 计划已更新，请先勾选确认已重新核对</span>
              ) : !allRisksChecked ? (
                <span className="text-[#e5aa95]">⚠️ 尚有未确认的风险</span>
              ) : (
                null
              )}
            </div>
            <div className="flex justify-end flex-wrap items-center gap-2">
              {canReselect && (
                <button
                  type="button"
                  disabled={committing || togglingDeps}
                  onClick={() => {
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
                  className="ui-btn mc-btn mc-btn-gray"
                >
                  重新选择
                </button>
              )}
              {plan && (
                <button type="button" className="ui-btn mc-btn mc-btn-gray" disabled={!canCancelPlan}
                  onClick={() => void handleCancelPlan()}>
                  {cancellingPlan ? '正在取消…' : '取消计划'}
                </button>
              )}
              {!plan && <button type="button" onClick={onClose} className="ui-btn mc-btn mc-btn-gray">关闭</button>}
              <button
                type="button"
                disabled={
                  !plan ||
                  hasBlockers ||
                  !allRisksChecked ||
                  reverifyRequired ||
                  committing ||
                  togglingDeps ||
                  commitLocked ||
                  isPlanSubmitted ||
                  isPlanExpired ||
                  isPlanUnavailable ||
                  isLocalTtlElapsed ||
                  isCheckUnavailable ||
                  cancellingPlan ||
                  isBatchCommitBlocked ||
                  isBatchUnknownLocked
                }
                onClick={() => void handleCommit()}
                className="ui-btn mc-btn mc-btn-green gap-2 font-bold"
              >
                {committing ? (
                  <>
                    <Loader2 size={14} className="animate-spin" />
                    提交安装中…
                  </>
                ) : commitLocked ? (
                  '提交已锁定'
                ) : isPlanSubmitted ? (
                  '已提交安装'
                ) : isPlanExpired ? (
                  '计划已过期'
                ) : isPlanUnavailable ? (
                  unavailableLabel
                ) : isLocalTtlElapsed ? (
                  '有效期已到，状态待核实'
                ) : isCheckUnavailable ? (
                  '状态核对暂不可用'
                ) : (
                  <>
                    <CheckCircle2 size={14} />
                    开始安装
                  </>
                )}
              </button>
            </div>
          </div>
        }
      >
        <div className="space-y-4">
          {isBatchUnknownLocked && (
            <div
              role="alert"
              className="border-2 border-[#802f2f] bg-[#291414] p-3 text-[#f09c9c] flex flex-wrap items-center justify-between gap-3"
            >
              <div className="flex items-center gap-2">
                <AlertTriangle size={16} className="shrink-0 text-[#f7adad]" />
                <span>
                  {unknownCancelLocked ? '取消请求' : '上一次操作'}的结果尚未确认。请先核实状态。
                </span>
              </div>
              <button
                type="button"
                onClick={resolveUnknownPost}
                className="mc-btn mc-btn-green !px-3 !py-1 text-xs font-bold shrink-0"
              >
                核实状态
              </button>
            </div>
          )}
          {isPlanSubmitted && (
            <div role="status" className="border-2 border-[#3f6b32] bg-[#182316] p-4 text-xs text-[#c8edb6] space-y-2">
              <div className="flex items-center gap-2 font-bold text-[#9bd983]">
                <CheckCircle2 size={16} className="shrink-0" />
                <span>已提交安装</span>
              </div>
              <p className="leading-5 text-[#bdc7b7]">
                可在模组管理的任务列表查看安装进度，无需再次提交。
              </p>
            </div>
          )}

          {!plan && isPlanExpired && (
            <div role="alert" className="border-2 border-[#685333] bg-[#2b251a] p-4 text-xs text-[#ebd29a] space-y-2">
              <div className="flex items-center gap-2 font-bold text-[#f2bf79]">
                <AlertTriangle size={16} className="shrink-0" />
                <span>计划已过期</span>
              </div>
              <p className="leading-5 text-[#dec38c]">
                {commitError || '该安装计划已超过有效期，无法继续确认。请点击下方「重新选择」重新发起模组检查，或关闭窗口。'}
              </p>
            </div>
          )}

          {!plan && isPlanUnavailable && (
            <div role="alert" className="border-2 border-[#684333] bg-[#2b211a] p-4 text-xs text-[#edb49a] space-y-2">
              <div className="flex items-center gap-2 font-bold text-[#f7adad]">
                <AlertCircle size={16} className="shrink-0" />
                <span>{unavailableLabel}</span>
              </div>
              <p className="leading-5 text-[#e8c3b5]">
                {commitError || '当前计划已失效，请查看任务记录或重新选择模组。'}
              </p>
            </div>
          )}

          {isLocalTtlElapsed && (
            <div role="status" className="border border-[#685333] bg-[#2b251a] p-3 text-xs text-[#ebd29a]">
              ⚠️ 有效期已到，状态待核实：本地确认时限已到，正在与服务端核对计划最终状态（确认是否已提交安装）。核对完成前已暂停确认操作，可稍候或关闭窗口查看任务列表。
            </div>
          )}

          {isCheckUnavailable && (
            <div role="alert" className="border border-[#685333] bg-[#2b251a] p-3 text-xs text-[#ebd29a]">
              ⚠️ {planCheckError}
            </div>
          )}

          {plan && reverifyRequired && (
            <div role="alert" className="border border-[#685333] bg-[#2b251a] p-3 text-xs text-[#ebd29a] space-y-2">
              <p className="font-medium text-[#f2bf79]">
                ⚠️ 安装计划已在其他窗口更新，原风险确认已重置。请核对最新依赖与风险后勾选下方确认。
              </p>
              <label className="flex items-center gap-2 cursor-pointer text-[#cad8c2]">
                <input
                  type="checkbox"
                  checked={!reverifyRequired}
                  onChange={e => {
                    if (e.target.checked) {
                      setReverifyRequired(false);
                      setCommitError('');
                    }
                  }}
                  className="accent-[#87cf69]"
                />
                <span>我已重新核对更新后的安装计划内容</span>
              </label>
            </div>
          )}

          {plan && (
            <>
              {/* Target mod card */}
              <div className="border-2 border-black bg-[#1d231b] p-4 flex items-start gap-4">
                <ModIconSmall url={plan.target_mod.icon_url} />
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <h3 className="font-pixel text-sm text-[#e5c158] break-words">
                      {plan.target_mod.name || plan.target_mod.file_name || '目标模组'}
                    </h3>
                    {plan.target_mod.version && (
                      <span className="font-mono-code text-[11px] text-[#96a58c]">
                        v{plan.target_mod.version}
                      </span>
                    )}
                  </div>
                  <p className="mt-1 font-mono-code text-xs text-[#8e9988] break-all">
                    {plan.target_mod.file_name || '待写入模组文件'}
                    {(plan.target_mod.size_bytes ?? plan.target_mod.size) ? ` · ${(((plan.target_mod.size_bytes ?? plan.target_mod.size)!) / 1024 / 1024).toFixed(2)} MiB` : ''}
                  </p>
                </div>
              </div>

              {config && (() => {
                const configActionLabel = { create: '将创建', update: '将更新', unchanged: '无需修改', blocked: '无法修改' }[config.action];
                const configKeyHints: Record<string, string> = {
                  'settings.internal-webserver.enabled': '关闭内置网页服务（改由面板直接预览地图）',
                  'settings.debug-mode': '关闭调试模式（减少冗余日志）',
                  'settings.update-checker': '关闭自动更新检查',
                };
                return (
                  <section aria-label="地形底图配置" className="border border-[#46543b] bg-[#1a2017] p-3 text-xs space-y-2">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-semibold text-[#e5c158]">地形底图初始化配置</span>
                        <strong className={`mc-pill ${config.action === 'blocked' ? 'mc-pill-danger' : config.action === 'unchanged' ? 'mc-pill-neutral' : 'mc-pill-running'}`}>
                          {configActionLabel}
                        </strong>
                      </div>
                      <code className="font-mono-code text-[11px] text-[#9aa695] break-all">{config.path}</code>
                    </div>
                    {config.changes.length > 0 && (
                      <ul className="space-y-1.5 border-t border-[#2b3327] pt-2">
                        {config.changes.map(change => (
                          <li key={change.key} className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-0.5">
                            <span className="text-[#d7dfd1]">{configKeyHints[change.key] ?? change.key}</span>
                            <span className="font-mono-code text-[11px] text-[#8e9988] break-all">
                              {change.key}: {change.before === null ? '未设置' : String(change.before)} → {String(change.after)}
                            </span>
                          </li>
                        ))}
                      </ul>
                    )}
                    {config.reason && <p role="alert" className="text-[#f09c9c]">{config.reason}</p>}
                  </section>
                );
              })()}

              {/* Blockers Alert */}
              {otherBlockers.length > 0 && (
                <div role="alert" className="border-2 border-[#802f2f] bg-[#291414] p-3 text-xs text-[#f09c9c] space-y-2">
                  <div className="flex items-center gap-2 font-bold text-[#f7adad]">
                    <ShieldAlert size={16} className="shrink-0" />
                    <span>无法安装</span>
                  </div>
                  <ul className="list-disc pl-5 space-y-1">
                    {otherBlockers.map((blocker, idx) => (
                      <li key={idx}>{blocker}</li>
                    ))}
                  </ul>
                </div>
              )}


              {/* Dependencies Section */}
              <div className="border-2 border-black bg-[#1a2017] p-4 space-y-3">
                <div className="flex flex-wrap items-center justify-between gap-3 border-b border-[#2b3b23] pb-2">
                  <h4 className="font-pixel text-xs text-[#c6d6bb]">
                    前置模组（{plan.dependencies.length}）
                  </h4>
                  {planSourceRef.current !== 'batch' && downloadableMissingDeps.length > 0 && (
                    <label className="flex items-center gap-2 text-xs text-[#cad8c2] cursor-pointer">
                      <input
                        type="checkbox"
                        checked={plan.include_dependencies}
                        disabled={cancellingPlan || togglingDeps || committing || commitLocked || isLocalTtlElapsed || isCheckUnavailable}
                        onChange={e => void handleToggleIncludeDeps(e.target.checked)}
                        className="accent-[#87cf69]"
                      />
                      <span>同时补齐可下载的必需依赖（{downloadableMissingDeps.length} 项）</span>
                    </label>
                  )}
                </div>

                {plan.dependencies.length === 0 ? (
                  <p className="text-xs text-[#8e9988] py-2">当前计划没有列出依赖项。</p>
                ) : (
                  <div className="overflow-x-auto">
                    <table className="w-full text-left text-xs">
                      <thead className="bg-[#12170f] text-[#8e9988]">
                        <tr>
                          <th className="p-2">依赖名称 / 文件</th>
                          <th className="p-2">类型</th>
                          <th className="p-2">当前状态</th>
                          <th className="p-2">安装处理</th>
                        </tr>
                      </thead>
                      <tbody>
                        {plan.dependencies.map((dep, idx) => {
                          const depName = dep.name || (isBatchPlan ? '依赖名称待确认' : dep.id || dep.key || '未知依赖');
                          const declaredItem = isBatchPlan && !dep.name ? batch?.items.find(i => i.role !== 'root' && (i.project_id || i.item_id) === dep.id) : null;
                          const reference = declaredItem?.project_id ? `项目 ID：${declaredItem.project_id}`
                            : declaredItem?.declared_version_id ? `版本 ID：${declaredItem.declared_version_id}` : null;
                          const depState = dep.state || dep.status || 'unknown';
                          const isRequired = isRequiredDep(dep);
                          const isSatisfied = depState === 'satisfied';
                          const stateLabel = isSatisfied
                            ? '已安装'
                            : depState === 'missing'
                            ? '未安装'
                            : depState === 'disabled'
                            ? '已停用'
                            : depState === 'conflict'
                            ? '版本冲突'
                            : depState === 'unknown'
                            ? '未检测到'
                            : depState;
                          const canAuto = isDownloadableCandidate(dep);

                          return (
                            <tr key={dep.id || dep.key || `${idx}`} className="border-t border-[#263121] text-[#9cae91]">
                              <td className="p-2">
                                <div className="flex items-center gap-2">
                                  <ModIconSmall url={dep.icon_url} />
                                  <div className="min-w-0">
                                    <span className="font-medium text-[#cad8c2] break-words">{depName}</span>
                                    {reference && <div className="text-[10px] text-[#8e9988]">{reference}</div>}
                                    {dep.file && <div className="font-mono-code text-[10px] text-[#7b8a72]">{dep.file}</div>}
                                  </div>
                                </div>
                              </td>
                              <td className="p-2 whitespace-nowrap">
                                <span className={`inline-block px-1.5 py-0.2 border text-[10px] ${isRequired ? 'border-[#446b33] bg-[#1e2e17] text-[#9bd983]' : 'border-[#33566b] bg-[#162732] text-[#86c5e8]'}`}>
                                  {isRequired ? '必需依赖' : '可选'}
                                </span>
                              </td>
                              <td className="p-2 whitespace-nowrap">
                                <span className={`font-mono-code ${isSatisfied ? 'text-[#94c77c]' : depState === 'missing' ? 'text-[#e07a5f]' : depState === 'unknown' ? 'text-[#8e9988]' : 'text-[#e5c158]'}`}>
                                  {stateLabel}
                                </span>
                              </td>
                              <td className="p-2 whitespace-nowrap">
                                {dep.will_install ? (
                                  <span className="text-[#87cf69] font-medium">将一并安装</span>
                                ) : isSatisfied ? (
                                  <span className="text-[#8e9988]">已满足</span>
                                ) : isRequired ? (
                                  canAuto ? (
                                    <span className="text-[#dec38c]">未勾选安装</span>
                                  ) : (
                                    <span className="text-[#e07a5f]">需手动补齐</span>
                                  )
                                ) : (
                                  <span className="text-[#8e9988]">不安装</span>
                                )}
                              </td>
                            </tr>
                          );
                        })}
                      </tbody>
                    </table>
                  </div>
                )}

                {unresolvableMissingDeps.length > 0 && (
                  <p className="text-[11px] text-[#dec38c] border-t border-[#263121] pt-2">
                    ⚠️ 提示：其中 {unresolvableMissingDeps.length} 项必需依赖缺少可信下载来源，需要手动上传对应模组文件补齐。
                  </p>
                )}
              </div>

              {/* Risks acknowledgment */}
              {plan.risks.length > 0 && (
                <div className="border border-[#7a4833] bg-[#291b16] p-4 text-xs space-y-3">
                  <div className="flex items-center gap-2 font-bold text-[#e5aa95]">
                    <AlertCircle size={16} className="shrink-0" />
                    <span>安装风险</span>
                  </div>
                  <div className="space-y-2">
                    {Array.from(riskGroups, ([code, messages]) => code === NEOFORGE_VERSION_MISMATCH ? (
                      <NeoForgeVersionRisk
                        key={JSON.stringify([plan.plan_id, plan.confirmation_token])}
                        messages={messages}
                        ignored={acknowledgedRisks.has(code)}
                        disabled={hasBlockers || cancellingPlan || committing || togglingDeps || isLocalTtlElapsed || isCheckUnavailable || isBatchUnknownLocked}
                        onChange={checked => setRiskChecked(code, checked)}
                      />
                    ) : (
                      <label key={code} className="flex items-start gap-2.5 cursor-pointer text-[#e8c3b5]">
                        <input
                          type="checkbox"
                          checked={acknowledgedRisks.has(code)}
                          onChange={e => setRiskChecked(code, e.target.checked)}
                          className="mt-0.5 accent-[#e5aa95]"
                        />
                        <span className="space-y-1 leading-5">
                          {messages.map(message => <span key={message} className="block">{message}</span>)}
                        </span>
                      </label>
                    ))}
                  </div>
                </div>
              )}
            </>
          )}

          {isBatchPlan && batchActionError && !isBatchUnknownLocked && (
            <p role="alert" className="text-xs text-[#edb49a]">{batchActionError}</p>
          )}
          {commitError && (plan !== null || commitLocked) && (
            <p role="alert" className="border border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a]">
              {commitError}
            </p>
          )}
        </div>
      </WorkspaceDialog>
    );
  }

  // Upload view
  if (view === 'upload') {
    const handleFileSelect = (file?: File | null) => {
      if (!file) return;
      if (!file.name.toLowerCase().endsWith('.jar')) {
        setUploadError('仅允许上传 .jar 模组文件');
        setSelectedFile(null);
        return;
      }
      if (file.size > 256 * 1024 * 1024) {
        setUploadError('文件大小超出 256 MiB 限制');
        setSelectedFile(null);
        return;
      }
      setSelectedFile(file);
      setUploadError('');
    };

    return (
      <WorkspaceDialog
        hidden={minimized}
        onMinimize={onMinimize}
        minimizeOnly={uploading}
        title="上传模组"
        compact
        onClose={onClose}
        footer={
          <div className="flex w-full flex-wrap items-center justify-end gap-3">
            <button type="button" onClick={() => setView('menu')} disabled={uploading} className="ui-btn mc-btn mc-btn-gray">
              返回
            </button>
            <div className="flex justify-end items-center gap-2">
              <button type="button" onClick={onClose} disabled={uploading} className="ui-btn mc-btn mc-btn-gray">
                取消
              </button>
              <button
                type="button"
                disabled={
                  !selectedFile ||
                  uploading ||
                  commitLocked ||
                  isBatchUnknownLocked ||
                  batchInFlightAction !== null ||
                  Boolean(
                    batch &&
                    ['resolving_metadata', 'selection_ready', 'acquiring', 'awaiting_files', 'inspecting', 'final_review'].includes(batch.phase)
                  )
                }
                onClick={handleUploadSubmit}
                className="ui-btn mc-btn mc-btn-green gap-2 font-bold disabled:opacity-50 disabled:cursor-not-allowed"
                title={
                  isBatchUnknownLocked
                    ? '请先核实上一次操作是否成功，再上传文件'
                    : batch && ['resolving_metadata', 'selection_ready', 'acquiring', 'awaiting_files', 'inspecting', 'final_review'].includes(batch.phase)
                    ? '请先完成或取消正在添加的模组，再上传文件'
                    : undefined
                }
              >
                {uploading ? <Loader2 size={14} className="animate-spin" /> : <Upload size={14} />}
                上传并检查
              </button>
            </div>
          </div>
        }
      >
        <div className="space-y-4">
          {isBatchUnknownLocked && (
            <div
              role="alert"
              className="border-2 border-[#802f2f] bg-[#291414] p-3 text-[#f09c9c] flex flex-wrap items-center justify-between gap-3"
            >
              <div className="flex items-center gap-2">
                <AlertTriangle size={16} className="shrink-0 text-[#f7adad]" />
                <span>
                  {unknownCancelLocked ? '取消请求' : '上一次操作'}的结果尚未确认。请先核实状态。
                </span>
              </div>
              <button
                type="button"
                onClick={() => setView('batch')}
                className="mc-btn mc-btn-green !px-3 !py-1 text-xs font-bold shrink-0"
              >
                前往核实
              </button>
            </div>
          )}
          {batch && ['resolving_metadata', 'selection_ready', 'acquiring', 'awaiting_files', 'inspecting', 'final_review'].includes(batch.phase) && (
            <div
              role="alert"
              className="border border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a] flex flex-wrap items-center justify-between gap-3"
            >
              <span>请先完成或取消正在添加的模组，再上传文件。</span>
              <button
                type="button"
                onClick={() => setView('batch')}
                className="mc-btn mc-btn-gray !px-3 !py-1 text-xs shrink-0"
              >
                继续添加
              </button>
            </div>
          )}
          <p className="text-xs text-[#bdc7b7] leading-6">
            选择适用于当前 Minecraft 版本和加载器的 .jar 文件（最大 256 MiB）。
          </p>


          {/* File picker & drop zone */}
          <div
            role="button"
            tabIndex={0}
            aria-label="选择或拖拽 .jar 模组文件"
            onClick={() => fileInputRef.current?.click()}
            onKeyDown={e => {
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                fileInputRef.current?.click();
              }
            }}
            onDragOver={e => {
              e.preventDefault();
              e.stopPropagation();
            }}
            onDrop={e => {
              e.preventDefault();
              e.stopPropagation();
              handleFileSelect(e.dataTransfer.files?.[0]);
            }}
            className="border-2 border-dashed border-[#46543b] hover:border-[#87cf69] focus-visible:outline focus-visible:outline-2 focus-visible:outline-[#87cf69] bg-[#12170f] p-6 text-center cursor-pointer transition-colors"
          >
            <FileUp size={32} className="mx-auto text-[#8e9988] mb-2" />
            <p className="text-xs text-[#cad8c2] font-medium break-all">
              {selectedFile ? selectedFile.name : '点击选择或拖拽 .jar 模组文件到此处'}
            </p>
            {selectedFile && (
              <p className="text-[11px] text-[#8e9988] mt-1 font-mono-code">
                大小：{(selectedFile.size / 1024 / 1024).toFixed(2)} MiB
              </p>
            )}
            <input
              ref={fileInputRef}
              type="file"
              accept=".jar"
              className="hidden"
              onChange={e => handleFileSelect(e.target.files?.[0])}
            />
          </div>

          {uploading && (
            <div className="space-y-1.5">
              <div className="flex justify-between text-xs text-[#8e9988]">
                <span>正在上传文件…</span>
                <span>{uploadProgress}%</span>
              </div>
              <div className="mc-progress-bar w-full" role="progressbar" aria-label="上传模组进度" aria-valuemin={0} aria-valuemax={100} aria-valuenow={uploadProgress}>
                <div className="mc-progress-fill-running" style={{ width: `${uploadProgress}%` }} />
              </div>
            </div>
          )}

          {uploadError && (
            <p role="alert" className="text-xs text-[#edb49a]">
              ⚠️ {uploadError}
            </p>
          )}
        </div>
      </WorkspaceDialog>
    );
  }

  // Initial Menu Choice Dialog
  return (
    <WorkspaceDialog
      hidden={minimized}
      onMinimize={onMinimize}
      title="添加模组"
      compact
      onClose={onClose}
      footer={
        <div className="flex w-full justify-end">
          <button type="button" onClick={onClose} className="ui-btn mc-btn mc-btn-gray">
            取消
          </button>
        </div>
      }
    >
      <div className="space-y-4">
        {isBatchUnknownLocked && (
          <div
            role="alert"
            className="border-2 border-[#802f2f] bg-[#291414] p-3 text-[#f09c9c] flex flex-wrap items-center justify-between gap-3"
          >
            <div className="flex items-center gap-2">
              <AlertTriangle size={16} className="shrink-0 text-[#f7adad]" />
              <span>
                {unknownCancelLocked ? '取消请求' : '上一次操作'}的结果尚未确认。请先核实状态。
              </span>
            </div>
            <button
              type="button"
              onClick={() => setView('batch')}
              className="mc-btn mc-btn-green !px-3 !py-1 text-xs font-bold shrink-0"
            >
              前往核实
            </button>
          </div>
        )}
        {batch && ['resolving_metadata', 'selection_ready', 'acquiring', 'awaiting_files', 'inspecting', 'final_review'].includes(batch.phase) && (
          <div
            role="alert"
            className="border border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a] flex flex-wrap items-center justify-between gap-3"
          >
            <span>已有模组正在添加，请先完成或取消。</span>
            <button
              type="button"
              onClick={() => setView('batch')}
              className="mc-btn mc-btn-gray !px-3 !py-1 text-xs shrink-0"
            >
              继续添加
            </button>
          </div>
        )}
        <p className="text-xs text-[#bdc7b7] leading-6">
          当前环境：<span className="font-mono-code text-[#a2de87]">Minecraft {mcVersion} · {loader}</span>
          <br />选好文件后会先检查前置和兼容性，再由你确认安装。
        </p>

        <div className="grid gap-3 sm:grid-cols-2">
          {/* Card 1: Community Download */}
          <button
            type="button"
            disabled={
              isBatchUnknownLocked ||
              batchInFlightAction !== null ||
              Boolean(
                batch &&
                ['resolving_metadata', 'selection_ready', 'acquiring', 'awaiting_files', 'inspecting', 'final_review'].includes(batch.phase)
              )
            }
            onClick={() => setView('catalog')}
            className="group flex flex-col items-start border-2 border-black bg-[#1a2017] hover:bg-[#252f20] hover:border-[#87cf69] p-4 text-left transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
          >
            <div className="flex items-center gap-2 text-[#87cf69]">
              <Download size={18} />
              <span className="font-pixel text-xs text-[#e5c158] group-hover:text-[#f2d87e]">在线找模组</span>
            </div>
            <p className="text-[11px] text-[#8e9988] mt-2 leading-relaxed">
              从 CurseForge 或 Modrinth 搜索适配当前环境的模组并选择版本。
            </p>
          </button>

          {/* Card 2: Custom Upload */}
          <button
            type="button"
            disabled={
              isBatchUnknownLocked ||
              batchInFlightAction !== null ||
              Boolean(
                batch &&
                ['resolving_metadata', 'selection_ready', 'acquiring', 'awaiting_files', 'inspecting', 'final_review'].includes(batch.phase)
              )
            }
            onClick={handleTransitionToUpload}
            className="group flex flex-col items-start border-2 border-black bg-[#1a2017] hover:bg-[#252f20] hover:border-[#87cf69] p-4 text-left transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
          >
            <div className="flex items-center gap-2 text-[#87cf69]">
              <Upload size={18} />
              <span className="font-pixel text-xs text-[#e5c158] group-hover:text-[#f2d87e]">上传本地文件</span>
            </div>
            <p className="text-[11px] text-[#8e9988] mt-2 leading-relaxed">
              上传本地已有的 .jar 模组文件（不超过 256 MiB）。
            </p>
          </button>
        </div>
      </div>
    </WorkspaceDialog>
  );
};
