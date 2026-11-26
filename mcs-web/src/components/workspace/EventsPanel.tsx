import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertCircle,
  AlertTriangle,
  FileText,
  Files,
  History,
  ListChecks,
  Loader2,
  RefreshCw,
  ScrollText,
  Search,
} from 'lucide-react';
import { lifecycleEventSummary, lifecycleOperationSummary } from './lifecyclePresentation';
import { eventKindLabel, getEventVisual } from './EventVisual';
import { ConfirmHistoryDelete } from './ConfirmHistoryDelete';
import { LogsPanel } from './LogsPanel';
import { ModAdditionsDialog } from './ModAdditionsDialog';
import { ModRecoveryDialog } from './ModRecoveryDialog';
import { OperationDetailView } from './OperationDetailView';
import { OperationLog } from './OperationLog';
import type { InstancePendingRequests } from './additions/useAdditionBatch';
import {
  cleanupLabel,
  extractOperationFiles,
  fetchInstanceOperations,
  fetchOperationDetail,
  formatOperationTimestamp,
  mergeOperationsHead,
  OperationApiError,
  operationKindLabel,
  operationOutcomeTone,
  operationPhaseLabel,
  operationProgressUnit,
  operationResultLabel,
  operationStatusMeta,
  type ActivitySummary,
  type Operation,
  type OperationDetail,
  type OperationStatus,
  type ResolveTarget,
} from './operationsTypes';

export interface InstanceEvent {
  id: number;
  kind: string;
  created_at: string;
  created_at_ms?: number | null;
  log_id: string | null;
  log_kind?: string | null;
  message: string;
  details: Record<string, unknown> | null;
}

interface Props {
  instanceId: string;
  serverState: string;
  activity?: ActivitySummary | null;
  recentOperations?: Operation[];
  visible?: boolean;
  mcVersion?: string;
  loader?: string;
  focusedLogId?: string | null;
  onLogFocusHandled?: () => void;
  focusedOperationId?: string | null;
  onOperationFocusHandled?: () => void;
  onOperationsChanged?: () => void;
  instancePendingLocks?: InstancePendingRequests;
  onPendingLocksChange?: (locks: InstancePendingRequests) => void;
}

type ViewMode = 'operations' | 'legacy-events' | 'run-logs';
type StatusFilter = 'all' | OperationStatus;

function legacyTimestamp(event: InstanceEvent): string {
  const number = event.created_at_ms ?? (/^\d+$/.test(event.created_at) ? Number(event.created_at) : null);
  const date = number === null ? new Date(event.created_at) : new Date(number);
  return Number.isNaN(date.getTime()) ? event.created_at : date.toLocaleString();
}


