import { useCallback, useEffect, useRef, useState } from 'react';
import { useAdditionReadGate } from './useAdditionReadGate';
import {
  type BatchView,
  type OperationResponse,
  type RequestView,
  MODRINTH_SYNC_ACTION,
  buildModrinthSyncRequest,
  filterModrinthEligibleFileIds,
  generateClientRequestId,
} from './batchTypes';

export class ApiError extends Error {
  constructor(message: string, public status?: number, public code?: string) {
    super(message);
  }
}

/**
 * Safely combines multiple AbortSignals with clean event listener unregistration (Fix H).
 */
function createMergedSignal(signals: (AbortSignal | undefined)[]): { signal: AbortSignal; cleanup: () => void } {
  const active = signals.filter((s): s is AbortSignal => Boolean(s));
  const controller = new AbortController();
  const cleanups: (() => void)[] = [];

  for (const s of active) {
    if (s.aborted) {
      controller.abort();
      return { signal: controller.signal, cleanup: () => {} };
    }
    const handler = () => controller.abort();
    s.addEventListener('abort', handler, { once: true });
    cleanups.push(() => s.removeEventListener('abort', handler));
  }

  return {
    signal: controller.signal,
    cleanup: () => {
      for (const c of cleanups) c();
    },
  };
}

/**
 * Bounded JSON / FormData request with explicit timeout and clean signal management (Fix F, H).
 */
async function requestJson<T>(
  url: string,
  method = 'GET',
  body?: unknown,
  signal?: AbortSignal,
  timeoutMs = 30000
): Promise<T> {
  const isFormData = typeof FormData !== 'undefined' && body instanceof FormData;
  const timeoutController = new AbortController();
  const timer = setTimeout(() => timeoutController.abort(), timeoutMs);

  const { signal: mergedSignal, cleanup } = createMergedSignal([signal, timeoutController.signal]);

  try {
    const response = await fetch(url, {
      method,
      credentials: 'same-origin',
      signal: mergedSignal,
      headers: {
        'X-MCS-Request': '1',
        ...(body !== undefined && !isFormData ? { 'Content-Type': 'application/json' } : {}),
      },
      body: body === undefined ? undefined : isFormData ? body : JSON.stringify(body),
    });

    if (response.status === 204) return undefined as T;
    const value = await response.json().catch(() => null);
    if (!response.ok || !value) {
      const errorMsg = value?.message || value?.error || (response.status === 401 ? '请重新登录' : '请求失败');
      throw new ApiError(errorMsg, response.status, value?.error || value?.error_code);
    }
    return value;
  } finally {
    clearTimeout(timer);
    cleanup();
  }
}

export interface InstancePendingRequests {
  instanceId?: string;
  postRequestId?: string | null;
  postBatchId?: string | null;
  cancelRequestId?: string | null;
  cancelBatchId?: string | null;
}

interface UseAdditionBatchOptions {
  instanceId: string;
  streamPaused?: boolean;
  batchChangeKey?: string | number;
  initialPendingLocks?: InstancePendingRequests;
  onPendingLocksChange?: (locks: InstancePendingRequests) => void;
  onBatchUpdated?: (batch: BatchView | null) => void;
}

