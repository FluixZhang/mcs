import type { MutableRefObject } from 'react';
import type { AdditionPlan, AdditionTask } from '../modAdditionsTypes';
import type { BatchView } from './batchTypes';
import { ApiError, requestJson } from './additionsApi';
import type { PlanLifecycle, PlanSource } from './useAdditionPlanPolling';

interface UseAdditionPlanActionsParams {
  base: string;
  plan: AdditionPlan | null;
  planLifecycle: PlanLifecycle;
  activeTask: AdditionTask | null;
  batch: BatchView | null;
  batchInFlightAction: string | null;
  isBatchUnknownLocked: boolean;
  reverifyRequired: boolean;
  planCheckError: string;
  nowMs: number;
  togglingDeps: boolean;
  acknowledgedRisks: Set<string>;
  cancellingPlan: boolean;
  committing: boolean;
  commitLocked: boolean;
  mountedRef: MutableRefObject<boolean>;
  epochRef: MutableRefObject<number>;
  busyRef: MutableRefObject<boolean>;
  abortRef: MutableRefObject<AbortController | null>;
  committingRef: MutableRefObject<boolean>;
  togglingDepsRef: MutableRefObject<boolean>;
  commitLockedRef: MutableRefObject<boolean>;
  planSourceRef: MutableRefObject<PlanSource>;
  planRevisionRef: MutableRefObject<number>;
  planConflictAbortRef: MutableRefObject<AbortController | null>;
  stopPlanPolling: () => void;
  transitionToNonReadyPlan: (lifecycle: Exclude<PlanLifecycle, 'ready'>, errorMsg?: string) => void;
  cancelBatch: () => Promise<void>;
  onTaskStarted: (task: AdditionTask) => void;
  onClose: () => void;
  setActiveTask: (task: AdditionTask | null) => void;
  setPlan: (plan: AdditionPlan | null) => void;
  setPlanLifecycle: (lifecycle: PlanLifecycle) => void;
  setReverifyRequired: (required: boolean) => void;
  setPlanCheckError: (error: string) => void;
  setAcknowledgedRisks: (risks: Set<string>) => void;
  setCommitError: (error: string) => void;
  setTogglingDeps: (toggling: boolean) => void;
  setCancellingPlan: (cancelling: boolean) => void;
  setCommitting: (committing: boolean) => void;
  setCommitLocked: (locked: boolean) => void;
  setNowMs: (ms: number) => void;
}

