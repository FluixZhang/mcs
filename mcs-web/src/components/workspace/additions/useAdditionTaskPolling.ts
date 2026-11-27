import { useCallback } from 'react';
import type { MutableRefObject } from 'react';
import type { AdditionPlan, AdditionTask } from '../modAdditionsTypes';
import type { BatchView } from './batchTypes';
import { ApiError, NON_READY_BATCH_PHASES, requestJson } from './additionsApi';
import type { AdditionView, PlanLifecycle, PlanSource } from './useAdditionPlanPolling';
import type { useAdditionReadGate } from './useAdditionReadGate';

interface UseAdditionTaskAndBatchSyncParams {
  base: string;
  view: AdditionView;
  activeTask: AdditionTask | null;
  commitLocked: boolean;
  taskReads: ReturnType<typeof useAdditionReadGate>;
  planReadKey: MutableRefObject<number>;
  mountedRef: MutableRefObject<boolean>;
  epochRef: MutableRefObject<number>;
  abortRef: MutableRefObject<AbortController | null>;
  commitLockedRef: MutableRefObject<boolean>;
  planSourceRef: MutableRefObject<PlanSource>;
  planRef: MutableRefObject<AdditionPlan | null>;
  planRevisionRef: MutableRefObject<number>;
  stopPlanPolling: () => void;
  transitionToNonReadyPlan: (lifecycle: Exclude<PlanLifecycle, 'ready'>, errorMsg?: string) => void;
  onTaskStarted: (task: AdditionTask) => void;
  onClose: () => void;
  setView: (view: AdditionView) => void;
  setActiveTask: (task: AdditionTask | null) => void;
  setPrepareError: (error: string) => void;
  setRetryingTaskRead: (retrying: boolean) => void;
  setPlan: (plan: AdditionPlan | null) => void;
  setPlanLifecycle: (lifecycle: PlanLifecycle) => void;
  setReverifyRequired: (required: boolean) => void;
  setPlanCheckError: (error: string) => void;
  setAcknowledgedRisks: (risks: Set<string>) => void;
  setCommitError: (error: string) => void;
  setNowMs: (ms: number) => void;
}

export function useAdditionTaskAndBatchSync({
  base,
  view,
  activeTask,
  commitLocked,
  taskReads,
  planReadKey,
  mountedRef,
  epochRef,
  abortRef,
  commitLockedRef,
  planSourceRef,
  planRef,
  planRevisionRef,
  stopPlanPolling,
  transitionToNonReadyPlan,
  onTaskStarted,
  onClose,
  setView,
  setActiveTask,
  setPrepareError,
  setRetryingTaskRead,
  setPlan,
  setPlanLifecycle,
  setReverifyRequired,
  setPlanCheckError,
  setAcknowledgedRisks,
  setCommitError,
  setNowMs,
}: UseAdditionTaskAndBatchSyncParams) {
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
    if (NON_READY_BATCH_PHASES.includes(updatedBatch.phase)) {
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

      setView('batch');
      return;
    }

    if (
      view === 'plan' &&
      planSourceRef.current === 'batch' &&
      (updatedBatch.phase !== 'final_review' || !updatedBatch.plan)
    ) {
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
      setCommitError(currentPlan ? '安装计划已更新，原风险确认已重置，请重新核对计划内容。' : '');
      setView('plan');
    }
  }, [view, commitLocked, activeTask]);

  // Poll task until plan_ready or terminal
  const pollTask = async (taskId: string, expectedEpoch: number) => {
    if (!mountedRef.current || epochRef.current !== expectedEpoch) return;

    if (taskReads.deferIfPaused(() => void pollTask(taskId, expectedEpoch))) return;
    const observed = taskReads.revision;
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;

    try {
      const task = await requestJson<AdditionTask>(
        `${base}/tasks/${encodeURIComponent(taskId)}`,
        'GET',
        undefined,
        AbortSignal.any([controller.signal, AbortSignal.timeout(10000)]),
      );
      if (!mountedRef.current || epochRef.current !== expectedEpoch) return;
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
      if (!mountedRef.current || epochRef.current !== expectedEpoch || controller.signal.aborted) return;
      setPrepareError(err instanceof Error ? err.message : '无法获取任务状态');
      const retry = !(err instanceof ApiError && [401, 403, 404, 410].includes(err.status ?? 0));
      setRetryingTaskRead(retry);
      if (retry) {
        taskReads.wait(observed, () => void pollTask(taskId, expectedEpoch), 4000, 4000);
      }
    }
  };

  return { handleBatchUpdated, pollTask };
}
