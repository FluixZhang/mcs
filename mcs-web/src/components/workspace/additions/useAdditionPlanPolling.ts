import { useEffect } from 'react';
import type { MutableRefObject } from 'react';
import type { AdditionPlan, AdditionTask } from '../modAdditionsTypes';
import { ApiError, requestJson } from './additionsApi';
import type { useAdditionReadGate } from './useAdditionReadGate';

export type AdditionView = 'menu' | 'catalog' | 'upload' | 'preparing' | 'plan' | 'batch';
export type PlanLifecycle = 'ready' | 'submitted' | 'expired' | 'cancelled' | 'unavailable';
export type PlanSource = 'batch' | 'upload' | null;

interface UseAdditionPlanPollingParams {
  base: string;
  view: AdditionView;
  plan: AdditionPlan | null;
  activeTaskId?: string;
  cancellingPlan: boolean;
  committing: boolean;
  togglingDeps: boolean;
  commitLocked: boolean;
  planCheckError: string;
  planReads: ReturnType<typeof useAdditionReadGate>;
  planReadKey: MutableRefObject<number>;
  mountedRef: MutableRefObject<boolean>;
  epochRef: MutableRefObject<number>;
  busyRef: MutableRefObject<boolean>;
  committingRef: MutableRefObject<boolean>;
  togglingDepsRef: MutableRefObject<boolean>;
  commitLockedRef: MutableRefObject<boolean>;
  planSourceRef: MutableRefObject<PlanSource>;
  planRevisionRef: MutableRefObject<number>;
  planPollAbortRef: MutableRefObject<AbortController | null>;
  planPollInFlightRef: MutableRefObject<boolean>;
  stopPlanPolling: () => void;
  transitionToNonReadyPlan: (lifecycle: Exclude<PlanLifecycle, 'ready'>, errorMsg?: string) => void;
  setActiveTask: (task: AdditionTask | null) => void;
  setPlan: (plan: AdditionPlan | null) => void;
  setPlanLifecycle: (lifecycle: PlanLifecycle) => void;
  setAcknowledgedRisks: (risks: Set<string>) => void;
  setReverifyRequired: (required: boolean) => void;
  setPlanCheckError: (error: string) => void;
  setCommitError: (error: string) => void;
  setNowMs: (ms: number) => void;
}

export function useAdditionPlanPolling({
  base,
  view,
  plan,
  activeTaskId,
  cancellingPlan,
  committing,
  togglingDeps,
  commitLocked,
  planCheckError,
  planReads,
  planReadKey,
  mountedRef,
  epochRef,
  busyRef,
  committingRef,
  togglingDepsRef,
  commitLockedRef,
  planSourceRef,
  planRevisionRef,
  planPollAbortRef,
  planPollInFlightRef,
  stopPlanPolling,
  transitionToNonReadyPlan,
  setActiveTask,
  setPlan,
  setPlanLifecycle,
  setAcknowledgedRisks,
  setReverifyRequired,
  setPlanCheckError,
  setCommitError,
  setNowMs,
}: UseAdditionPlanPollingParams) {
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
      !activeTaskId ||
      cancellingPlan ||
      committing ||
      togglingDeps ||
      commitLocked
    ) {
      stopPlanPolling();
      return;
    }

    const taskId = activeTaskId;
    const expectedEpoch = epochRef.current;
    const expectedRevision = planRevisionRef.current;
    const expectedToken = plan.confirmation_token;
    const expectedPlanId = plan.plan_id;
    const planExpiresAt = plan.expires_at_ms ?? null;
    let postExpiryPolls = 0;

    const runPoll = async () => {
      if (
        !mountedRef.current ||
        epochRef.current !== expectedEpoch ||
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
          controller.signal,
        );

        if (
          controller.signal.aborted ||
          planPollAbortRef.current !== controller ||
          !mountedRef.current ||
          epochRef.current !== expectedEpoch ||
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
          epochRef.current !== expectedEpoch ||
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
            epochRef.current === expectedEpoch &&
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
              planReads.wait(
                observed,
                runPoll,
                3000,
                retry ? 3000 : planExpiresAt == null ? undefined : planExpiresAt - Date.now() + 25,
              );
            }
          }
        }
      }
    };

    planReads.wait(
      planReadKey.current,
      runPoll,
      3000,
      planCheckError ? 0 : planExpiresAt == null ? undefined : planExpiresAt - Date.now() + 25,
    );
    return () => stopPlanPolling();
  }, [
    view,
    plan?.plan_id,
    plan?.confirmation_token,
    plan?.expires_at_ms,
    activeTaskId,
    cancellingPlan,
    committing,
    togglingDeps,
    commitLocked,
    base,
  ]);
}