export function useAdditionPlanActions({
  base,
  plan,
  planLifecycle,
  activeTask,
  batch,
  batchInFlightAction,
  isBatchUnknownLocked,
  reverifyRequired,
  planCheckError,
  nowMs,
  togglingDeps,
  acknowledgedRisks,
  cancellingPlan,
  committing,
  commitLocked,
  mountedRef,
  epochRef,
  busyRef,
  abortRef,
  committingRef,
  togglingDepsRef,
  commitLockedRef,
  planSourceRef,
  planRevisionRef,
  planConflictAbortRef,
  stopPlanPolling,
  transitionToNonReadyPlan,
  cancelBatch,
  onTaskStarted,
  onClose,
  setActiveTask,
  setPlan,
  setPlanLifecycle,
  setReverifyRequired,
  setPlanCheckError,
  setAcknowledgedRisks,
  setCommitError,
  setTogglingDeps,
  setCancellingPlan,
  setCommitting,
  setCommitLocked,
  setNowMs,
}: UseAdditionPlanActionsParams) {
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
      void requestJson<AdditionTask>(
        `${base}/tasks/${encodeURIComponent(activeTask.id)}`,
        'GET',
        undefined,
        controller.signal,
      )
        .then(latest => {
          if (
            controller.signal.aborted ||
            planConflictAbortRef.current !== controller ||
            !mountedRef.current ||
            epochRef.current !== currentEpoch ||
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

  // Toggle include_dependencies in plan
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
    const currentEpoch = epochRef.current;

    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;

    setTogglingDeps(true);
    setCommitError('');
    try {
      const updatedPlan = await requestJson<AdditionPlan>(
        `${base}/plans/${encodeURIComponent(plan.plan_id)}/select`,
        'POST',
        { include_dependencies: nextInclude },
        controller.signal,
      );

      if (!mountedRef.current || epochRef.current !== currentEpoch) return;
      planRevisionRef.current += 1;
      setPlan(updatedPlan);
      setPlanLifecycle('ready');
      setReverifyRequired(false);
      setPlanCheckError('');
      setAcknowledgedRisks(new Set());
      setNowMs(Date.now());
    } catch (err) {
      if (!mountedRef.current || epochRef.current !== currentEpoch || controller.signal.aborted) return;
      if (err instanceof ApiError && (err.status === 409 || err.status === 410)) {
        busyRef.current = false;
        togglingDepsRef.current = false;
        setTogglingDeps(false);
        handleConflictInvalidation(err, currentEpoch);
      } else {
        setCommitError(err instanceof Error ? err.message : '更新依赖选择失败');
      }
    } finally {
      if (mountedRef.current && epochRef.current === currentEpoch) {
        busyRef.current = false;
        togglingDepsRef.current = false;
        setTogglingDeps(false);
      }
    }
  };

  // Batch cancellation is a receipted mutation; a standalone plan belongs to
  // its preparation task and uses the existing bodyless task cancellation API.
  const batchReviewMatches = Boolean(
    plan &&
    batch?.phase === 'final_review' &&
    batch.plan?.plan_id === plan.plan_id &&
    batch.plan.confirmation_token === plan.confirmation_token,
  );
  const isBatchPlan = planSourceRef.current === 'batch';
  const isBatchCommitBlocked =
    isBatchPlan &&
    (!batchReviewMatches || !batch?.capabilities.can_commit || batch.cancel_requested || batchInFlightAction !== null);
  const canCancelPlan = Boolean(
    plan &&
    planLifecycle === 'ready' &&
    !committing &&
    !commitLocked &&
    !togglingDeps &&
    !cancellingPlan &&
    !isBatchUnknownLocked &&
    !planCheckError &&
    !batchInFlightAction &&
    (!plan.expires_at_ms || nowMs < plan.expires_at_ms) &&
    (isBatchPlan
      ? batchReviewMatches && batch?.capabilities.can_cancel && !batch.cancel_requested
      : activeTask?.phase === 'plan_ready' && !activeTask.cancel_requested),
  );

  const handleCancelPlan = async () => {
    if (!canCancelPlan || !plan || busyRef.current || (plan.expires_at_ms && Date.now() >= plan.expires_at_ms)) return;
    const currentEpoch = epochRef.current;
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
          `${base}/tasks/${encodeURIComponent(activeTask.id)}/cancel`,
          'POST',
          undefined,
          controller.signal,
        );
        if (!mountedRef.current || currentEpoch !== epochRef.current) return;
        if (receipt.id !== activeTask.id || receipt.cancelled !== true) throw new Error('未收到取消确认');
        transitionToNonReadyPlan('cancelled', '计划已取消，未开始安装。');
      } finally {
        clearTimeout(timer);
      }
    } catch (err) {
      if (!mountedRef.current || currentEpoch !== epochRef.current) return;
      // A lost response or concurrent commit is not proof of cancellation.
      // Resume read-only plan polling before allowing another write.
      setPlanCheckError('取消结果待核实，正在核对服务端状态。');
      setCommitError(err instanceof Error ? err.message : '未收到取消确认');
    } finally {
      if (mountedRef.current && currentEpoch === epochRef.current) {
        busyRef.current = false;
        setCancellingPlan(false);
      }
    }
  };

  // Commit plan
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
    const currentEpoch = epochRef.current;

    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;

    setCommitting(true);
    setCommitError('');

    try {
      const task = await requestJson<AdditionTask>(
        `${base}/commit`,
        'POST',
        {
          plan_id: plan.plan_id,
          confirmation_token: plan.confirmation_token,
          acknowledge_risks: Array.from(acknowledgedRisks),
        },
        controller.signal,
      );

      if (!mountedRef.current || epochRef.current !== currentEpoch) return;
      onTaskStarted(task);
      onClose();
    } catch (err) {
      if (!mountedRef.current || epochRef.current !== currentEpoch) return;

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
        setCommitError(
          `提交结果待核实（${err instanceof Error ? err.message : '网络或服务异常'}）。为防重复操作已锁定提交，请前往任务日志查看实际处理状态。`,
        );
      }
    }
  };

  return {
    isBatchPlan,
    isBatchCommitBlocked,
    canCancelPlan,
    handleToggleIncludeDeps,
    handleCancelPlan,
    handleCommit,
  };
}