/** Unified workspace entry for Instance Operations, Internal Events, Legacy Events, and Run Logs. */
export const EventsPanel: React.FC<Props> = ({
  instanceId,
  serverState, activity, recentOperations, visible = true,
  mcVersion = '',
  loader = '',
  focusedLogId,
  onLogFocusHandled,
  focusedOperationId,
  onOperationFocusHandled,
  onOperationsChanged,
  instancePendingLocks,
  onPendingLocksChange,
}) => {
  const [viewMode, setViewMode] = useState<ViewMode>(() => (focusedLogId ? 'run-logs' : 'operations'));

  const [clearInstance, setClearInstance] = useState<string | null>(null);
  const [clearNotice, setClearNotice] = useState('');
  const [runsRevision, setRunsRevision] = useState(0);

  // Unified operations state
  const [statusFilter, setStatusFilter] = useState<StatusFilter>('all');
  const [opQuery, setOpQuery] = useState('');
  const [operations, setOperations] = useState<Operation[]>([]);
  const [nextBefore, setNextBefore] = useState<number | null>(null);
  const [opsLoading, setOpsLoading] = useState(true);
  const [opsLoadingMore, setOpsLoadingMore] = useState(false);
  const [opsError, setOpsError] = useState('');
  const [opsRevision, setOpsRevision] = useState(0);
  // The snapshot is only a preview. Fetch the complete filtered page when the preview changes.
  const headSignature = JSON.stringify([recentOperations, activity]);

  const [selectedOpId, setSelectedOpId] = useState<string | null>(() => focusedOperationId ?? null);
  const [opDetail, setOpDetail] = useState<OperationDetail | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState('');
  const [detailRevision, setDetailRevision] = useState(0);
  const [resumeBatchId, setResumeBatchId] = useState<string | null>(null);
  const [resumeMinimized, setResumeMinimized] = useState(false);
  const [resumeTaskId, setResumeTaskId] = useState<string | null>(null);
  const [recoveryUrl, setRecoveryUrl] = useState<string | null>(null);
  const resetTailRef = useRef(true);
  const listEpochRef = useRef(0);
  const loadMoreControllerRef = useRef<AbortController | null>(null);
  const detailSeqRef = useRef(0);
  const instanceIdRef = useRef(instanceId);
  const statusFilterRef = useRef(statusFilter);
  useEffect(() => { instanceIdRef.current = instanceId; }, [instanceId]);
  useEffect(() => { statusFilterRef.current = statusFilter; }, [statusFilter]);

  const resetListScope = useCallback(() => {
    listEpochRef.current += 1;
    loadMoreControllerRef.current?.abort();
    loadMoreControllerRef.current = null;
    setOpsLoadingMore(false);
    setOperations([]);
    setNextBefore(null);
    resetTailRef.current = true;
  }, []);

  // Legacy orphan events & run-logs state
  const [events, setEvents] = useState<InstanceEvent[]>([]);
  const [selectedEvent, setSelectedEvent] = useState<InstanceEvent | null>(null);
  const [runFocus, setRunFocus] = useState<string | null>(null);
  const [legacyQuery, setLegacyQuery] = useState('');
  const [legacyError, setLegacyError] = useState('');
  const [legacyLoading, setLegacyLoading] = useState(false);
  const [legacyRevision, setLegacyRevision] = useState(0);
  const [legacyLimit, setLegacyLimit] = useState(100);
  const [activeScanOp, setActiveScanOp] = useState<string | null>(null);

  // Reset on instance change
  useEffect(() => {
    resetListScope();
    setOpsError('');
    setOpQuery('');
    setClearInstance(null);
    setClearNotice('');
    setSelectedOpId(focusedOperationId ?? null);
    setOpDetail(null);
    setDetailError('');

    setSelectedEvent(null);
    setRunFocus(null);
    setLegacyQuery('');
    setEvents([]);
    setLegacyLimit(100);
    setLegacyError('');
    setResumeBatchId(null);
    setResumeTaskId(null);
    setResumeMinimized(false);
    setRecoveryUrl(null);
  }, [instanceId, resetListScope]);

  // Handle incoming run-log jump from ConsolePanel / HomePanel
  useEffect(() => {
    if (!focusedLogId) return;
    setViewMode('run-logs');
    setRunFocus(focusedLogId);
    onLogFocusHandled?.();
  }, [focusedLogId, onLogFocusHandled]);

  // Handle incoming operation jump from HomePanel / instance card
  useEffect(() => {
    if (!focusedOperationId) return;
    setViewMode('operations');
    if (statusFilterRef.current !== 'all') {
      resetListScope();
      setStatusFilter('all');
    }
    setSelectedOpId(focusedOperationId);
    setDetailRevision((v) => v + 1);
    onOperationFocusHandled?.();
  }, [focusedOperationId, onOperationFocusHandled, resetListScope]);

  const handleStatusFilterChange = useCallback(
    (nextFilter: StatusFilter) => {
      if (nextFilter === statusFilterRef.current) return;
      resetListScope();
      setStatusFilter(nextFilter);
    },
    [resetListScope],
  );

  useEffect(() => {
    if (!visible || viewMode !== 'operations') return;
    const controller = new AbortController();
    const expectedEpoch = listEpochRef.current;
    const expectedInstance = instanceId;
    const expectedFilter = statusFilter;
    setOpsLoading(true);
    let timer: number | undefined, loading = false, forbidden = false;

    const load = async () => {
      clearTimeout(timer);
      if (loading || forbidden || document.hidden || controller.signal.aborted) return;
      loading = true;
      try {
        const statusParam = expectedFilter === 'all' ? undefined : expectedFilter;
        const page = await fetchInstanceOperations(expectedInstance, { status: statusParam, limit: 100 }, controller.signal);
        if (
          controller.signal.aborted ||
          listEpochRef.current !== expectedEpoch ||
          instanceIdRef.current !== expectedInstance ||
          statusFilterRef.current !== expectedFilter
        ) {
          return;
        }

        const shouldReset = resetTailRef.current || page.next_before === null;
        resetTailRef.current = false;
        setOperations((prev) => mergeOperationsHead(prev, page.items, shouldReset));
        if (shouldReset) {
          setNextBefore(page.next_before);
        }
        setOpsError('');

        setSelectedOpId((current) => {
          if (current) return current;
          return page.items.length > 0 ? page.items[0].id : null;
        });
      } catch (err) {
        if (
          !controller.signal.aborted &&
          listEpochRef.current === expectedEpoch &&
          instanceIdRef.current === expectedInstance
        ) {
          if (err instanceof OperationApiError && (err.status === 404 || err.status === 403)) {
            forbidden = true;
            setOperations([]);
            setNextBefore(null);
            setOpDetail(null);
            setOpsError('当前实例操作记录不可用或无权访问');
            setOpsLoading(false);
            return;
          }
          setOpsError(err instanceof Error ? err.message : '无法读取操作列表');
        }
      } finally {
        if (
          !controller.signal.aborted &&
          listEpochRef.current === expectedEpoch &&
          instanceIdRef.current === expectedInstance
        ) {
          loading = false; setOpsLoading(false);
          // The four-item preview cannot invalidate all historical entries.
          // Reconcile the head infrequently while visible; manual refresh resets the tail and cursor.
          if (!forbidden && !document.hidden) timer = window.setTimeout(load, 30000);
        }
      }
    };

    document.addEventListener('visibilitychange', load);
    void load();
    return () => {
      clearTimeout(timer); controller.abort();
      document.removeEventListener('visibilitychange', load);
    };
  }, [instanceId, serverState, statusFilter, opsRevision, viewMode, headSignature, visible]);

  // Cleanup any pending load-more request on unmount
  useEffect(() => () => { loadMoreControllerRef.current?.abort(); }, []);

  // Load more older operations using next_before cursor with scope & abort protection
  const handleLoadMoreOps = useCallback(async () => {
    if (!nextBefore || opsLoadingMore) return;
    loadMoreControllerRef.current?.abort();
    const controller = new AbortController();
    loadMoreControllerRef.current = controller;

    const expectedEpoch = listEpochRef.current;
    const expectedInstance = instanceId;
    const expectedFilter = statusFilter;
    const cursor = nextBefore;

    setOpsLoadingMore(true);
    try {
      const statusParam = expectedFilter === 'all' ? undefined : expectedFilter;
      const page = await fetchInstanceOperations(
        expectedInstance,
        {
          status: statusParam,
          before: cursor,
          limit: 100,
        },
        controller.signal,
      );
      if (
        controller.signal.aborted ||
        loadMoreControllerRef.current !== controller ||
        listEpochRef.current !== expectedEpoch ||
        instanceIdRef.current !== expectedInstance ||
        statusFilterRef.current !== expectedFilter
      ) {
        return;
      }

      setOperations((prev) => {
        const seen = new Set(prev.map((op) => op.id));
        const appended = page.items.filter((op) => !seen.has(op.id));
        return [...prev, ...appended].sort((a, b) => b.sequence - a.sequence);
      });
      setNextBefore(page.next_before);
      setOpsError('');
    } catch (err) {
      if (
        !controller.signal.aborted &&
        loadMoreControllerRef.current === controller &&
        listEpochRef.current === expectedEpoch &&
        instanceIdRef.current === expectedInstance
      ) {
        if (err instanceof OperationApiError && (err.status === 404 || err.status === 403)) {
          setNextBefore(null);
          setOpsError('更早的操作记录不可用或无权访问');
          return;
        }
        setOpsError(err instanceof Error ? err.message : '加载更多操作失败');
      }
    } finally {
      if (loadMoreControllerRef.current === controller) {
        loadMoreControllerRef.current = null;
        setOpsLoadingMore(false);
      }
    }
  }, [instanceId, nextBefore, opsLoadingMore, statusFilter]);

  // Load & poll selected operation detail with monotonic seq + AbortController
  useEffect(() => {
    const seq = ++detailSeqRef.current;
    if (viewMode !== 'operations' || !selectedOpId) {
      setOpDetail(null);
      setDetailError('');
      setDetailLoading(false);
      return;
    }

    const expectedInstance = instanceId;
    const expectedOpId = selectedOpId;
    // Clear stale detail from a previously selected operation immediately so it never flashes during load.
    setOpDetail((curr) => (curr?.operation.id === expectedOpId ? curr : null));
    setDetailError('');
    setDetailLoading(true);

    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;

    const loadDetail = async () => {
      try {
        const data = await fetchOperationDetail(expectedInstance, expectedOpId, controller.signal);
        if (controller.signal.aborted || detailSeqRef.current !== seq) return;
        setOpDetail(data);
        setDetailError('');
        setOperations((prev) => {
          if (statusFilterRef.current !== 'all' && data.operation.status !== statusFilterRef.current) {
            return prev;
          }
          const idx = prev.findIndex((item) => item.id === data.operation.id);
          if (idx === -1) return prev;
          const next = [...prev];
          next[idx] = data.operation;
          return next;
        });

        const shouldPoll =
          data.operation.status !== 'finished' || data.operation.cleanup === 'pending';
        if (shouldPoll) {
          timer = setTimeout(() => void loadDetail(), 2000);
        }
      } catch (err) {
        if (!controller.signal.aborted && detailSeqRef.current === seq) {
          if (err instanceof OperationApiError && (err.status === 404 || err.status === 403)) {
            // Stop retrying and never leak or retain an inaccessible owner-private record.
            setOpDetail(null);
            setOperations((prev) => prev.filter((item) => item.id !== expectedOpId));
            setDetailError('该操作记录不存在或当前账号无权查看');
            return;
          }
          setDetailError(err instanceof Error ? err.message : '无法读取操作详情');
        }
      } finally {
        if (!controller.signal.aborted && detailSeqRef.current === seq) {
          setDetailLoading(false);
        }
      }
    };

    void loadDetail();
    return () => {
      controller.abort();
      if (timer) clearTimeout(timer);
    };
  }, [instanceId, selectedOpId, detailRevision, viewMode]);

  const handleOperationDeleted = useCallback(
    (deletedId: string) => {
      setOperations((prev) => {
        const remaining = prev.filter((item) => item.id !== deletedId);
        setSelectedOpId((curr) => (curr === deletedId ? (remaining[0]?.id ?? null) : curr));
        return remaining;
      });
      setOpDetail((curr) => (curr?.operation.id === deletedId ? null : curr));
      resetTailRef.current = true;
      setOpsRevision((v) => v + 1);
      onOperationsChanged?.();
    },
    [onOperationsChanged],
  );

  // Legacy orphan events loader (active only in legacy-events mode)
  useEffect(() => {
    if (viewMode !== 'legacy-events') return;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    setLegacyLoading(true);
    const load = async () => {
      let stopPolling = false;
      try {
        const response = await fetch(
          `/api/instances/${encodeURIComponent(instanceId)}/events?limit=${legacyLimit}`,
          { credentials: 'same-origin', signal: controller.signal },
        );
        const body = await response.json().catch(() => null);
        if (response.status === 404 || response.status === 403) {
          stopPolling = true;
          if (!controller.signal.aborted) {
            setEvents([]);
            setSelectedEvent(null);
            setLegacyError('事件记录不可用或当前账号无权查看');
            setLegacyLoading(false);
          }
          return;
        }
        if (!response.ok) throw new Error(body?.message || '无法读取事件');
        const rows = Array.isArray(body) ? body : body?.events;
        if (!Array.isArray(rows)) throw new Error('事件响应格式不正确');
        if (!controller.signal.aborted) {
          setEvents(rows);
          setLegacyError('');
        }
      } catch (err) {
        if (!controller.signal.aborted) {
          setLegacyError(err instanceof Error ? err.message : '无法读取事件');
        }
      } finally {
        if (!controller.signal.aborted) {
          setLegacyLoading(false);
          if (!stopPolling) timer = setTimeout(load, 3000);
        }
      }
    };
    void load();
    return () => {
      controller.abort();
      if (timer) clearTimeout(timer);
    };
  }, [instanceId, serverState, legacyRevision, legacyLimit, viewMode]);

  useEffect(() => {
    setActiveScanOp(null);
    if (viewMode !== 'legacy-events' || selectedEvent?.log_kind !== 'scan' || !selectedEvent.log_id) return;
    const logId = selectedEvent.log_id;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const loadStatus = async () => {
      try {
        const response = await fetch(`/api/instances/${encodeURIComponent(instanceId)}/mods/sync`, {
          credentials: 'same-origin',
          signal: controller.signal,
        });
        if (!response.ok) throw new Error('无法读取操作状态');
        const body = await response.json();
        if (controller.signal.aborted) return;
        const task = [body.sync, body.diagnosis].find((item) => item?.id === logId);
        const live = !!task && ['queued', 'running'].includes(task.status);
        setActiveScanOp(live ? `${instanceId}:${logId}` : null);
        if (live) timer = setTimeout(loadStatus, 2000);
      } catch {
        if (!controller.signal.aborted) setActiveScanOp(null);
      }
    };
    void loadStatus();
    return () => {
      controller.abort();
      if (timer) clearTimeout(timer);
    };
  }, [instanceId, selectedEvent?.log_kind, selectedEvent?.log_id, legacyRevision, viewMode]);

  const visibleOperations = useMemo(() => {
    const q = opQuery.trim().toLowerCase();
    if (!q) return operations;
    return operations.filter((op) => {
      const fileSummary = extractOperationFiles(op);
      const fileText = fileSummary.files.join(' ');
      const text = `${operationKindLabel(op.kind)} ${op.kind} ${lifecycleOperationSummary(op)} ${operationPhaseLabel(op.phase)} ${op.phase} ${op.result ? operationResultLabel(op.result.code, op.kind) : ''} ${op.result?.code ?? ''} ${op.source_id} ${op.id} ${fileText}`.toLowerCase();
      return text.includes(q);
    });
  }, [operations, opQuery]);

  const visibleLegacyEvents = useMemo(
    () =>
      events.filter((ev) =>
        `${eventKindLabel(ev.kind)} ${ev.kind} ${ev.message} ${lifecycleEventSummary(ev)}`.toLowerCase().includes(legacyQuery.trim().toLowerCase()),
      ),
    [events, legacyQuery],
  );

  const selectedEventSummary = selectedEvent ? lifecycleEventSummary(selectedEvent) : '';
  const legacyIsScanOperation = Boolean(selectedEvent?.log_id && selectedEvent.log_kind === 'scan');

  return (
    <section className="mc-panel space-y-4 p-4 sm:p-5" data-testid="events-panel">
      <header className="mc-section-header -mx-4 -mt-4 mb-4 px-4 py-3 sm:-mx-5 sm:-mt-5 sm:px-5 flex-wrap gap-3">
        <div className="flex flex-wrap items-center gap-3">
          <h2 className="flex items-center gap-2 mc-section-title text-sm">
            <History size={18} />
            实例操作与事件
          </h2>
          {activity && (activity.running > 0 || activity.blocked > 0 || activity.cleanup_pending > 0) && (
            <div className="flex flex-wrap items-center gap-1.5 text-[10px] font-mono-code">
              {activity.running > 0 && (
                <span className="mc-pill mc-pill-running !text-[10px]">
                  进行中 {activity.running}
                </span>
              )}
              {activity.blocked > 0 && (
                <span className="mc-pill mc-pill-warning !text-[10px]">
                  待处理 {activity.blocked}
                </span>
              )}
              {activity.cleanup_pending > 0 && (
                <span className="mc-pill mc-pill-danger !text-[10px]">
                  待清理 {activity.cleanup_pending}
                </span>
              )}
            </div>
          )}
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {resumeMinimized && (resumeTaskId || resumeBatchId) && (
            <button type="button" className="ui-btn mc-btn mc-btn-gray" onClick={() => setResumeMinimized(false)}>恢复添加模组</button>
          )}
          <div role="tablist" aria-label="视图切换" className="flex border border-black bg-[#151813] p-0.5 text-xs font-mono-code">
            <button
              type="button"
              role="tab"
              aria-selected={viewMode === 'operations'}
              onClick={() => setViewMode('operations')}
              className={`px-2.5 py-1 flex items-center gap-1.5 transition-colors cursor-pointer ${
                viewMode === 'operations' ? 'bg-[#242823] text-[#e5c158] font-bold' : 'text-[#8e9988] hover:text-white'
              }`}
            >
              <ListChecks size={13} />
              操作记录
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={viewMode === 'legacy-events'}
              onClick={() => setViewMode('legacy-events')}
              className={`px-2.5 py-1 flex items-center gap-1.5 transition-colors cursor-pointer ${
                viewMode === 'legacy-events' ? 'bg-[#242823] text-[#e5c158] font-bold' : 'text-[#8e9988] hover:text-white'
              }`}
            >
              <History size={13} />
              历史事件流
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={viewMode === 'run-logs'}
              onClick={() => setViewMode('run-logs')}
              className={`px-2.5 py-1 flex items-center gap-1.5 transition-colors cursor-pointer ${
                viewMode === 'run-logs' ? 'bg-[#242823] text-[#e5c158] font-bold' : 'text-[#8e9988] hover:text-white'
              }`}
            >
              <ScrollText size={13} />
              运行日志
            </button>
          </div>

          <button
            type="button"
            aria-label="刷新"
            disabled={(viewMode === 'operations' && opsLoading) || (viewMode === 'legacy-events' && legacyLoading)}
            title={
              (viewMode === 'operations' && opsLoading) || (viewMode === 'legacy-events' && legacyLoading)
                ? '正在刷新列表…'
                : '刷新当前视图'
            }
            className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
            onClick={() => {
              onOperationsChanged?.();
              if (viewMode === 'operations') {
                listEpochRef.current += 1;
                loadMoreControllerRef.current?.abort();
                loadMoreControllerRef.current = null;
                setOpsLoadingMore(false);
                resetTailRef.current = true;
                setOpsRevision((v) => v + 1);
                setDetailRevision((v) => v + 1);
              } else if (viewMode === 'legacy-events') {
                setLegacyRevision((v) => v + 1);
              } else setRunsRevision((v) => v + 1);
            }}
          >
            <RefreshCw
              size={13}
              className={
                (viewMode === 'operations' && opsLoading) || (viewMode === 'legacy-events' && legacyLoading)
                  ? 'animate-spin'
                  : ''
              }
            />
            刷新
          </button>
          <button
            type="button"
            disabled={(viewMode === 'operations' && opsLoading) || (viewMode === 'legacy-events' && legacyLoading)}
            title="清理当前实例可删除的操作历史与事件流"
            className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
            onClick={() => { setClearInstance(instanceId); setClearNotice(''); }}
          >
            清理历史
          </button>
        </div>
      </header>
      {clearNotice && <p role="status" className="text-xs text-[#a9da78]">{clearNotice}</p>}
      {clearInstance === instanceId && <ConfirmHistoryDelete title="清理操作历史" url={`/api/instances/${encodeURIComponent(instanceId)}/operations`} onClose={() => setClearInstance(null)} onDone={(result) => {
        setClearInstance(null);
        resetListScope(); setSelectedOpId(null); setOpDetail(null);
        setEvents([]); setSelectedEvent(null); setRunFocus(null); setLegacyLimit(100);
        setLegacyRevision(v => v + 1); setOpsRevision(v => v + 1); setDetailRevision(v => v + 1);
        setClearNotice(`已清理操作记录 ${result?.cleared_operations ?? 0} 条、历史事件 ${result?.cleared_events ?? 0} 条。${result?.skipped_operations ? `已跳过受保护操作 ${result.skipped_operations} 条。` : ''}运行日志已保留。`);
        onOperationsChanged?.();
      }}>清理当前实例（{instanceId}）的操作历史和历史事件流？可删除的操作及其关联数据将按逐条删除处理；运行日志、进行中或受保护的操作会保留。此操作无法撤销。</ConfirmHistoryDelete>}

      {/* Mode 1: Unified Operations + Detail */}
      {viewMode === 'operations' && (
        <>
          {opsError && (
            <div role="alert" className="flex items-start gap-2 border-2 border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a]">
              <AlertCircle size={14} className="shrink-0 mt-0.5" />
              <span>{opsError}</span>
            </div>
          )}

          <div className="grid items-start gap-4 lg:grid-cols-[minmax(250px,320px)_minmax(0,1fr)]">
            {/* Left column: Three-state filter + Search + Paginated operation list */}
            <div className="overflow-hidden mc-panel-sub">
              <div className="grid grid-cols-4 border-b border-black bg-[#151813] text-[10px] font-mono-code">
                {(
                  [
                    { id: 'all', label: '全部' },
                    { id: 'running', label: '进行中' },
                    { id: 'blocked', label: '待处理' },
                    { id: 'finished', label: '已结束' },
                  ] as const
                ).map((tab) => (
                  <button
                    key={tab.id}
                    type="button"
                    aria-pressed={statusFilter === tab.id}
                    onClick={() => handleStatusFilterChange(tab.id)}
                    className={`py-2 px-1 text-center transition-colors border-b-2 ${
                      statusFilter === tab.id
                        ? 'border-[#e5c158] bg-[#242823] text-[#f1f3ec] font-bold'
                        : 'border-transparent text-[#8e9988] hover:text-[#d3d9ce]'
                    }`}
                  >
                    {tab.label}
                  </button>
                ))}
              </div>

              <label className="flex items-center gap-2 border-b border-black p-2.5 text-[#819873]">
                <Search size={14} className="shrink-0" />
                <input
                  aria-label="搜索操作记录"
                  className="w-full bg-transparent text-xs text-[#b9cdb0] outline-none"
                  value={opQuery}
                  onChange={(e) => setOpQuery(e.target.value)}
                  placeholder="搜索操作类型、阶段或 ID"
                />
              </label>

              <div className="mc-scrollbar max-h-[65vh] overflow-auto">
                {!visibleOperations.length ? (
                  <div className="p-8 text-center text-xs text-[#8e9988]">
                    {opsLoading
                      ? '正在读取操作记录…'
                      : opsError
                        ? '暂时无法读取操作记录'
                        : opQuery.trim()
                          ? '没有匹配的操作记录'
                          : statusFilter === 'all'
                            ? '暂无操作记录（部分历史孤立事件可在“历史事件流”查看）'
                            : '当前状态下暂无操作记录'}
                  </div>
                ) : (
                  visibleOperations.map((op) => {
                    const meta = operationStatusMeta(op.status);
                    const tone = operationOutcomeTone(op);
                    const isSelected = selectedOpId === op.id;
                    const cleanupMeta = cleanupLabel(op.cleanup);
                    const fileSummary = extractOperationFiles(op);
                    const lifecycleSummary = lifecycleOperationSummary(op);
                    const outcomeText =
                      op.status === 'finished' && op.result
                        ? operationResultLabel(op.result.code, op.kind)
                        : operationPhaseLabel(op.phase);
                    const outcomeColor =
                      tone === 'danger'
                        ? 'text-[#ff7373]'
                        : tone === 'warning' || tone === 'blocked'
                          ? 'text-[#e8c252]'
                          : tone === 'active'
                            ? 'text-[#5fd4f0]'
                            : tone === 'success'
                              ? 'text-[#7be068]'
                              : 'text-[#9aa695]';

                    return (
                      <button
                        type="button"
                        key={op.id}
                        aria-pressed={isSelected}
                        data-operation-id={op.id}
                        onClick={() => setSelectedOpId(op.id)}
                        className="ui-choice block w-full min-w-0 border-b border-black px-3 py-2.5 text-left"
                      >
                        <div className="flex items-center justify-between gap-2">
                          <span className="flex items-center gap-1.5 min-w-0">
                            <span className={`w-2 h-2 shrink-0 ${meta.dotClass} ${meta.pulse ? 'animate-pulse' : ''}`} />
                            <span className="truncate text-xs font-medium text-[#e8ece1]">
                              {operationKindLabel(op.kind)}
                            </span>
                          </span>
                          <span className={`shrink-0 border px-1.5 py-0.5 font-pixel text-[8px] ${meta.badgeClass}`}>
                            {meta.label}
                          </span>
                        </div>

                        <div className="mt-1 flex items-center justify-between gap-2 text-[11px] font-mono-code">
                          <span className={`truncate ${outcomeColor}`}>{outcomeText}</span>
                          {op.progress && (
                            <span className="shrink-0 text-[10px] text-[#8e9988]">
                              {op.progress.completed}
                              {op.progress.total !== null ? `/${op.progress.total}` : ''} {operationProgressUnit(op.progress.unit)}
                            </span>
                          )}
                        </div>

                        {lifecycleSummary && <p className="mt-1 text-[11px] text-[#b4c6a9]">{lifecycleSummary}</p>}

                        {fileSummary.isFileOperation && fileSummary.files.length === 1 && (
                          <div className="mt-1 flex items-center gap-1.5 text-[10px] font-mono-code text-[#a4ad9f]">
                            <FileText size={10} className="shrink-0 text-[#8ea083]" />
                            <span className="truncate" title={fileSummary.files[0]}>
                              {fileSummary.files[0]}
                            </span>
                          </div>
                        )}

                        {fileSummary.isFileOperation && fileSummary.files.length > 1 && (
                          <details
                            className="mt-1 text-[10px] font-mono-code text-[#9cae91]"
                            onClick={(e) => e.stopPropagation()}
                          >
                            <summary className="cursor-pointer select-none hover:text-white flex items-center gap-1">
                              <Files size={10} className="shrink-0 text-[#8ea083]" />
                              <span>涉及文件（{fileSummary.totalCount} 项{fileSummary.truncated ? ' · 已截断' : ''}）</span>
                            </summary>
                            <div className="mt-1 space-y-0.5 max-h-24 overflow-y-auto mc-scrollbar pl-2 border-l border-[#3a4436] text-[#c0ccc0]">
                              {fileSummary.files.map((file, i) => (
                                <div key={i} className="truncate" title={file}>
                                  {file}
                                </div>
                              ))}
                            </div>
                          </details>
                        )}

                        {op.cleanup !== 'retained' && (
                          <div className="mt-1 flex items-center gap-1 text-[10px] font-mono-code text-[#ff8888]">
                            <AlertTriangle size={11} className="shrink-0" />
                            <span>{cleanupMeta.label}</span>
                          </div>
                        )}

                        <div className="mt-1 flex items-center justify-between gap-2 font-mono-code text-[9px] text-[#819176]">
                          <span className="truncate">{formatOperationTimestamp(op.started_at)}</span>
                          <span className="shrink-0">#{op.sequence}</span>
                        </div>
                      </button>
                    );
                  })
                )}
              </div>

              {nextBefore !== null && (
                <button
                  type="button"
                  disabled={opsLoadingMore}
                  onClick={() => void handleLoadMoreOps()}
                  className="mc-btn mc-btn-gray w-full !p-2.5 !text-[10px] flex items-center justify-center gap-1.5 disabled:opacity-50"
                >
                  {opsLoadingMore && <Loader2 size={12} className="animate-spin" />}
                  {opsLoadingMore ? '加载中…' : '加载更早操作记录'}
                </button>
              )}
            </div>

            {/* Right column: Operation Detail */}
            <div className="min-w-0">
              <OperationDetailView
                instanceId={instanceId}
                serverState={serverState}
                detail={opDetail}
                loading={detailLoading}
                error={detailError}
                onRefresh={() => {
                  listEpochRef.current += 1;
                  loadMoreControllerRef.current?.abort();
                  loadMoreControllerRef.current = null;
                  setOpsLoadingMore(false);
                  resetTailRef.current = true;
                  setOpsRevision((v) => v + 1);
                  setDetailRevision((v) => v + 1);
                }}
                onDeleted={handleOperationDeleted}
                onJumpToLegacyRunLog={(logId) => {
                  setRunFocus(logId);
                  setViewMode('run-logs');
                }}
                onResumeOperation={(_op, target: ResolveTarget) => {
                  if (target.kind !== 'recovery') {
                    setResumeMinimized(false);
                    if (resumeBatchId || resumeTaskId) return; // Restore the mounted session without interrupting it.
                  }
                  if (target.kind === 'batch') {
                    setResumeTaskId(null);
                    setResumeBatchId(target.batchId);
                  } else if (target.kind === 'task') {
                    setResumeBatchId(null);
                    setResumeTaskId(target.taskId);
                  } else if (target.kind === 'recovery') {
                    setRecoveryUrl(target.url);
                  }
                }}
              />
            </div>
          </div>
        </>
      )}

      {/* Mode 2: Legacy Event Timeline (compatible with orphan/historical events) */}
      {viewMode === 'legacy-events' && (
        <>
          {legacyError && (
            <div role="alert" className="flex items-start gap-2 border-2 border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a]">
              <AlertCircle size={14} className="shrink-0" />
              {legacyError}
            </div>
          )}
          <div className="grid items-start gap-4 lg:grid-cols-[minmax(220px,280px)_minmax(0,1fr)]">
            <div className="overflow-hidden mc-panel-sub">
              <label className="flex items-center gap-2 border-b border-black p-3 text-[#819873]">
                <Search size={14} />
                <input
                  aria-label="搜索历史事件"
                  className="w-full bg-transparent text-xs text-[#b9cdb0] outline-none"
                  value={legacyQuery}
                  onChange={(e) => setLegacyQuery(e.target.value)}
                  placeholder="搜索历史事件或消息"
                />
              </label>
              <div className="mc-scrollbar max-h-[65vh] overflow-auto">
                {!visibleLegacyEvents.length && (
                  <div className="p-8 text-center text-xs text-[#8e9988]">
                    {legacyLoading
                      ? '正在读取历史事件…'
                      : legacyError
                        ? '暂时无法读取事件'
                        : legacyQuery.trim()
                          ? '没有匹配的事件'
                          : '暂无历史事件'}
                  </div>
                )}
                {visibleLegacyEvents.map((event) => {
                  const eventSummary = lifecycleEventSummary(event);
                  const visual = getEventVisual(event.kind);
                  const Icon = visual.Icon;
                  return (
                    <button
                      type="button"
                      key={event.id}
                      aria-pressed={selectedEvent?.id === event.id}
                      title={event.message}
                      className={`block w-full min-w-0 border-b border-black border-l-2 px-2.5 py-2 text-left hover:bg-[#2e352b] ${
                        selectedEvent?.id === event.id
                          ? 'bg-[#2a3524] border-l-[#87cf69]'
                          : 'border-l-transparent'
                      }`}
                      onClick={() => {
                        setSelectedEvent(event);
                        setRunFocus(event.log_kind === 'scan' ? null : event.log_id);
                      }}
                    >
                      <span className="flex items-center gap-1.5 min-w-0 text-[11px]" style={{ color: visual.color }}>
                        <Icon size={13} className="shrink-0" />
                        <span className="truncate font-medium">{eventKindLabel(event.kind)}</span>
                      </span>
                      <span className="mt-1 block truncate text-[11px] text-[#9cb195]">{event.message}</span>
                      {eventSummary && <span className="block text-[10px] text-[#9cb195]">{eventSummary}</span>}
                      <span className="mt-1 block font-mono-code text-[9px] text-[#819176]">
                        {legacyTimestamp(event)}
                        {event.log_id && ` · ${event.log_kind === 'scan' ? '任务日志' : '运行日志'}`}
                      </span>
                    </button>
                  );
                })}
              </div>
              {events.length >= legacyLimit && legacyLimit < 500 && (
                <button
                  type="button"
                  className="mc-btn mc-btn-gray w-full !p-3 !text-[10px]"
                  onClick={() => setLegacyLimit((value) => Math.min(500, value + 100))}
                >
                  加载更多
                </button>
              )}
            </div>
            <div className="min-w-0 space-y-3">
              {selectedEvent && (
                <div className="mc-panel-sub select-text p-3 text-xs text-[#b4c6a9]">
                  <div className="font-medium">
                    {eventKindLabel(selectedEvent.kind)} · {legacyTimestamp(selectedEvent)}
                  </div>
                  <div className="mt-2 whitespace-pre-wrap break-words">{selectedEvent.message}</div>
                  {selectedEventSummary && <p className="mt-2">{selectedEventSummary}</p>}
                  {typeof selectedEvent.details?.error === 'string' && (
                    <div className="mt-2 text-[#daa88f]">{selectedEvent.details.error}</div>
                  )}
                </div>
              )}
              {legacyIsScanOperation ? (
                <OperationLog
                  key={`${instanceId}:${selectedEvent!.log_id}`}
                  instanceId={instanceId}
                  logId={selectedEvent!.log_id!}
                  live={activeScanOp === `${instanceId}:${selectedEvent!.log_id}`}
                />
              ) : selectedEvent && !selectedEvent.log_id ? (
                <div className="border-2 border-dashed border-[#46543b] p-8 text-center text-xs text-[#859b78]">
                  此事件未关联独立日志
                </div>
              ) : (
                <LogsPanel
                  embedded
                  key={`${instanceId}:${selectedEvent?.id ?? 'runs'}`}
                  instanceId={instanceId}
                  serverState={serverState}
                  focusedLogId={runFocus}
                  onLogFocusHandled={() => setRunFocus(null)}
                />
              )}
            </div>
          </div>
        </>
      )}

      {/* Mode 3: Direct Server Run Logs browser */}
      {viewMode === 'run-logs' && (
        <LogsPanel
          embedded
          manageRuns
          refreshRevision={runsRevision}
          key={`${instanceId}:direct-runs`}
          instanceId={instanceId}
          serverState={serverState}
          focusedLogId={runFocus}
          onLogFocusHandled={() => setRunFocus(null)}
        />
      )}
      {/* Batch / Local Upload Resume Modal (reuses ModAdditionsDialog; never builds a second executor) */}
      {(resumeBatchId || resumeTaskId) && (
        <ModAdditionsDialog
          key={resumeBatchId ? `batch:${resumeBatchId}` : `task:${resumeTaskId}`}
          instanceId={instanceId}
          mcVersion={mcVersion}
          loader={loader}
          minimized={resumeMinimized}
          onMinimize={() => setResumeMinimized(true)}
          initialBatchId={resumeBatchId ?? undefined}
          initialTaskId={resumeTaskId ?? undefined}
          initialPendingLocks={resumeBatchId ? instancePendingLocks : undefined}
          onPendingLocksChange={onPendingLocksChange}
          onClose={() => {
            setResumeBatchId(null);
            setResumeTaskId(null);
            resetTailRef.current = true;
            setOpsRevision((v) => v + 1);
            setDetailRevision((v) => v + 1);
            onOperationsChanged?.();
          }}
          onTaskStarted={() => {
            setResumeBatchId(null);
            setResumeTaskId(null);
            resetTailRef.current = true;
            setOpsRevision((v) => v + 1);
            setDetailRevision((v) => v + 1);
            onOperationsChanged?.();
          }}
        />
      )}

      {/* Publication Recovery Modal (GET .../recovery -> POST .../recovery/confirm) */}
      {recoveryUrl && (
        <ModRecoveryDialog
          instanceId={instanceId}
          recoveryUrl={recoveryUrl}
          onClose={() => {
            setRecoveryUrl(null);
            resetTailRef.current = true;
            setOpsRevision((v) => v + 1);
            setDetailRevision((v) => v + 1);
            onOperationsChanged?.();
          }}
          onResolved={() => {
            resetTailRef.current = true;
            setOpsRevision((v) => v + 1);
            setDetailRevision((v) => v + 1);
            onOperationsChanged?.();
          }}
        />
      )}
    </section>
  );
};