export function useAdditionBatch({
  instanceId,
  streamPaused,
  batchChangeKey,
  initialPendingLocks,
  onPendingLocksChange,
  onBatchUpdated,
}: UseAdditionBatchOptions) {
  const base = `/api/instances/${encodeURIComponent(instanceId)}/mods/additions`;

  const [batch, setBatch] = useState<BatchView | null>(null);
  const [loading, setLoading] = useState(false);
  const [actionError, setActionError] = useState('');
  const [inFlightAction, setInFlightAction] = useState<string | null>(null);
  const [unknownPostLocked, setUnknownPostLocked] = useState(false);
  const [unknownPostRequestId, setUnknownPostRequestId] = useState<string | null>(null);
  const [unknownCancelLocked, setUnknownCancelLocked] = useState(false);
  const [unknownCancelRequestId, setUnknownCancelRequestId] = useState<string | null>(null);

  // Synchronization and lifecycle refs
  const mountedRef = useRef(true);
  const epoch = useRef(0);
  const currentBatchIdRef = useRef<string | null>(null);
  const batchRevisionRef = useRef<number>(0);
  const batchRef = useRef<BatchView | null>(null);
  const activePollAbortRef = useRef<AbortController | null>(null);
  const batchReads = useAdditionReadGate(batchChangeKey, streamPaused);
  const pollInFlightRef = useRef(false);

  // Mutation and cancellation concurrency refs (Fix G)
  const mutationInFlightRef = useRef(false);
  const unknownPostLockRef = useRef<string | null>(null);
  const cancelInFlightRef = useRef(false);
  const unknownCancelLockRef = useRef<string | null>(null);
  const activeMutationAbortRef = useRef<AbortController | null>(null);
  const activeCancelAbortRef = useRef<AbortController | null>(null);
  const recoveryInFlightRef = useRef(false);

  // Dedicated ref to track all in-flight and unconfirmed pending locks across both slots without overwriting
  const pendingLocksRef = useRef<InstancePendingRequests>({
    postRequestId: null,
    postBatchId: null,
    cancelRequestId: null,
    cancelBatchId: null,
  });

  // Stable callback refs (Fix 7)
  const onBatchUpdatedRef = useRef(onBatchUpdated);
  useEffect(() => {
    onBatchUpdatedRef.current = onBatchUpdated;
  }, [onBatchUpdated]);

  const onPendingLocksChangeRef = useRef(onPendingLocksChange);
  useEffect(() => {
    onPendingLocksChangeRef.current = onPendingLocksChange;
  }, [onPendingLocksChange]);

  const activeInstanceScopeRef = useRef<string | null>(null);
  const initialPendingLocksRef = useRef(initialPendingLocks);
  useEffect(() => {
    initialPendingLocksRef.current = initialPendingLocks;
  }, [initialPendingLocks]);

  /**
   * Updates only its own slot (post or cancel) in pendingLocksRef, preserving the other slot's nonce,
   * then notifies the parent callback with the complete snapshot.
   */
  const updatePendingSlot = useCallback(
    (slot: 'post' | 'cancel', requestId: string | null | undefined, batchId: string | null | undefined) => {
      const current = pendingLocksRef.current;
      const updated: InstancePendingRequests = {
        ...current,
        instanceId,
        ...(slot === 'post'
          ? { postRequestId: requestId ?? null, postBatchId: batchId ?? null }
          : { cancelRequestId: requestId ?? null, cancelBatchId: batchId ?? null }),
      };
      pendingLocksRef.current = updated;
      onPendingLocksChangeRef.current?.(updated);
    },
    [instanceId]
  );

  // 1. Guarded batch state update with identity and monotonic revision verification (Fix 5)
  const applyBatchUpdate = useCallback(
    (newBatch: BatchView | null, expectedEpoch: number, forceRevision = false): boolean => {
      if (!mountedRef.current || epoch.current !== expectedEpoch) return false;
      if (!newBatch) {
        const hadSnapshot = batchRef.current !== null;
        batchRef.current = null;
        currentBatchIdRef.current = null;
        batchRevisionRef.current = 0;
        setBatch(null);
        if (hadSnapshot) onBatchUpdatedRef.current?.(null);
        return true;
      }

      // Check batch identity and monotonic revision
      if (currentBatchIdRef.current) {
        if (newBatch.batch_id !== currentBatchIdRef.current) {
          // Switching to a DIFFERENT batch scope:
          // ONLY allowed when forceRevision is true AND there are no in-flight writes!
          if (!forceRevision || mutationInFlightRef.current || cancelInFlightRef.current) {
            return false;
          }
        } else {
          // SAME batch scope:
          // Monotonic revision is ALWAYS strictly enforced.
          // Stale/delayed responses must NEVER roll back the revision, even if forceRevision is true!
          if (newBatch.revision < batchRevisionRef.current) {
            return false;
          }
        }
      }

      currentBatchIdRef.current = newBatch.batch_id;
      batchRevisionRef.current = newBatch.revision;
      batchRef.current = newBatch;
      setBatch(newBatch);
      onBatchUpdatedRef.current?.(newBatch);
      return true;
    },
    []
  );

  const stopPolling = useCallback(() => {
    batchReads.cancel();
    activePollAbortRef.current?.abort();
    activePollAbortRef.current = null;
    pollInFlightRef.current = false;
  }, [batchReads]);

  // Manual checkpoints can remain open indefinitely. Wait for invalidation or
  // the server deadline, not repeated full downloads of the selection/plan.
  const waitForBatchChange = useCallback((view: BatchView, observed: number, read: () => void) => {
    const dynamic = ['resolving_metadata', 'acquiring', 'inspecting', 'submitted'].includes(view.phase);
    const manual = ['selection_ready', 'awaiting_files', 'final_review', 'recovery_required'].includes(view.phase);
    // Failed/unavailable publication can still be reconciled (e.g. recovery).
    // Follow explicit changes without turning a historical record into a timer.
    if (!dynamic && !manual) {
      if (!['completed', 'expired', 'cancelled'].includes(view.phase)) batchReads.wait(observed, read, undefined);
      return;
    }
    const deadline = view.expires_at_ms > Date.now() ? view.expires_at_ms - Date.now() + 25 : undefined;
    batchReads.wait(observed, read, dynamic ? 1500 : 3000, deadline);
  }, [batchReads]);

  // 2. Read-only polling loop for batch state (Fix A)
  const pollBatchOnce = useCallback(
    async (batchId: string, currentEpoch: number) => {
      if (!mountedRef.current || epoch.current !== currentEpoch || pollInFlightRef.current) {
        return;
      }

      if (batchReads.deferIfPaused(() => void pollBatchOnce(batchId, currentEpoch))) return;
      const observed = batchReads.revision;
      pollInFlightRef.current = true;
      const controller = new AbortController();
      activePollAbortRef.current = controller;

      try {
        const latestBatch = await requestJson<BatchView>(
          `${base}/batches/${encodeURIComponent(batchId)}`,
          'GET',
          undefined,
          controller.signal,
          10000
        );

        if (!mountedRef.current || epoch.current !== currentEpoch || controller.signal.aborted) return;
        applyBatchUpdate(latestBatch, currentEpoch);

        waitForBatchChange(batchRef.current ?? latestBatch, observed, () => void pollBatchOnce(batchId, currentEpoch));
      } catch (err) {
        if (!mountedRef.current || epoch.current !== currentEpoch || controller.signal.aborted) return;
        if (err instanceof ApiError && [401, 403, 404].includes(err.status ?? 0)) {
          // Stop polling immediately on owner-private / missing 404/403 and drop any cached snapshot
          applyBatchUpdate(null, currentEpoch, true);
          setActionError('找不到这次添加记录，或当前账号无权查看');
          return;
        }
        batchReads.wait(observed, () => void pollBatchOnce(batchId, currentEpoch), 4000, 4000);
      } finally {
        if (activePollAbortRef.current === controller) {
          activePollAbortRef.current = null;
          pollInFlightRef.current = false;
        }
      }
    },
    [base, applyBatchUpdate, waitForBatchChange, batchReads]
  );

  const resumeBatchReads = useCallback((view: BatchView, currentEpoch: number, observed: number) => {
    stopPolling();
    waitForBatchChange(view, observed, () => void pollBatchOnce(view.batch_id, currentEpoch));
  }, [stopPolling, waitForBatchChange, pollBatchOnce]);

  // 3. Poll receipt GET /requests/:client_request_id until terminal with actual deadline & live batch application (Fix B, F)
  const pollReceiptUntilTerminal = useCallback(
    async (
      requestId: string,
      _batchId: string,
      currentEpoch: number,
      signal?: AbortSignal
    ): Promise<RequestView> => {
      const deadline = Date.now() + 60000; // 60s hard deadline

      while (Date.now() < deadline) {
        if (!mountedRef.current || epoch.current !== currentEpoch || signal?.aborted) {
          throw new ApiError('操作已中断', undefined, 'aborted');
        }

        const resp = await requestJson<OperationResponse>(
          `${base}/requests/${encodeURIComponent(requestId)}`,
          'GET',
          undefined,
          signal,
          8000
        );

        if (!mountedRef.current || epoch.current !== currentEpoch) {
          throw new ApiError('环境已变化', undefined, 'epoch_mismatch');
        }

        // Apply authoritative batch from receipt immediately so live progress and phase are shown
        if (resp.batch) {
          applyBatchUpdate(resp.batch, currentEpoch);
        }

        const reqView = resp.request;
        if (
          reqView.status === 'succeeded' ||
          reqView.status === 'failed' ||
          reqView.status === 'cancelled' ||
          reqView.status === 'unavailable'
        ) {
          return reqView;
        }

        await new Promise(r => setTimeout(r, 1000));
      }

      throw new ApiError('等待服务端处理确认超时，请查询处理状态', undefined, 'receipt_timeout');
    },
    [base, applyBatchUpdate]
  );

  // 4. Safe read-only recovery for unknown POST outcomes with thorough epoch checks (Fix E, Item 3)
  const tryRecoverReceipt = useCallback(
    async (
      requestId: string,
      batchId: string | null,
      currentEpoch: number
    ): Promise<{ resolved: boolean; success: boolean; request: RequestView | null; batch: BatchView | null; error?: string }> => {
      if (!mountedRef.current || epoch.current !== currentEpoch) {
        return { resolved: false, success: false, request: null, batch: null, error: '环境已变化' };
      }

      try {
        const resp = await requestJson<OperationResponse>(
          `${base}/requests/${encodeURIComponent(requestId)}`,
          'GET',
          undefined,
          undefined,
          10000
        );

        if (!mountedRef.current || epoch.current !== currentEpoch) {
          return { resolved: false, success: false, request: null, batch: null, error: '环境已变化' };
        }

        if (resp.batch) {
          applyBatchUpdate(resp.batch, currentEpoch);
        }

        const req = resp.request;
        const targetBatchId = req.batch_id || resp.batch?.batch_id || batchId || currentBatchIdRef.current;
        if (targetBatchId && !currentBatchIdRef.current) {
          currentBatchIdRef.current = targetBatchId;
        }

        if (req.status === 'accepted') {
          const terminal = await pollReceiptUntilTerminal(requestId, targetBatchId || '', currentEpoch);
          if (!mountedRef.current || epoch.current !== currentEpoch) {
            return { resolved: false, success: false, request: null, batch: null, error: '环境已变化' };
          }

          const finalBatchId = terminal.batch_id || targetBatchId;
          if (finalBatchId && !currentBatchIdRef.current) {
            currentBatchIdRef.current = finalBatchId;
          }

          if (terminal.status === 'succeeded') {
            let b: BatchView | null = null;
            if (finalBatchId) {
              try {
                b = await requestJson<BatchView>(
                  `${base}/batches/${encodeURIComponent(finalBatchId)}`,
                  'GET'
                );
              } catch {
                b = null;
              }
            }
            if (!mountedRef.current || epoch.current !== currentEpoch) {
              return { resolved: false, success: false, request: null, batch: null, error: '环境已变化' };
            }
            if (b) {
              const applied = applyBatchUpdate(b, currentEpoch, true);
              if (applied) {
                return { resolved: true, success: true, request: terminal, batch: b };
              }
              return {
                resolved: false,
                success: false,
                request: terminal,
                batch: null,
                error: '本次添加的状态已变化，请先核实状态。',
              };
            }
            // Fresh GET failed: do NOT clear lock! Keep resolved: false so the recovery lock is retained!
            return {
              resolved: false,
              success: false,
              request: terminal,
              batch: null,
              error: '服务器已收到请求，但未能读取最新状态。请点击“核实状态”。',
            };
          }
          return { resolved: true, success: false, request: terminal, batch: resp.batch, error: terminal.message || '操作未通过' };
        }

        if (req.status === 'succeeded') {
          let b: BatchView | null = null;
          if (targetBatchId) {
            try {
              b = await requestJson<BatchView>(
                `${base}/batches/${encodeURIComponent(targetBatchId)}`,
                'GET'
              );
            } catch {
              b = null;
            }
          }
          if (!mountedRef.current || epoch.current !== currentEpoch) {
            return { resolved: false, success: false, request: null, batch: null, error: '环境已变化' };
          }
          if (b) {
            const applied = applyBatchUpdate(b, currentEpoch, true);
            if (applied) {
              return { resolved: true, success: true, request: req, batch: b };
            }
            return {
              resolved: false,
              success: false,
              request: req,
              batch: null,
              error: '本次添加的状态已变化，请先核实状态。',
            };
          }
          // Fresh GET failed: do NOT clear lock! Keep resolved: false so the recovery lock is retained!
          return {
            resolved: false,
            success: false,
            request: req,
            batch: null,
            error: '服务器已收到请求，但未能读取最新状态。请点击“核实状态”。',
          };
        }

        if (req.status === 'failed' || req.status === 'cancelled' || req.status === 'unavailable') {
          return { resolved: true, success: false, request: req, batch: resp.batch, error: req.message || '操作未成功' };
        }

        return { resolved: false, success: false, request: req, batch: resp.batch };
      } catch {
        return { resolved: false, success: false, request: null, batch: null };
      }
    },
    [base, applyBatchUpdate, pollReceiptUntilTerminal]
  );

  // 5. Unified controlled operation pipeline for all regular POST mutations (Fix A, B, C, D, E, F)
  const executeBatchOperation = useCallback(
    async (
      actionName: string,
      url: string,
      body: unknown,
      clientRequestId: string,
      expectedBatchId: string | null,
      timeoutMs = 30000
    ): Promise<{ success: boolean; request: RequestView | null; batch: BatchView | null; error?: string }> => {
      // Guard against write operations when an unknown outcome is locked or cancellation in flight
      if (unknownPostLockRef.current) {
        const msg = `操作已锁定：正在核对请求 ${unknownPostLockRef.current} 的结果。为防重复操作已暂停提交，请点击“核实状态”。`;
        setActionError(msg);
        return { success: false, request: null, batch: null, error: msg };
      }

      if (cancelInFlightRef.current || unknownCancelLockRef.current) {
        const msg = '正在取消添加，请稍候。';
        setActionError(msg);
        return { success: false, request: null, batch: null, error: msg };
      }

      if (mutationInFlightRef.current) {
        const msg = '当前已有操作正在进行中，请稍候';
        setActionError(msg);
        return { success: false, request: null, batch: null, error: msg };
      }

      const currentEpoch = epoch.current;
      stopPolling();
      let observed = batchReads.revision;
      mutationInFlightRef.current = true;
      setInFlightAction(actionName);
      setActionError('');

      // Pre-register post nonce in parent context BEFORE sending POST!
      // updatePendingSlot preserves any active or unknown cancel nonce!
      updatePendingSlot('post', clientRequestId, expectedBatchId || currentBatchIdRef.current);

      const controller = new AbortController();
      activeMutationAbortRef.current = controller;

      let opResp: OperationResponse;
      try {
        try {
          opResp = await requestJson<OperationResponse>(
            url,
            'POST',
            body,
            controller.signal,
            timeoutMs
          );
        } catch (postErr) {
          if (!mountedRef.current || epoch.current !== currentEpoch || activeMutationAbortRef.current !== controller) {
            return { success: false, request: null, batch: null, error: '环境已变化' };
          }

          // Differentiate definite HTTP 4xx rejections from unknown network timeouts (Fix C)
          if (postErr instanceof ApiError && postErr.status && postErr.status >= 400 && postErr.status < 500) {
            setActionError(postErr.message);
            // Clear pre-registered post slot on definite rejection!
            updatePendingSlot('post', null, null);
            if (postErr.status === 409 && expectedBatchId) {
              try {
                const fresh = await requestJson<BatchView>(
                  `${base}/batches/${encodeURIComponent(expectedBatchId)}`,
                  'GET'
                );
                applyBatchUpdate(fresh, currentEpoch);
              } catch {
                /* ignore */
              }
            }
            return { success: false, request: null, batch: batchRef.current, error: postErr.message };
          }

          // Network disconnection, client timeout, cancellation abort, or 5xx: UNKNOWN OUTCOME
          // Even if aborted locally due to cancel, original request was in-flight and must be preserved for real receipt check!
          // Lock duplicate submissions to preserve idempotency
          unknownPostLockRef.current = clientRequestId;
          setUnknownPostLocked(true);
          setUnknownPostRequestId(clientRequestId);
          updatePendingSlot('post', clientRequestId, expectedBatchId || currentBatchIdRef.current);

          const errorMsg = controller.signal.aborted
            ? '操作已中断'
            : postErr instanceof Error
            ? postErr.message
            : '网络异常或服务超时';
          const lockMsg = `提交结果待核实（${errorMsg}）。为防重复操作已暂停后续提交，请点击“核实状态”查询真实处理结果。`;
          setActionError(lockMsg);

          // Attempt safe read-only recovery
          const recovered = await tryRecoverReceipt(clientRequestId, expectedBatchId, currentEpoch);
          if (!mountedRef.current || epoch.current !== currentEpoch || activeMutationAbortRef.current !== controller) {
            return { success: false, request: null, batch: null, error: '环境已变化' };
          }

          // Preserve discovered batch_id from receipt or request
          const discoveredBatchId = recovered.request?.batch_id || recovered.batch?.batch_id || expectedBatchId || currentBatchIdRef.current;
          if (discoveredBatchId) {
            currentBatchIdRef.current = discoveredBatchId;
            updatePendingSlot('post', clientRequestId, discoveredBatchId);
          }

          if (recovered.resolved) {
            unknownPostLockRef.current = null;
            setUnknownPostLocked(false);
            setUnknownPostRequestId(null);
            updatePendingSlot('post', null, null);
            if (recovered.success) {
              setActionError('');
              return { success: true, request: recovered.request, batch: recovered.batch };
            } else {
              setActionError(recovered.error || '操作处理未通过');
              return { success: false, request: recovered.request, batch: recovered.batch, error: recovered.error };
            }
          }

          const finalLockMsg = recovered.error || lockMsg;
          setActionError(finalLockMsg);
          return { success: false, request: recovered.request, batch: null, error: finalLockMsg };
        }

        if (!mountedRef.current || epoch.current !== currentEpoch || activeMutationAbortRef.current !== controller) {
          return { success: false, request: null, batch: null, error: '环境已变化' };
        }

        // Apply 202 batch immediately if provided
        if (opResp.batch) {
          applyBatchUpdate(opResp.batch, currentEpoch);
        }

        let terminalRequest = opResp.request;
        const targetBatchId = opResp.request.batch_id || expectedBatchId || '';
        if (targetBatchId && !currentBatchIdRef.current) {
          currentBatchIdRef.current = targetBatchId;
        }

        // If status is "accepted", poll receipt until terminal!
        if (terminalRequest.status === 'accepted') {
          try {
            terminalRequest = await pollReceiptUntilTerminal(
              clientRequestId,
              targetBatchId,
              currentEpoch,
              controller.signal
            );
          } catch (pollErr) {
            if (!mountedRef.current || epoch.current !== currentEpoch || activeMutationAbortRef.current !== controller) {
              return { success: false, request: null, batch: null, error: '环境已变化' };
            }
            unknownPostLockRef.current = clientRequestId;
            setUnknownPostLocked(true);
            setUnknownPostRequestId(clientRequestId);
            updatePendingSlot('post', clientRequestId, targetBatchId);
            const lockMsg = '等待异步处理确认超时，为防重复提交已锁定，请点击“核实状态”。';
            setActionError(lockMsg);
            return { success: false, request: terminalRequest, batch: null, error: lockMsg };
          }
        }

        if (!mountedRef.current || epoch.current !== currentEpoch || activeMutationAbortRef.current !== controller) {
          return { success: false, request: terminalRequest, batch: null, error: '环境已变化' };
        }

        if (terminalRequest.status !== 'succeeded') {
          const errMsg = terminalRequest.message || terminalRequest.error_code || '操作未成功';
          setActionError(errMsg);
          if (opResp.batch) {
            applyBatchUpdate(opResp.batch, currentEpoch);
          }
          // Server returned terminal non-succeeded status (failed/cancelled/etc.): clear post pending slot
          updatePendingSlot('post', null, null);
          return { success: false, request: terminalRequest, batch: opResp.batch, error: errMsg };
        }
        // Retrieve fresh authoritative batch after success (Fix D)
        observed = batchReads.revision;
        let finalBatch: BatchView | null = null;
        if (targetBatchId) {
          try {
            finalBatch = await requestJson<BatchView>(
              `${base}/batches/${encodeURIComponent(targetBatchId)}`,
              'GET',
              undefined,
              controller.signal,
              15000
            );
          } catch {
            if (!mountedRef.current || epoch.current !== currentEpoch || activeMutationAbortRef.current !== controller) {
              return { success: false, request: terminalRequest, batch: null, error: '环境已变化' };
            }
            const errMsg = '服务器已收到请求，但未能读取最新状态。请点击“核实状态”。';
            setActionError(errMsg);
            unknownPostLockRef.current = clientRequestId;
            setUnknownPostLocked(true);
            setUnknownPostRequestId(clientRequestId);
            updatePendingSlot('post', clientRequestId, targetBatchId);
            return { success: false, request: terminalRequest, batch: null, error: errMsg };
          }
        }

        if (!mountedRef.current || epoch.current !== currentEpoch || activeMutationAbortRef.current !== controller) {
          return { success: false, request: terminalRequest, batch: null, error: '环境已变化' };
        }

        if (!finalBatch) {
          finalBatch = opResp.batch;
        }

        if (finalBatch) {
          const applied = applyBatchUpdate(finalBatch, currentEpoch);
          if (!applied) {
            const errMsg = '本次添加的状态已变化，请点击“核实状态”。';
            setActionError(errMsg);
            unknownPostLockRef.current = clientRequestId;
            setUnknownPostLocked(true);
            setUnknownPostRequestId(clientRequestId);
            updatePendingSlot('post', clientRequestId, targetBatchId || currentBatchIdRef.current);
            return { success: false, request: terminalRequest, batch: null, error: errMsg };
          }
        }

        // Success reached: clear pre-registered post slot
        updatePendingSlot('post', null, null);

        return { success: true, request: terminalRequest, batch: finalBatch };
      } finally {
        // Ref writes strictly guarded by controller identity and epoch (Issue 2 fix)
        if (activeMutationAbortRef.current === controller && epoch.current === currentEpoch) {
          activeMutationAbortRef.current = null;
          mutationInFlightRef.current = false;
          if (mountedRef.current) {
            if (!cancelInFlightRef.current) {
              setInFlightAction(null);
            }
            // Schedule poll after mutation lock is released (Fix A)
            const b = batchRef.current;
            if (b && !cancelInFlightRef.current) resumeBatchReads(b, currentEpoch, observed);
          }
        }
      }
    },
    [base, applyBatchUpdate, pollReceiptUntilTerminal, tryRecoverReceipt, batchReads, resumeBatchReads, stopPolling, updatePendingSlot]
  );

  // Safe manual resolution of locked unknown POST / cancel with single-flight & epoch guard (Fix E, Item 4)
  const resolveUnknownPost = useCallback(async () => {
    const targetRequestId = unknownCancelLockRef.current || unknownPostLockRef.current;
    if (!targetRequestId || recoveryInFlightRef.current) return;
    const observed = batchReads.revision;
    recoveryInFlightRef.current = true;
    const currentEpoch = epoch.current;
    setActionError('正在查询处理状态…');

    try {
      const res = await tryRecoverReceipt(targetRequestId, currentBatchIdRef.current, currentEpoch);
      if (!mountedRef.current || epoch.current !== currentEpoch) return;

      // Preserve discovered batch_id from receipt, request, or batch immediately!
      const discoveredBatchId = res.request?.batch_id || res.batch?.batch_id || currentBatchIdRef.current;
      if (discoveredBatchId) {
        if (discoveredBatchId !== currentBatchIdRef.current) {
          if (!mutationInFlightRef.current && !cancelInFlightRef.current) {
            if (res.batch && res.batch.batch_id === discoveredBatchId) {
              applyBatchUpdate(res.batch, currentEpoch, true);
            } else {
              // Reset outdated snapshot completely when switching scope without authoritative batch
              applyBatchUpdate(null, currentEpoch, true);
              currentBatchIdRef.current = discoveredBatchId;
            }
          }
        }
        if (targetRequestId === unknownCancelLockRef.current) {
          updatePendingSlot('cancel', targetRequestId, discoveredBatchId);
        } else {
          updatePendingSlot('post', targetRequestId, discoveredBatchId);
        }
      }

      if (res.resolved) {
        if (targetRequestId === unknownCancelLockRef.current) {
          unknownCancelLockRef.current = null;
          setUnknownCancelLocked(false);
          setUnknownCancelRequestId(null);
          updatePendingSlot('cancel', null, null);
        }
        if (targetRequestId === unknownPostLockRef.current) {
          unknownPostLockRef.current = null;
          setUnknownPostLocked(false);
          setUnknownPostRequestId(null);
          updatePendingSlot('post', null, null);
        }
        if (res.success) {
          setActionError('');
          // Re-arm background polling if the recovered batch is in an active phase! (Item 4 fix)
          const b = res.batch || batchRef.current;
          if (b) resumeBatchReads(b, currentEpoch, observed);
        } else {
          setActionError(res.error || '操作处理未通过');
        }
      } else {
        // Still not resolved (e.g. GET batch failed or receipt still accepted)
        // Keep recovery lock held so user can retry read!
        setActionError(
          res.error || `核对尚未完成（请求 ${targetRequestId} 暂未查到完成回执），请稍候再次点击核实。`
        );
      }
    } finally {
      if (epoch.current === currentEpoch) {
        recoveryInFlightRef.current = false;
      }
    }
  }, [tryRecoverReceipt, batchReads, resumeBatchReads, updatePendingSlot]);

  // Specific Action Wrappers
  const createBatch = useCallback(
    async (provider: 'modrinth' | 'curseforge', project_id: string, version_id: string, installIntent?: 'world_squaremap') => {
      stopPolling();
      epoch.current += 1;
      const currentEpoch = epoch.current;
      applyBatchUpdate(null, currentEpoch, true);
      setLoading(true);

      const clientRequestId = generateClientRequestId('cbatch');
      const res = await executeBatchOperation(
        'create',
        `${base}/batches`,
        { provider, project_id, version_id, ...(installIntent && { install_intent: installIntent }), client_request_id: clientRequestId },
        clientRequestId,
        null
      );
      if (mountedRef.current && epoch.current === currentEpoch) {
        setLoading(false);
      }
      return res;
    },
    [base, stopPolling, applyBatchUpdate, executeBatchOperation]
  );

  const selectOptional = useCallback(
    async (optionalIds: string[]) => {
      if (!batchRef.current) return;
      const b = batchRef.current;
      const clientRequestId = generateClientRequestId('csel');
      return executeBatchOperation(
        'select',
        `${base}/batches/${encodeURIComponent(b.batch_id)}/select`,
        { expected_revision: b.revision, optional_ids: optionalIds, client_request_id: clientRequestId },
        clientRequestId,
        b.batch_id
      );
    },
    [base, executeBatchOperation]
  );

  const startAcquisition = useCallback(async () => {
    if (!batchRef.current || !batchRef.current.selection_token) return;
    const b = batchRef.current;
    const clientRequestId = generateClientRequestId('cacq');
    return executeBatchOperation(
      'acquire',
      `${base}/batches/${encodeURIComponent(b.batch_id)}/acquire`,
      { action: 'start', expected_revision: b.revision, selection_token: b.selection_token, client_request_id: clientRequestId },
      clientRequestId,
      b.batch_id
    );
  }, [base, executeBatchOperation]);

  const retryFiles = useCallback(
    async (fileIds: string[]) => {
      if (!batchRef.current || fileIds.length === 0) return;
      const b = batchRef.current;
      const clientRequestId = generateClientRequestId('cretry');
      return executeBatchOperation(
        'retry',
        `${base}/batches/${encodeURIComponent(b.batch_id)}/acquire`,
        { action: 'retry', expected_revision: b.revision, file_ids: fileIds, client_request_id: clientRequestId },
        clientRequestId,
        b.batch_id
      );
    },
    [base, executeBatchOperation]
  );

  const syncModrinth = useCallback(
    async (fileIds: string[]) => {
      if (!batchRef.current || fileIds.length === 0) return;
      const b = batchRef.current;
      if (!b.capabilities.can_sync_modrinth) return;

      const supportedFileIds = filterModrinthEligibleFileIds(b.files, fileIds);
      if (supportedFileIds.length === 0) return;

      const clientRequestId = generateClientRequestId('cmrsync');
      return executeBatchOperation(
        MODRINTH_SYNC_ACTION,
        `${base}/batches/${encodeURIComponent(b.batch_id)}/sync-modrinth`,
        buildModrinthSyncRequest(b.revision, supportedFileIds, clientRequestId),
        clientRequestId,
        b.batch_id
      );
    },
    [base, executeBatchOperation]
  );

  // Single file upload with 120s controlled timeout (Fix F)
  const uploadSingleFile = useCallback(
    async (file: File): Promise<{ success: boolean; request: RequestView | null; error?: string }> => {
      if (!batchRef.current) return { success: false, request: null, error: '请等模组信息加载完成' };
      const b = batchRef.current;
      const clientRequestId = generateClientRequestId('cupfile');

      const formData = new FormData();
      formData.append('client_request_id', clientRequestId);
      formData.append('expected_revision', String(b.revision));
      formData.append('file', file);

      const res = await executeBatchOperation(
        'upload',
        `${base}/batches/${encodeURIComponent(b.batch_id)}/files`,
        formData,
        clientRequestId,
        b.batch_id,
        120000 // 120s timeout for large file upload
      );
      return { success: res.success, request: res.request, error: res.error };
    },
    [base, executeBatchOperation]
  );

  // Independent cancellation with dedicated single-flight, independent nonce, unknown cancel lock, and receipt polling
  const cancelBatch = useCallback(async () => {
    if (!batchRef.current) return;
    const b = batchRef.current;

    // Single-flight guard for cancel
    if (cancelInFlightRef.current) return;

    // Reject if an unknown cancel outcome is already pending verification
    if (unknownCancelLockRef.current) {
      const msg = `取消操作已锁定：正在核对请求 ${unknownCancelLockRef.current} 的结果，请点击“核实状态”。`;
      setActionError(msg);
      return;
    }

    const currentEpoch = epoch.current;
    stopPolling();
    let observed = batchReads.revision;
    cancelInFlightRef.current = true;
    setInFlightAction('cancel');
    setActionError('');

    const controller = new AbortController();
    activeCancelAbortRef.current = controller;
    const clientRequestId = generateClientRequestId('ccancel');

    // Pre-register cancel nonce in parent context BEFORE sending cancel POST!
    // updatePendingSlot only updates 'cancel', strictly preserving any in-flight / pending post nonce!
    updatePendingSlot('cancel', clientRequestId, b.batch_id);

    try {
      let resp: OperationResponse;
      try {
        resp = await requestJson<OperationResponse>(
          `${base}/batches/${encodeURIComponent(b.batch_id)}/cancel`,
          'POST',
          { client_request_id: clientRequestId },
          controller.signal,
          15000
        );
      } catch (postErr) {
        if (!mountedRef.current || epoch.current !== currentEpoch || activeCancelAbortRef.current !== controller) {
          return;
        }

        // Definitive HTTP 4xx rejection: NOT unknown outcome!
        if (postErr instanceof ApiError && postErr.status && postErr.status >= 400 && postErr.status < 500) {
          setActionError(postErr.message);
          // Clear pre-registered cancel slot on definite rejection, preserving post slot!
          updatePendingSlot('cancel', null, null);
          return;
        }

        // Network error, timeout, or 5xx: UNKNOWN OUTCOME for cancel request!
        unknownCancelLockRef.current = clientRequestId;
        setUnknownCancelLocked(true);
        setUnknownCancelRequestId(clientRequestId);
        updatePendingSlot('cancel', clientRequestId, b.batch_id);
        const lockMsg = '取消操作结果待核实（网络超时或异常），为防冲突已锁定操作，请点击“核实状态”。';
        setActionError(lockMsg);

        // Attempt safe read-only recovery for cancel receipt
        const recovered = await tryRecoverReceipt(clientRequestId, b.batch_id, currentEpoch);
        if (!mountedRef.current || epoch.current !== currentEpoch || activeCancelAbortRef.current !== controller) return;

        const discoveredBatchId = recovered.request?.batch_id || recovered.batch?.batch_id || b.batch_id;
        if (discoveredBatchId) {
          currentBatchIdRef.current = discoveredBatchId;
          updatePendingSlot('cancel', clientRequestId, discoveredBatchId);
        }

        if (recovered.resolved) {
          unknownCancelLockRef.current = null;
          setUnknownCancelLocked(false);
          setUnknownCancelRequestId(null);
          updatePendingSlot('cancel', null, null);
          if (recovered.success) {
            setActionError('');
          } else {
            setActionError(recovered.error || '取消未通过');
          }
        } else {
          const finalLockMsg = recovered.error || lockMsg;
          setActionError(finalLockMsg);
        }
        return;
      }

      if (!mountedRef.current || epoch.current !== currentEpoch || activeCancelAbortRef.current !== controller) return;

      // Only abort local mutation stream if cancellation receipt status is strictly 'accepted' or 'succeeded' (Issue 3 fix)
      if (resp.request.status === 'accepted' || resp.request.status === 'succeeded') {
        activeMutationAbortRef.current?.abort();
      }

      if (resp.batch) {
        applyBatchUpdate(resp.batch, currentEpoch);
      }

      let terminalRequest = resp.request;
      // If status is "accepted", poll receipt until terminal!
      if (terminalRequest.status === 'accepted') {
        try {
          terminalRequest = await pollReceiptUntilTerminal(
            clientRequestId,
            b.batch_id,
            currentEpoch,
            controller.signal
          );
        } catch (pollErr) {
          if (!mountedRef.current || epoch.current !== currentEpoch || activeCancelAbortRef.current !== controller) return;
          unknownCancelLockRef.current = clientRequestId;
          setUnknownCancelLocked(true);
          setUnknownCancelRequestId(clientRequestId);
          updatePendingSlot('cancel', clientRequestId, b.batch_id);
          const lockMsg = '等待取消处理确认超时，已锁定操作，请点击“核实状态”。';
          setActionError(lockMsg);
          return;
        }
      }
      if (!mountedRef.current || epoch.current !== currentEpoch || activeCancelAbortRef.current !== controller) return;

      if (terminalRequest.status !== 'succeeded') {
        setActionError(terminalRequest.message || terminalRequest.error_code || '取消未成功');
      }

      // Fetch fresh authoritative batch after cancel reached terminal
      observed = batchReads.revision;
      let fresh: BatchView | null = null;
      try {
        fresh = await requestJson<BatchView>(
          `${base}/batches/${encodeURIComponent(b.batch_id)}`,
          'GET',
          undefined,
          controller.signal,
          10000
        );
        if (fresh) {
          const applied = applyBatchUpdate(fresh, currentEpoch, true);
          if (!applied) {
            fresh = null;
          }
        }
      } catch {
        fresh = null;
      }
      if (!mountedRef.current || epoch.current !== currentEpoch || activeCancelAbortRef.current !== controller) {
        return;
      }
      if (!fresh) {
        // Fresh batch GET failed or applyBatchUpdate rejected the snapshot!
        // MUST retain cancel recovery lock and return!
        // Never clear cancel slot just because batchRef still holds an old pre-cancel snapshot!
        unknownCancelLockRef.current = clientRequestId;
        setUnknownCancelLocked(true);
        setUnknownCancelRequestId(clientRequestId);
        updatePendingSlot('cancel', clientRequestId, b.batch_id);
        const errMsg = '已收到取消请求，请核实最新状态。';
        setActionError(errMsg);
        return;
      }

      // Clear cancel slot in parent context on completion, preserving post slot!
      updatePendingSlot('cancel', null, null);
    } finally {
      // Ref writes strictly guarded by controller identity and epoch (Issue 2 fix)
      if (activeCancelAbortRef.current === controller && epoch.current === currentEpoch) {
        activeCancelAbortRef.current = null;
        cancelInFlightRef.current = false;
        if (mountedRef.current && !mutationInFlightRef.current) {
          setInFlightAction(null);
          if (batchRef.current) resumeBatchReads(batchRef.current, currentEpoch, observed);
        }
      }
    }
  }, [base, applyBatchUpdate, pollReceiptUntilTerminal, tryRecoverReceipt, updatePendingSlot, batchReads, resumeBatchReads, stopPolling]);

  const loadBatchById = useCallback(
    async (batchId: string) => {
      stopPolling();
      if (batchReads.deferIfPaused(() => void loadBatchById(batchId))) return;
      epoch.current += 1;
      const currentEpoch = epoch.current;
      const observed = batchReads.revision;
      setLoading(true);
      setActionError('');

      try {
        const loaded = await requestJson<BatchView>(
          `${base}/batches/${encodeURIComponent(batchId)}`,
          'GET'
        );
        if (!mountedRef.current || epoch.current !== currentEpoch) return;
        const applied = applyBatchUpdate(loaded, currentEpoch, true);
        if (applied) {
          waitForBatchChange(loaded, observed, () => void pollBatchOnce(batchId, currentEpoch));
        } else {
          setActionError('本次添加已失效，请核实状态');
        }
      } catch (err) {
        if (!mountedRef.current || epoch.current !== currentEpoch) return;
        if (err instanceof ApiError && [401, 403, 404].includes(err.status ?? 0)) {
          applyBatchUpdate(null, currentEpoch, true);
          setActionError('找不到这次添加记录，或当前账号无权查看');
          return;
        }
        setActionError(err instanceof Error ? err.message : '无法读取添加记录');
        batchReads.wait(observed, () => void pollBatchOnce(batchId, currentEpoch), 4000, 4000);
      } finally {
        if (mountedRef.current && epoch.current === currentEpoch) {
          setLoading(false);
        }
      }
    },
    [base, waitForBatchChange, batchReads, pollBatchOnce, stopPolling, applyBatchUpdate]
  );

  // Instance change effect: clean abort, increment epoch, reset all states, restore initialPendingLocks if present (Issue 1, 4 fix)
  // MUST NOT depend on initialPendingLocks to prevent self-interruption loop!
  useEffect(() => {
    mountedRef.current = true;
    epoch.current += 1;
    const currentEpoch = epoch.current;
    const isDifferentScope = activeInstanceScopeRef.current !== instanceId;
    activeInstanceScopeRef.current = instanceId;

    if (isDifferentScope) {
      // Clean previous scope only when switching to a different instance
      activeMutationAbortRef.current?.abort();
      activeMutationAbortRef.current = null;
      activeCancelAbortRef.current?.abort();
      activeCancelAbortRef.current = null;
      stopPolling();

      applyBatchUpdate(null, currentEpoch, true);
      mutationInFlightRef.current = false;
      cancelInFlightRef.current = false;
      unknownPostLockRef.current = null;
      unknownCancelLockRef.current = null;
      pendingLocksRef.current = {
        instanceId,
        postRequestId: null,
        postBatchId: null,
        cancelRequestId: null,
        cancelBatchId: null,
      };
      setUnknownPostLocked(false);
      setUnknownPostRequestId(null);
      setUnknownCancelLocked(false);
      setUnknownCancelRequestId(null);
      setActionError('');
      setInFlightAction(null);
    }

    // Restore elevated instance pending locks for the current instance scope (StrictMode replay safe)
    const seed = initialPendingLocksRef.current;
    const hasExistingLock = Boolean(pendingLocksRef.current.postRequestId || pendingLocksRef.current.cancelRequestId);
    if (!hasExistingLock && seed && (!seed.instanceId || seed.instanceId === instanceId)) {
      if (seed.postRequestId || seed.cancelRequestId || seed.postBatchId || seed.cancelBatchId) {
        pendingLocksRef.current = {
          instanceId,
          postRequestId: seed.postRequestId ?? null,
          postBatchId: seed.postBatchId ?? null,
          cancelRequestId: seed.cancelRequestId ?? null,
          cancelBatchId: seed.cancelBatchId ?? null,
        };
        if (seed.postRequestId) {
          unknownPostLockRef.current = seed.postRequestId;
          setUnknownPostLocked(true);
          setUnknownPostRequestId(seed.postRequestId);
        }
        if (seed.cancelRequestId) {
          unknownCancelLockRef.current = seed.cancelRequestId;
          setUnknownCancelLocked(true);
          setUnknownCancelRequestId(seed.cancelRequestId);
        }
        if (seed.postBatchId || seed.cancelBatchId) {
          currentBatchIdRef.current = seed.postBatchId || seed.cancelBatchId || null;
        }
        if (seed.postRequestId || seed.cancelRequestId) {
          setActionError('存在未确认完成的处理请求，为防重复写入已锁定，请点击“核实状态”。');
        }
      }
    }

    return () => {
      mountedRef.current = false;
      epoch.current += 1;
      activeMutationAbortRef.current?.abort();
      activeCancelAbortRef.current?.abort();
      stopPolling();
      mutationInFlightRef.current = false;
      cancelInFlightRef.current = false;
    };
  }, [instanceId, stopPolling, applyBatchUpdate]);

  return {
    batch,
    loading,
    actionError,
    inFlightAction,
    unknownPostLocked,
    unknownPostRequestId,
    unknownCancelLocked,
    unknownCancelRequestId,
    createBatch,
    loadBatchById,
    selectOptional,
    startAcquisition,
    retryFiles,
    syncModrinth,
    uploadSingleFile,
    cancelBatch,
    resolveUnknownPost,
    setActionError,
    stopPolling,
  };
}
