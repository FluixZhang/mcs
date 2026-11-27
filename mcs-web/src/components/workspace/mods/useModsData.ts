import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useModResource } from '../useModResource';
import type { useModsStream } from '../useModsStream';
import type { AdditionTask } from '../modAdditionsTypes';
import type { BatchView } from '../additions/batchTypes';
import {
  ApiFailure,
  requestModApi,
  type BatchSummary,
  type ModsInformation,
  type ModTasks,
  type UnifiedTaskItem,
} from './modsTypes';

interface UseModsDataParams {
  instanceId: string;
  base: string;
  stream: ReturnType<typeof useModsStream>;
  additionsOpen: boolean;
  additionsInitialBatchId?: string;
  mutationsRevision: number;
  upgradeInventoryRevision: number;
}

export function useModsData({
  instanceId,
  base,
  stream,
  additionsOpen,
  additionsInitialBatchId,
  mutationsRevision,
  upgradeInventoryRevision,
}: UseModsDataParams) {
  const [data, setData] = useState<ModsInformation | null>(null);
  const [tasks, setTasks] = useState<ModTasks>({});
  const [additionsTasks, setAdditionsTasks] = useState<AdditionTask[]>([]);
  const [readError, setReadError] = useState('');
  const [syncError, setSyncError] = useState('');
  const [tasksError, setTasksError] = useState('');
  const [taskRefresh, setTaskRefresh] = useState(0);
  const [syncRefresh, setSyncRefresh] = useState(0);
  const [inventoryChange, setInventoryChange] = useState(0);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [batchViews, setBatchViews] = useState<Record<string, BatchSummary>>({});
  // Preserve the dialog’s batch selection and request receipts while minimized.
  const [dialogBatch, setDialogBatch] = useState<string | null>(null);
  const batchTickets = useRef(new Map<string, number>());
  const wasActiveRef = useRef(false);

  const statusError = syncError || tasksError;

  const mergeBatch = useCallback((batch: BatchSummary) => {
    setBatchViews(old => {
      const prev = old[batch.batch_id];
      // The execution task can change projected phase/expiry without writing
      // the batch record. An equal record revision is not an equal view.
      if (
        prev &&
        (prev.revision > batch.revision ||
          (prev.revision === batch.revision &&
            prev.phase === batch.phase &&
            prev.expires_at_ms === batch.expires_at_ms))
      ) {
        return old;
      }
      return {
        ...old,
        [batch.batch_id]: {
          batch_id: batch.batch_id,
          revision: batch.revision,
          phase: batch.phase,
          expires_at_ms: batch.expires_at_ms,
        },
      };
    });
  }, []);

  const onBatchSnapshot = useCallback(
    (batch: BatchView | null) => {
      if (!batch || batch.instance_id === instanceId) {
        setDialogBatch(batch?.batch_id ?? null);
        if (batch) {
          batchTickets.current.delete(batch.batch_id);
          mergeBatch(batch);
        }
      }
    },
    [instanceId, mergeBatch]
  );

  const allTasks = useMemo(() => {
    const list: UnifiedTaskItem[] = [];
    if (tasks.sync) list.push(tasks.sync);
    if (tasks.diagnosis) list.push(tasks.diagnosis);
    for (const t of additionsTasks) {
      if (!list.some(item => item.id === t.id)) {
        list.push({
          id: t.id,
          kind: t.kind,
          status: t.status,
          phase: t.phase,
          total: t.total,
          completed: t.completed,
          current_file: t.current_file,
          error: t.error,
          cancel_requested: t.cancel_requested,
          log_id: t.log_id,
          changed_files: t.changed_files,
          refresh_error: t.refresh_error,
          plan_expires_at_ms: t.plan?.expires_at_ms ?? t.plan_expires_at_ms ?? null,
          community_failure: t.community_failure,
          batch_id: t.batch_id,
        });
      }
    }
    return list;
  }, [tasks, additionsTasks]);

  useEffect(() => {
    const now = Date.now();
    const futureExpiries = allTasks
      .filter(t => t.status === 'succeeded' && t.phase === 'plan_ready' && t.plan_expires_at_ms != null)
      .map(t => t.plan_expires_at_ms!)
      .filter(ms => ms > now);
    if (futureExpiries.length === 0) return;
    const earliest = Math.min(...futureExpiries);
    const timer = setTimeout(() => {
      setNowMs(Date.now());
    }, Math.max(0, earliest - Date.now() + 25));
    return () => clearTimeout(timer);
  }, [allTasks, nowMs]);

  const activeTasks = useMemo(
    () => allTasks.filter(t => ['queued', 'running'].includes(t.status)),
    [allTasks]
  );

  const inventoryReady = useModResource(
    instanceId,
    stream.enabled,
    `${stream.token('inventory')}:${inventoryChange}`,
    stream.live,
    async signal => {
      try {
        const information = await requestModApi<ModsInformation>(base, 'GET', undefined, signal);
        if (
          !Array.isArray(information.mods) ||
          !information.counts ||
          (information.instance_id && information.instance_id !== instanceId)
        ) {
          throw Error('模组清单无效');
        }
        if (!signal.aborted) {
          setData(information);
          setReadError('');
        }
      } catch (cause) {
        if (!signal.aborted) setReadError(cause instanceof Error ? cause.message : '读取模组信息失败');
        throw cause;
      }
    },
    30000
  );

  const syncReady = useModResource(
    instanceId,
    stream.enabled,
    `${stream.token('sync')}:${syncRefresh}`,
    stream.live,
    async signal => {
      try {
        const value = await requestModApi<ModTasks>(`${base}/sync`, 'GET', undefined, signal);
        if (!signal.aborted) {
          setTasks(value);
          setSyncError('');
        }
      } catch (cause) {
        if (!signal.aborted) {
          setSyncError(`任务状态读取失败：${cause instanceof Error ? cause.message : '请重试'}`);
        }
        throw cause;
      }
    },
    2500
  );

  const tasksReady = useModResource(
    instanceId,
    stream.enabled,
    `${stream.token('tasks')}:${taskRefresh}`,
    stream.live,
    async signal => {
      try {
        const value = await requestModApi<{ tasks: AdditionTask[] }>(
          `${base}/additions/tasks`,
          'GET',
          undefined,
          signal
        );
        if (!Array.isArray(value?.tasks)) throw Error('添加任务清单无效');
        if (!signal.aborted) {
          setAdditionsTasks(value.tasks);
          setTasksError('');
          setNowMs(Date.now());
        }
      } catch (cause) {
        if (!signal.aborted) {
          setTasksError(`任务状态读取失败：${cause instanceof Error ? cause.message : '请重试'}`);
        }
        throw cause;
      }
    },
    2500
  );

  const ownedBatch = additionsOpen ? dialogBatch || additionsInitialBatchId : undefined;
  const recentBatchIds = useMemo(
    () => [...new Set(additionsTasks.map(t => t.batch_id).filter((id): id is string => !!id))].sort(),
    [additionsTasks]
  );
  const batchIds = recentBatchIds.filter(id => id !== ownedBatch);

  useEffect(() => {
    const keep = new Set(recentBatchIds);
    if (ownedBatch) keep.add(ownedBatch);
    for (const id of batchTickets.current.keys()) if (!keep.has(id)) batchTickets.current.delete(id);
    setBatchViews(old =>
      Object.keys(old).some(id => !keep.has(id))
        ? Object.fromEntries(Object.entries(old).filter(([id]) => keep.has(id)))
        : old
    );
  }, [recentBatchIds, ownedBatch]);

  const batchesVerified = useModResource(
    instanceId,
    stream.enabled && batchIds.length > 0,
    `${stream.token('batch')}:${JSON.stringify(batchIds)}`,
    stream.live,
    async signal => {
      // The recent task list is bounded. Limit concurrent reads, not the number
      // of batches examined: a quiet healthy connection may not send another frame.
      const ids = batchIds;
      for (let i = 0; i < ids.length && !signal.aborted; i += 4) {
        await Promise.all(
          ids.slice(i, i + 4).map(async id => {
            const ticket = (batchTickets.current.get(id) ?? 0) + 1;
            batchTickets.current.set(id, ticket);
            try {
              const b = await requestModApi<BatchSummary>(
                `${base}/additions/batches/${encodeURIComponent(id)}`,
                'GET',
                undefined,
                signal
              );
              if (b.batch_id !== id || typeof b.phase !== 'string') throw Error('添加批次状态无效');
              if (!signal.aborted && batchTickets.current.get(id) === ticket) mergeBatch(b);
            } catch (cause) {
              if (!(cause instanceof ApiFailure && [404, 410].includes(cause.status ?? 0))) throw cause;
              if (!signal.aborted && batchTickets.current.get(id) === ticket) {
                setBatchViews(old => {
                  if (!old[id]) return old;
                  const next = { ...old };
                  delete next[id];
                  return next;
                });
              }
            }
          })
        );
      }
    }
  );

  useEffect(() => {
    if (wasActiveRef.current && !activeTasks.length && !stream.live) {
      setInventoryChange(v => v + 1);
    }
    wasActiveRef.current = !!activeTasks.length;
  }, [activeTasks.length, stream.live]);

  useEffect(() => {
    if (!stream.live && (mutationsRevision || upgradeInventoryRevision)) {
      setInventoryChange(v => v + 1);
    }
  }, [mutationsRevision, upgradeInventoryRevision]);

  const invalidateInventory = useCallback(() => setInventoryChange(v => v + 1), []);
  const statusReady = syncReady && tasksReady;
  const batchesReady = batchIds.length === 0 || batchesVerified;

  return {
    data,
    setData,
    tasks,
    additionsTasks,
    setAdditionsTasks,
    readError,
    statusError,
    setTaskRefresh,
    setSyncRefresh,
    invalidateInventory,
    nowMs,
    batchViews,
    setDialogBatch,
    onBatchSnapshot,
    ownedBatch,
    batchesVerified,
    batchesReady,
    allTasks,
    activeTasks,
    inventoryReady,
    statusReady,
  };
}
