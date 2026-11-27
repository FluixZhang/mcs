import type { BatchPhase } from './batchTypes';
import type { InstancePendingRequests } from './useAdditionBatch';

export function resolveInitialRecoverySeed(
  instanceId: string,
  initialBatchId?: string,
  initialPendingLocks?: InstancePendingRequests,
): { batchId?: string; hasLocks: boolean } {
  const isMatchingScope = !initialPendingLocks?.instanceId || initialPendingLocks.instanceId === instanceId;
  const hasLocks = Boolean(
    isMatchingScope &&
    (initialPendingLocks?.postRequestId ||
      initialPendingLocks?.cancelRequestId ||
      initialPendingLocks?.postBatchId ||
      initialPendingLocks?.cancelBatchId),
  );
  // Any pending seed strictly prioritizes its own pending scope!
  // If pending locks exist, only load its pending batchId (if any); if it's an unknown create with no batchId,
  // seedBatchId is undefined so we only recover the receipt, never loading unrelated initialBatchId B!
  const pendingBatchId = isMatchingScope
    ? initialPendingLocks?.postBatchId || initialPendingLocks?.cancelBatchId || undefined
    : undefined;
  return {
    batchId: hasLocks ? pendingBatchId : initialBatchId,
    hasLocks,
  };
}

export class ApiError extends Error {
  constructor(message: string, public status?: number) {
    super(message);
  }
}

export async function requestJson<T>(
  url: string,
  method = 'GET',
  body?: unknown,
  signal?: AbortSignal,
): Promise<T> {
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
    throw new ApiError(
      value?.message || (response.status === 401 ? '请重新登录' : '请求失败'),
      response.status,
    );
  }
  return value;
}

export const ACTIVE_BATCH_PHASES: ReadonlyArray<BatchPhase> = [
  'resolving_metadata',
  'selection_ready',
  'acquiring',
  'awaiting_files',
  'inspecting',
  'final_review',
];

export const NON_READY_BATCH_PHASES: ReadonlyArray<BatchPhase> = [
  'submitted',
  'completed',
  'expired',
  'stale',
  'cancelled',
  'unavailable',
  'failed',
  'recovery_required',
];

export function isBatchActivePhase(phase?: BatchPhase | null): boolean {
  return Boolean(phase && ACTIVE_BATCH_PHASES.includes(phase));
}
