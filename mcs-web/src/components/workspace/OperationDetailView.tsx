import React, { useEffect, useState } from 'react';
import {
  AlertCircle,
  AlertTriangle,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Clock,
  Copy,
  FileText,
  Folder,
  FolderKanban,
  History,
  Loader2,
  Play,
  RefreshCw,
  ScrollText,
  ShieldAlert,
  Trash2,
  XCircle,
} from 'lucide-react';
import { lifecycleEventSummary, lifecycleKindLabels, lifecycleOperationSummary, lifecycleResultSummary } from './lifecyclePresentation';
import { eventKindLabel, getEventVisual } from './EventVisual';
import { PatchOperationPanel } from './files/PatchTaskPanel';
import { LogsPanel } from './LogsPanel';
import { OperationLog } from './OperationLog';
import { WorkspaceDialog } from './WorkspaceDialog';
import {
  classifyResolveTarget,
  cleanupLabel,
  deleteInstanceOperation,
  executeOperationCancel,
  extractOperationFiles,
  formatOperationTimestamp,
  isStructuredFileItem,
  issueCodeLabel,
  normalizeItemResult,
  OperationApiError,
  operationKindLabel,
  operationOutcomeTone,
  operationPhaseLabel,
  operationProgressUnit,
  operationResultLabel,
  operationStatusMeta,
  resolveEffectiveCancelAction,
  resolveResumeButtonLabel,
  type NormalizedItemResult,
  type Operation,
  type OperationDetail,
  type OperationFileSummary,
  type OperationIssue,
  type OperationLogRef,
  type ResolveTarget,
} from './operationsTypes';

interface OperationDetailViewProps {
  instanceId: string;
  serverState: string;
  detail: OperationDetail | null;
  loading: boolean;
  error: string;
  onRefresh: () => void;
  onDeleted: (operationId: string) => void;
  onJumpToLegacyRunLog?: (logId: string) => void;
  onResumeOperation?: (operation: Operation, target: ResolveTarget) => void;
}

const PAYLOAD_FIELD_LABELS: Record<string, string> = {
  exit_code: '退出码',
  error: '错误信息',
  reason: '原因',
  message: '说明',
  changed_files: '变更文件',
  files: '文件列表',
  file_names: '文件名列表',
  file_name: '文件名',
  filename: '文件名',
  path: '文件路径',
  destination: '目标路径',
  source: '源文件路径',
  item_count: '条目总数',
  item_result_count: '条目总数',
  items_truncated: '条目已截断',
  item_result_limit: '单次条目上限',
  bytes: '字节大小',
  requires_reload: '需重新加载',
  committed: '已持久化写入',
  action: '操作类型',
  label: '操作名称',
  http_status: 'HTTP 状态码',
  old_revision: '操作前版本',
  new_revision: '操作后版本',
  revision: '文件版本',
  conflict: '冲突状态',
  operation: '操作动作',
  actor: '操作者',
  unified_operation_id: '统一操作 ID',
  audit_pending: '审计待同步',
  durability_warning: '持久化风险提示',
  summary: '操作摘要',
  provider: '平台',
  project_id: '项目 ID',
  version_id: '版本 ID',
  mod_count: '模组数',
  total: '总计',
  completed: '已完成',
  failed: '失败数',
  skipped: '跳过数',
  duration_ms: '耗时 (ms)',
  batch_id: '安装编号',
  task_id: '任务编号',
  item_ids: '相关模组编号',
  file_ids: '相关文件编号',
  severity: '级别',
  source_task_id: '源任务 ID',
  execution_task_id: '安装任务编号',
  blocker_count: '阻塞项数',
  risk_codes: '风险项代码',
  cancel_requested: '已请求取消',
  cancelled: '已取消',
  changes_may_have_committed: '变更可能已写入',
  automatic_retry: '允许自动重试',
  refresh_error: '后续分析提示',
};

function isNonEmptyPlainObject(value: unknown): value is Record<string, unknown> {
  return Boolean(value && typeof value === 'object' && !Array.isArray(value) && Object.keys(value as object).length > 0);
}

function formatScalar(value: unknown, key: string): string {
  if (key === 'severity' && typeof value === 'string') {
    return ({ blocker: '必须处理', warning: '提醒', info: '提示' } as Record<string, string>)[value] ?? value;
  }
  if (value === null || value === undefined) return '—';
  if (typeof value === 'boolean') return value ? '是' : '否';
  if (typeof value === 'number') return String(value);
  if (typeof value === 'string') return value || '—';
  if (Array.isArray(value)) {
    if (value.length === 0) return '无';
    if (value.every((v) => typeof v === 'string' || typeof v === 'number' || typeof v === 'boolean')) {
      return value.map(String).join('、');
    }
  }
  try {
    return JSON.stringify(value, null, 2);
  } catch {
    return String(value);
  }
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

const fileItemToneClass = (tone?: string) => {
  switch (tone) {
    case 'success':
      return 'border-[#2b5924] bg-[#162414] text-[#9bd983]';
    case 'warning':
      return 'border-[#7a5a1a] bg-[#2e2410] text-[#e5c158]';
    case 'danger':
      return 'border-[#6b2b2b] bg-[#2a1212] text-[#ff8888]';
    case 'neutral':
    default:
      return 'border-[#3b4238] bg-[#171b15] text-[#b9c2b4]';
  }
};

const CollapsibleOperationFiles: React.FC<{ summary: OperationFileSummary }> = ({ summary }) => {
  const [expanded, setExpanded] = useState(false);
  const [query, setQuery] = useState('');
  const [copiedAll, setCopiedAll] = useState(false);
  const [copiedIndex, setCopiedIndex] = useState<number | null>(null);

  const handleCopyAll = async () => {
    if (!summary.files.length) return;
    try {
      await navigator.clipboard.writeText(summary.files.join('\n'));
      setCopiedAll(true);
      setTimeout(() => setCopiedAll(false), 2000);
    } catch {
      // ignore
    }
  };

  const handleCopyOne = async (text: string, idx: number) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedIndex(idx);
      setTimeout(() => setCopiedIndex(null), 2000);
    } catch {
      // ignore
    }
  };

  const filteredFiles = query.trim()
    ? summary.files.filter((f) => f.toLowerCase().includes(query.trim().toLowerCase()))
    : summary.files;

  const itemsBySource = new Map<string, NormalizedItemResult>();
  for (const item of summary.items) {
    if (item.source) itemsBySource.set(item.source, item);
    else if (item.file) itemsBySource.set(item.file, item);
  }

  return (
    <div className="space-y-2.5 border border-[#2b3327] bg-[#121610] p-3 text-xs font-mono-code" data-testid="collapsible-operation-files">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2 min-w-0">
          <FolderKanban size={15} className="shrink-0 text-[#87cf69]" />
          <span className="font-pixel text-xs text-[#e5c158]">
            {summary.actionLabel || '文件操作'}涉及文件
          </span>
          <span className="border border-[#384234] bg-[#182016] px-1.5 py-0.5 text-[10px] text-[#8fdf76]">
            共 {summary.totalCount} 项
          </span>
          {summary.bytes !== null && (
            <span className="text-[10px] text-[#9cae91]">
              大小：{formatBytes(summary.bytes)}
            </span>
          )}
          {summary.destination && (
            <span className="text-[10px] text-[#a4ad9f] truncate max-w-xs" title={summary.destination}>
              目标：{summary.destination}
            </span>
          )}
        </div>

        <div className="flex items-center gap-2 shrink-0">
          {summary.files.length > 0 && (
            <button
              type="button"
              className="mc-btn mc-btn-gray !px-2 !py-1 !text-[10px] flex items-center gap-1"
              onClick={() => void handleCopyAll()}
              title="复制全部文件路径"
            >
              {copiedAll ? <Check size={11} className="text-[#87cf69]" /> : <Copy size={11} />}
              <span>{copiedAll ? '已复制路径' : '复制全部路径'}</span>
            </button>
          )}
          <button
            type="button"
            className="mc-btn mc-btn-gray !px-2 !py-1 !text-[10px] flex items-center gap-1"
            onClick={() => setExpanded(!expanded)}
          >
            <ChevronDown size={12} className={`transform transition-transform ${expanded ? 'rotate-180' : ''}`} />
            <span>{expanded ? '折叠文件列表' : `展开文件列表 (${summary.totalCount})`}</span>
          </button>
        </div>
      </div>

      {summary.truncated && (
        <div className="border border-[#7a5a1a] bg-[#2e2410] px-2.5 py-1 text-[10px] text-[#e5c158] flex items-center gap-1.5">
          <AlertTriangle size={12} className="shrink-0" />
          <span>共 {summary.totalCount} 项，已展示前 {summary.itemLimit} 项明细。</span>
        </div>
      )}

      {summary.message && (
        <div className="text-[11px] text-[#cad8c2]">
          {summary.message}
        </div>
      )}
      {summary.reason && (
        <div className="text-[11px] text-[#ff8888]">
          原因：{summary.reason}
        </div>
      )}

      {!expanded && (
        <div
          className="cursor-pointer border border-dashed border-[#344030] bg-[#161a14] px-2.5 py-1.5 text-[11px] text-[#9cae91] hover:text-white flex items-center justify-between"
          onClick={() => setExpanded(true)}
        >
          <span className="truncate">
            {summary.files.slice(0, 3).join('、')}
            {summary.totalCount > 3 ? ` 等共 ${summary.totalCount} 项` : ''}
          </span>
          <span className="text-[10px] text-[#87cf69] underline shrink-0 ml-2">点击展开</span>
        </div>
      )}

      {expanded && (
        <div className="space-y-2 pt-1">
          {summary.files.length > 5 && (
            <input
              type="text"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="过滤涉及的文件名称或路径..."
              className="w-full border border-black bg-[#0d100c] px-2.5 py-1 text-[11px] text-[#cad8c2] placeholder-[#5c6955] focus:outline-none focus:border-[#87cf69]"
            />
          )}

          <div className="max-h-60 overflow-y-auto mc-scrollbar space-y-1 border border-black bg-[#0d100c] p-2">
            {filteredFiles.length === 0 ? (
              <div className="p-3 text-center text-[#717d6b] text-[10px]">
                {query ? '没有匹配的文件' : '无文件条目'}
              </div>
            ) : (
              filteredFiles.map((path, idx) => {
                const item = itemsBySource.get(path);
                const hasTransferDest = item?.destination && item.destination !== path;
                const isDir = item?.kind === 'directory';

                return (
                  <div
                    key={`${path}-${idx}`}
                    className="flex flex-wrap items-center justify-between gap-1.5 border border-[#1e261a] bg-[#141812] px-2 py-1 hover:bg-[#1a2117] transition-colors"
                  >
                    <div className="flex items-center gap-1.5 min-w-0 flex-1">
                      {isDir ? (
                        <Folder size={12} className="shrink-0 text-[#e5c158]" />
                      ) : (
                        <FileText size={12} className="shrink-0 text-[#8ea083]" />
                      )}
                      <span className="break-all text-[#e2e8dd]" title={path}>
                        {path}
                      </span>
                      {hasTransferDest && (
                        <>
                          <span className="text-[#8e9988] shrink-0">→</span>
                          <span className="break-all text-[#9cd983]" title={item!.destination!}>
                            {item!.destination}
                          </span>
                        </>
                      )}
                    </div>

                    <div className="flex items-center gap-1.5 shrink-0">
                      {item?.statusLabel && (
                        <span
                          className={`border px-1.5 py-0.2 text-[9px] ${fileItemToneClass(item.statusTone)}`}
                        >
                          {item.statusLabel}
                        </span>
                      )}
                      <button
                        type="button"
                        className="text-[10px] text-[#87cf69] hover:text-white p-0.5"
                        onClick={() => void handleCopyOne(hasTransferDest ? `${path} -> ${item!.destination}` : path, idx)}
                        title="复制文件路径"
                      >
                        {copiedIndex === idx ? <Check size={11} className="text-[#87cf69]" /> : <Copy size={11} />}
                      </button>
                    </div>
                  </div>
                );
              })
            )}
          </div>

          <div className="flex justify-end pt-1">
            <button
              type="button"
              className="mc-btn mc-btn-gray !px-2.5 !py-1 !text-[10px]"
              onClick={() => setExpanded(false)}
            >
              收起文件列表
            </button>
          </div>
        </div>
      )}
    </div>
  );
};

const StructuredPayload: React.FC<{ value: unknown; emptyText?: string }> = ({ value, emptyText }) => {
  if (value === null || value === undefined) {
    return emptyText ? <p className="text-[11px] font-mono-code text-[#8e9988]">{emptyText}</p> : null;
  }
  if (Array.isArray(value)) {
    if (value.length === 0) {
      return emptyText ? <p className="text-[11px] font-mono-code text-[#8e9988]">{emptyText}</p> : null;
    }
    return (
      <pre className="max-h-48 overflow-auto mc-scrollbar border border-black bg-[#10130f] p-2.5 text-[11px] font-mono-code text-[#cad8c2] whitespace-pre-wrap break-all">
        {JSON.stringify(value, null, 2)}
      </pre>
    );
  }
  if (typeof value === 'object') {
    const entries = Object.entries(value as Record<string, unknown>).filter(([, v]) => v !== undefined);
    if (entries.length === 0) {
      return emptyText ? <p className="text-[11px] font-mono-code text-[#8e9988]">{emptyText}</p> : null;
    }
    const summaryEntry = entries.find(([k]) => k === 'summary');
    const filteredEntries = summaryEntry ? entries.filter(([k]) => k !== 'summary') : entries;

    const scalars = filteredEntries.filter(
      ([, v]) =>
        v === null ||
        typeof v === 'string' ||
        typeof v === 'number' ||
        typeof v === 'boolean' ||
        (Array.isArray(v) && v.every((x) => typeof x === 'string' || typeof x === 'number')),
    );
    const complex = filteredEntries.filter(([k]) => !scalars.some(([sk]) => sk === k));
    return (
      <div className="space-y-2">
        {summaryEntry && typeof summaryEntry[1] === 'object' && summaryEntry[1] !== null && (
          <div className="border border-[#2b3327] bg-[#121610] p-2.5 space-y-1.5">
            <div className="text-[10px] font-pixel text-[#87cf69]">操作摘要</div>
            <StructuredPayload value={summaryEntry[1]} />
          </div>
        )}
        {scalars.length > 0 && (
          <dl className="grid grid-cols-1 sm:grid-cols-2 gap-2 text-[11px] font-mono-code">
            {scalars.map(([key, val]) => (
              <div key={key} className="border border-[#2b3327] bg-[#131711] px-2.5 py-1.5 min-w-0">
                <dt className="text-[10px] text-[#7f8a78]">{PAYLOAD_FIELD_LABELS[key] ?? key}</dt>
                <dd className="mt-0.5 text-[#e2e8dd] break-words whitespace-pre-wrap">{formatScalar(val, key)}</dd>
              </div>
            ))}
          </dl>
        )}
        {complex.length > 0 && (
          <details className="text-[11px] font-mono-code text-[#9cae91]">
            <summary className="cursor-pointer select-none text-[#8e9988] hover:text-white">
              展开结构化明细（{complex.length} 项）
            </summary>
            <pre className="mt-2 max-h-56 overflow-auto mc-scrollbar border border-black bg-[#10130f] p-2.5 text-[11px] text-[#cad8c2] whitespace-pre-wrap break-all">
              {JSON.stringify(Object.fromEntries(complex), null, 2)}
            </pre>
          </details>
        )}
      </div>
    );
  }
  return <p className="text-[11px] font-mono-code text-[#cad8c2] break-words">{String(value)}</p>;
};

const IssueList: React.FC<{ items: OperationIssue[]; variant: 'blocker' | 'issue' }> = ({ items, variant }) => {
  if (items.length === 0) return null;
  const isBlocker = variant === 'blocker';
  return (
    <div className="space-y-2">
      {items.map((item, idx) => (
        <div
          key={`${item.code}-${idx}`}
          className={`border p-3 text-xs space-y-2 ${
            isBlocker
              ? 'border-[#7a5a1a] bg-[#2a2212] text-[#f2d388]'
              : 'border-[#5a4232] bg-[#241b16] text-[#ebd2be]'
          }`}
        >
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="flex items-center gap-1.5 font-bold" title={item.code}>
              {isBlocker ? <ShieldAlert size={14} className="shrink-0" /> : <AlertTriangle size={14} className="shrink-0" />}
              <span>{issueCodeLabel(item.code)}</span>
            </span>
          </div>
          <StructuredPayload value={item.payload} />
          <details className="text-[10px] font-mono-code opacity-80">
            <summary className="cursor-pointer select-none hover:text-white">技术代码与原始详情</summary>
            <div className="mt-1 border border-black bg-[#10130f] p-2 text-[#b9c2b4] space-y-1">
              <div>问题代码：{item.code}</div>
              {item.payload !== null && item.payload !== undefined && (
                <pre className="whitespace-pre-wrap break-all">{JSON.stringify(item.payload, null, 2)}</pre>
              )}
            </div>
          </details>
        </div>
      ))}
    </div>
  );
};

function outcomeToneBadgeClass(op: Operation): string {
  switch (operationOutcomeTone(op)) {
    case 'active':
      return 'mc-pill-running';
    case 'blocked':
      return 'mc-pill-warning';
    case 'danger':
      return 'mc-pill-danger';
    case 'warning':
      return 'mc-pill-warning';
    case 'success':
      return 'mc-pill-success';
    case 'neutral':
    default:
      return 'mc-pill-neutral';
  }
}

export const OperationDetailView: React.FC<OperationDetailViewProps> = ({
  instanceId,
  serverState,
  detail,
  loading,
  error,
  onRefresh,
  onDeleted,
  onJumpToLegacyRunLog,
  onResumeOperation,
}) => {
  const operation = detail?.operation ?? null;
  const [selectedLogKey, setSelectedLogKey] = useState<string | null>(null);
  const [confirmDeleteOpen, setConfirmDeleteOpen] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState('');
  const [cancelling, setCancelling] = useState(false);
  const [cancelError, setCancelError] = useState('');
  const [cancelNotice, setCancelNotice] = useState('');

  useEffect(() => {
    setConfirmDeleteOpen(false);
    setDeleteError('');
    setDeleting(false);
    setCancelling(false);
    setCancelError('');
    setCancelNotice('');
    // A poll may add linked logs; keep the reader's choice within this operation.
    setSelectedLogKey(null);
  }, [operation?.id]);

  const handleDelete = async () => {
    if (!operation || !operation.capabilities.delete || deleting) return;
    setDeleting(true);
    setDeleteError('');
    try {
      await deleteInstanceOperation(instanceId, operation.id);
      setConfirmDeleteOpen(false);
      onDeleted(operation.id);
    } catch (err) {
      const msg = err instanceof Error ? err.message : '删除操作记录失败';
      setDeleteError(msg);
      // Reload detail/list so updated cleanup=failed or state conflict is reflected immediately.
      onRefresh();
    } finally {
      setDeleting(false);
    }
  };
  const handleCancelOperation = async () => {
    if (!operation || cancelling) return;
    const action = resolveEffectiveCancelAction(operation.capabilities);
    if (!action) return;
    setCancelling(true);
    setCancelError('');
    setCancelNotice('');
    try {
      await executeOperationCancel(action);
      setCancelNotice('已请求取消，正在等待当前步骤结束。');
      onRefresh();
    } catch (err) {
      if (err instanceof OperationApiError && (err.status === 404 || err.status === 403)) {
        setCancelError('该操作已不存在或当前账号无权取消');
        onRefresh();
        return;
      }
      setCancelError(err instanceof Error ? err.message : '发送取消请求失败');
      onRefresh();
    } finally {
      setCancelling(false);
    }
  };

  if (loading && !operation) {
    return (
      <div className="mc-panel-sub p-10 flex items-center justify-center gap-2 text-xs font-mono-code text-[#8e9988]">
        <Loader2 size={15} className="animate-spin text-[#87cf69]" />
        <span>正在读取操作详情…</span>
      </div>
    );
  }

  if (error && !operation) {
    return (
      <div role="alert" className="border-2 border-[#684333] bg-[#2b211a] p-4 text-xs text-[#edb49a] flex items-center justify-between gap-3">
        <span className="flex items-center gap-2">
          <AlertCircle size={15} className="shrink-0" />
          <span>{error}</span>
        </span>
        <button type="button" onClick={onRefresh} className="mc-btn mc-btn-gray !px-2.5 !py-1 !text-[10px]">
          重试
        </button>
      </div>
    );
  }

  if (!operation || !detail) {
    return (
      <div className="border-2 border-dashed border-[#46543b] p-10 text-center text-xs font-mono-code text-[#859b78]">
        请在左侧选择一条操作记录以查看状态、内部事件、日志与结构化结果
      </div>
    );
  }

  const lifecycleSummary = lifecycleOperationSummary(operation);
  const lifecycleResult = lifecycleResultSummary(operation);
  const isLifecycle = Object.hasOwn(lifecycleKindLabels, operation.kind);
  const statusMeta = operationStatusMeta(operation.status);
  const fileSummary = extractOperationFiles(operation);
  const cleanupMeta = cleanupLabel(operation.cleanup);
  const cancelAction = resolveEffectiveCancelAction(operation.capabilities);
  const resolveTarget = classifyResolveTarget(operation.capabilities, operation.context);

  const resumeButtonLabel = resolveResumeButtonLabel(operation, resolveTarget);
  const progressPct =
    operation.progress && operation.progress.total && operation.progress.total > 0
      ? Math.max(0, Math.min(100, Math.round((operation.progress.completed / operation.progress.total) * 100)))
      : null;

  const activeLog: OperationLogRef | null =
    operation.logs.find((entry) => `${entry.kind}:${entry.id}` === selectedLogKey) ??
    operation.logs[0] ??
    null;

  const dependsOnId =
    typeof operation.context?.depends_on === 'string' && operation.context.depends_on.trim()
      ? operation.context.depends_on.trim()
      : null;
  const parentTaskId =
    (typeof operation.context?.parent_operation_id === 'string' && operation.context.parent_operation_id.trim()) ||
    (typeof operation.context?.source_task_id === 'string' && operation.context.source_task_id.trim()) ||
    null;

  return (
    <div className="mc-fade-in space-y-3" data-testid="operation-detail-view">
      {/* Header summary card */}
      <div className="mc-panel-sub p-4 space-y-3">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="min-w-0 space-y-1.5">
            <div className="flex flex-wrap items-center gap-2">
              <span className={`inline-flex items-center gap-1.5 border px-2 py-0.5 font-pixel text-[9px] ${statusMeta.badgeClass}`}>
                <span className={`w-2 h-2 ${statusMeta.dotClass} ${statusMeta.pulse ? 'animate-pulse' : ''}`} />
                {statusMeta.label}
              </span>
              <h3 className="text-sm sm:text-base font-bold text-[#e5c158]">
                {operationKindLabel(operation.kind)}
              </h3>
              <span className={`mc-pill ${outcomeToneBadgeClass(operation)}`}>
                {operation.status === 'finished' && operation.result
                  ? operationResultLabel(operation.result.code, operation.kind)
                  : operationPhaseLabel(operation.phase)}
              </span>
              {operation.cleanup !== 'retained' && (
                <span className={`border px-2 py-0.5 font-mono-code text-[10px] ${cleanupMeta.toneClass}`}>
                  {cleanupMeta.label}
                </span>
              )}
              {dependsOnId && (
                <span
                  className={`mc-pill !py-0 !text-[10px] ${operation.status === 'running' ? 'mc-pill-running' : 'mc-pill-neutral'}`}
                  title={`前置任务：${dependsOnId}`}
                >
                  前置任务 {dependsOnId}
                </span>
              )}
              {parentTaskId && parentTaskId !== dependsOnId && (
                <span
                  className="mc-pill mc-pill-neutral !py-0 !text-[10px]"
                  title={`所属任务：${parentTaskId}`}
                >
                  所属任务 {parentTaskId}
                </span>
              )}
            </div>
            <details className="mc-disclosure font-mono-code text-[11px] text-[#8e9988]">
              <summary className="hover:text-[#cad8c2]">
                <ChevronRight size={11} className="mc-disclosure-chevron" />
                <span>记录信息 (#{operation.sequence})</span>
              </summary>
              <div className="mt-1.5 flex flex-wrap items-center gap-x-4 gap-y-1 border border-[#262e23] bg-[#131711] px-2.5 py-1.5 font-mono-code text-[11px] text-[#9aa695]">
                <span>操作 ID：{operation.id}</span>
                <span>序号：#{operation.sequence}</span>
                <span>来源：{operation.source_id}</span>
                {isLifecycle && typeof operation.context?.actor === 'string' && (
                  <span>触发者：{operation.context.trigger === 'daily' ? '定时调度器' : operation.context.actor}</span>
                )}
                {isLifecycle && typeof operation.context?.run_id === 'string' && (
                  <span className="break-all">原运行 ID：{operation.context.run_id}</span>
                )}
                {typeof operation.context?.batch_id === 'string' && operation.context.batch_id && (
                  <span>安装编号：{operation.context.batch_id}</span>
                )}
                {typeof operation.context?.source_task_id === 'string' &&
                  operation.context.source_task_id &&
                  operation.context.source_task_id !== operation.context?.task_id && (
                    <span>源任务：{operation.context.source_task_id}</span>
                  )}
                {typeof operation.context?.task_id === 'string' && operation.context.task_id && (
                  <span>任务：{operation.context.task_id}</span>
                )}
                {typeof operation.context?.execution_task_id === 'string' && operation.context.execution_task_id && (
                  <span>安装任务：{operation.context.execution_task_id}</span>
                )}
                {typeof operation.context?.plan_id === 'string' && operation.context.plan_id && (
                  <span>计划：{operation.context.plan_id}</span>
                )}
              </div>
            </details>
          </div>

          <div className="flex flex-wrap items-center gap-1.5 shrink-0">
            {onResumeOperation && operation.status !== 'finished' && resolveTarget && resolveTarget.kind !== 'unsupported' && resumeButtonLabel && (
              <button
                type="button"
                data-testid="operation-resolve-btn"
                onClick={() => onResumeOperation?.(operation, resolveTarget)}
                className={`ui-btn ui-btn-sm ${operation.status === 'blocked' ? 'mc-btn-green' : ''}`}
              >
                <Play size={13} />
                {resumeButtonLabel}
              </button>
            )}
            {operation.kind !== 'patch_apply' && operation.status !== 'finished' && cancelAction && (
              <button
                type="button"
                data-testid="operation-cancel-btn"
                disabled={cancelling}
                title={cancelling ? '正在提交取消请求…' : '取消当前操作'}
                onClick={() => void handleCancelOperation()}
                className="ui-btn ui-btn-sm mc-btn-red"
              >
                {cancelling ? <Loader2 size={13} className="animate-spin" /> : <XCircle size={13} />}
                {cancelling ? '正在取消…' : operation.kind === 'mod_install_batch' ? '取消安装' : '取消操作'}
              </button>
            )}
            <button
              type="button"
              onClick={onRefresh}
              disabled={loading}
              className="ui-btn ui-btn-sm"
              title={loading ? '正在刷新操作详情…' : '刷新操作详情'}
            >
              <RefreshCw size={13} className={loading ? 'animate-spin' : ''} />
              刷新
            </button>
            {operation.capabilities.delete && (
              <button
                type="button"
                data-testid="operation-delete-btn"
                onClick={() => {
                  setDeleteError('');
                  setConfirmDeleteOpen(true);
                }}
                disabled={deleting}
                title={deleting ? '正在删除操作记录…' : operation.cleanup === 'failed' ? '重试清理独占资源并删除记录' : '删除操作记录'}
                className="ui-btn ui-btn-sm mc-btn-red"
              >
                {deleting ? <Loader2 size={13} className="animate-spin" /> : <Trash2 size={13} />}
                {operation.cleanup === 'failed' ? '重试清理并删除' : '删除记录'}
              </button>
            )}
          </div>
        </div>

        {lifecycleSummary && <p className="text-xs text-[#b4c6a9]">{lifecycleSummary}</p>}

        {/* Compact Timestamps strip */}
        <div className="flex flex-wrap items-center gap-x-5 gap-y-1.5 border border-black bg-[#141712] px-3 py-2 font-mono-code text-[11px] text-[#cad8c2]">
          <span className="inline-flex items-center gap-1.5">
            <Clock size={11} className="text-[#7f8a78]" />
            <span className="text-[#7f8a78]">开始</span>
            <span>{formatOperationTimestamp(operation.started_at)}</span>
          </span>
          <span className="inline-flex items-center gap-1.5">
            <span className="text-[#7f8a78]">更新</span>
            <span>{formatOperationTimestamp(operation.updated_at)}</span>
          </span>
          <span className="inline-flex items-center gap-1.5">
            <span className="text-[#7f8a78]">结束</span>
            <span>{operation.finished_at ? formatOperationTimestamp(operation.finished_at) : '进行中'}</span>
          </span>
        </div>

        {/* Progress */}
        {operation.kind !== 'patch_apply' && operation.progress && (
          <div className="border border-black bg-[#141712] p-2.5 space-y-1.5">
            <div className="flex items-center justify-between text-[11px] font-mono-code text-[#cad8c2]">
              <span>进度（{operationPhaseLabel(operation.phase)}）</span>
              <span>
                {operation.progress.completed}
                {operation.progress.total !== null ? ` / ${operation.progress.total}` : ''} {operationProgressUnit(operation.progress.unit)}
                {progressPct !== null ? ` (${progressPct}%)` : ''}
              </span>
            </div>
            <div className="mc-progress-bar w-full">
              {progressPct !== null ? (
                <div
                  className={
                    operation.status === 'running'
                      ? 'mc-progress-fill-running'
                      : operationOutcomeTone(operation) === 'danger'
                        ? 'mc-progress-fill-danger'
                        : operationOutcomeTone(operation) === 'warning' || operation.status === 'blocked'
                          ? 'mc-progress-fill-warning'
                          : 'mc-progress-fill-success'
                  }
                  style={{ width: `${progressPct}%` }}
                />
              ) : (
                <div
                  className={
                    operation.status === 'running'
                      ? 'mc-progress-fill-running mc-progress-fill-indeterminate'
                      : 'mc-progress-fill-success w-full'
                  }
                />
              )}
            </div>
          </div>
        )}

        {/* Cancel feedback / errors */}
        {cancelNotice && (
          <div role="status" className="border border-[#3f6b32] bg-[#182316] p-2.5 text-xs text-[#9bd983]">
            {cancelNotice}
          </div>
        )}
        {cancelError && (
          <div role="alert" className="border border-[#684333] bg-[#2b211a] p-2.5 text-xs text-[#edb49a]">
            {cancelError}
          </div>
        )}

        {/* Cleanup failure or pending alert */}
        {operation.cleanup === 'failed' && (
          <div role="alert" className="border-2 border-[#6b2b2b] bg-[#2a1212] p-3 text-xs text-[#ffb0b0] space-y-1">
            <div className="font-bold flex items-center gap-1.5">
              <AlertTriangle size={14} className="shrink-0" />
              <span>独占资源清理失败（记录已保留以便重试）</span>
            </div>
            <p className="text-[11px] text-[#e8c3b5]">
              {operation.capabilities.delete
                ? '可点击右上角“重试清理并删除”再次尝试清理该操作独占的日志与临时工作区。'
                : '当前实例状态暂不允许删除，请恢复正常状态后重试清理。'}
            </p>
          </div>
        )}
        {operation.cleanup === 'pending' && (
          <div role="status" className="border border-[#7a5a1a] bg-[#2e2410] p-2.5 text-xs text-[#e5c158] flex items-center gap-2">
            <Loader2 size={14} className="animate-spin shrink-0" />
            <span>正在等待关联独占资源完成清理…</span>
          </div>
        )}

        {error && (
          <div role="alert" className="border border-[#684333] bg-[#2b211a] p-2.5 text-xs text-[#edb49a]">
            刷新详情异常：{error}
          </div>
        )}

        {operation.kind === 'patch_apply' && <PatchOperationPanel key={operation.id} instanceId={instanceId} operationId={operation.id} writable={serverState === 'STOPPED'} />}
      </div>

      {/* Blockers */}
      {operation.blockers.length > 0 && (
        <section className="mc-panel-sub p-4 space-y-2.5">
          <h4 className="font-pixel text-xs text-[#e5c158] flex items-center gap-2">
            <ShieldAlert size={14} />
            待处理事项（{operation.blockers.length}）
          </h4>
          <IssueList items={operation.blockers} variant="blocker" />
        </section>
      )}

      {/* File Management Information / 涉及文件 */}
      {fileSummary.isFileOperation && (fileSummary.totalCount > 0 || fileSummary.primaryPath) && (
        <section className="mc-panel-sub p-4 space-y-3" data-testid="operation-files-section">
          <CollapsibleOperationFiles summary={fileSummary} />
        </section>
      )}
      {/* Structured Result */}
      {operation.result && (
        <section className="mc-panel-sub p-4 space-y-3" data-testid="operation-result-section">
          <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[#2b3327] pb-2">
            <h4 className="font-pixel text-xs text-[#cdd6c6] flex items-center gap-2">
              {operationOutcomeTone(operation) === 'danger' ? (
                <AlertCircle size={14} className="text-[#ff6b6b]" />
              ) : operationOutcomeTone(operation) === 'warning' ? (
                <AlertTriangle size={14} className="text-[#e5c158]" />
              ) : (
                <CheckCircle2 size={14} className="text-[#8fdf76]" />
              )}
              <span>操作结果</span>
            </h4>
            <div className="flex items-center gap-2 font-mono-code text-[11px]">
              <span className={`border px-2 py-0.5 ${outcomeToneBadgeClass(operation)}`} title={operation.result.code}>
                {operationResultLabel(operation.result.code, operation.kind)}
              </span>
            </div>
          </div>

          {lifecycleResult ? <p className="text-xs text-[#cdd6c6]">{lifecycleResult}</p> : isNonEmptyPlainObject(operation.result.payload) ||
          (operation.result.payload !== null &&
            operation.result.payload !== undefined &&
            typeof operation.result.payload !== 'object') ||
          (Array.isArray(operation.result.payload) && operation.result.payload.length > 0) ? (
            <div className="space-y-1.5">
              <div className="text-[10px] font-pixel text-[#8e9988]">结果摘要</div>
              <StructuredPayload value={operation.result.payload} />
            </div>
          ) : (
            <p className="text-[11px] font-mono-code text-[#8e9988]">没有其他结果说明。</p>
          )}

          {operation.result.item_results.length > 0 && (() => {
            const normalizedItems = operation.result.item_results.map(normalizeItemResult);
            const useTable = normalizedItems.some(isStructuredFileItem);
            const itemToneClass = (tone: 'success' | 'warning' | 'danger' | 'neutral') => {
              switch (tone) {
                case 'success':
                  return 'border-[#2b5924] bg-[#162414] text-[#9bd983]';
                case 'warning':
                  return 'border-[#7a5a1a] bg-[#2e2410] text-[#e5c158]';
                case 'danger':
                  return 'border-[#6b2b2b] bg-[#2a1212] text-[#ff8888]';
                case 'neutral':
                default:
                  return 'border-[#3b4238] bg-[#171b15] text-[#b9c2b4]';
              }
            };
            return (
              <div className="space-y-2 pt-1" data-testid="operation-item-results">
                <details className="mc-disclosure text-[11px] font-mono-code text-[#8e9988]" open={!fileSummary.isFileOperation}>
                  <summary className="hover:text-white font-pixel text-[10px] text-[#8e9988] py-1">
                    <ChevronRight size={12} className="mc-disclosure-chevron" />
                    <span>分项结果表格（共 {operation.result.item_results.length} 项）</span>
                  </summary>
                  <div className="pt-1.5">
                    {useTable ? (
                  <div className="overflow-x-auto max-h-72 overflow-y-auto mc-scrollbar border border-black bg-[#131711]">
                    <table className="w-full min-w-[440px] text-left text-[11px] font-mono-code">
                      <thead className="bg-[#1a1e18] text-[#8ea083] border-b border-black">
                        <tr>
                          <th className="px-2.5 py-2">文件 / 条目</th>
                          <th className="px-2.5 py-2">动作</th>
                          <th className="px-2.5 py-2">状态</th>
                          <th className="px-2.5 py-2">说明 / 错误</th>
                        </tr>
                      </thead>
                      <tbody>
                        {normalizedItems.map((item, idx) => (
                          <tr key={idx} className="border-t border-[#22291f] text-[#cad8c2]">
                            <td className="px-2.5 py-2 break-all">
                              {item.source && item.destination && item.source !== item.destination ? (
                                <div className="flex items-center gap-1.5 flex-wrap">
                                  <span className="text-[#e2e8dd]">{item.source}</span>
                                  <span className="text-[#8e9988]">→</span>
                                  <span className="text-[#9cd983]">{item.destination}</span>
                                </div>
                              ) : (
                                item.file || item.source || item.destination || `第 ${idx + 1} 项`
                              )}
                            </td>
                            <td className="px-2.5 py-2 whitespace-nowrap text-[#9cae91]">
                              {item.actionLabel || '—'}
                            </td>
                            <td className="px-2.5 py-2 whitespace-nowrap">
                              <span
                                className={`inline-block border px-1.5 py-0.5 text-[10px] ${itemToneClass(item.statusTone)}`}
                                title={item.status ?? undefined}
                              >
                                {item.statusLabel}
                              </span>
                            </td>
                            <td className="px-2.5 py-2 break-words text-[#dcb8a6]">
                              {item.error || '—'}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                ) : (
                  <div className="space-y-1.5 max-h-64 overflow-auto mc-scrollbar">
                    {operation.result.item_results.map((item, idx) => (
                      <div key={idx} className="border border-[#2b3327] bg-[#131711] p-2.5">
                        <StructuredPayload value={item} />
                      </div>
                    ))}
                  </div>
                )}
                  </div>
                </details>
              </div>
            );
          })()}

          {operation.result.issues.length > 0 && (
            <div className="space-y-2 pt-1">
              <div className="text-[10px] font-pixel text-[#e5aa95]">
                附带问题与提示（{operation.result.issues.length}）
              </div>
              <IssueList items={operation.result.issues} variant="issue" />
            </div>
          )}

          <details className="mc-disclosure pt-1 text-[10px] font-mono-code text-[#8e9988]">
            <summary className="hover:text-white">
              <ChevronRight size={12} className="mc-disclosure-chevron" />
              <span>查看结果技术代码与原始 JSON</span>
            </summary>
            <div className="mt-1.5 border border-black bg-[#10130f] p-2.5 text-[#b9c2b4] space-y-1">
              <div>结果代码：{operation.result.code}</div>
              <pre className="max-h-56 overflow-auto mc-scrollbar whitespace-pre-wrap break-all">
                {JSON.stringify(operation.result, null, 2)}
              </pre>
            </div>
          </details>
        </section>
      )}

      {/* Linked Logs (reuses OperationLog & LogsPanel) */}
      <section className="mc-panel-sub p-4 space-y-3" data-testid="operation-logs-section">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h4 className="font-pixel text-xs text-[#cdd6c6] flex items-center gap-2">
            <ScrollText size={14} className="text-[#5fd4f0]" />
            <span>关联日志（{operation.logs.length}）</span>
          </h4>
          {operation.logs.length > 1 && (
            <div className="flex flex-wrap gap-1.5">
              {operation.logs.map((entry) => {
                const key = `${entry.kind}:${entry.id}`;
                const active = activeLog?.kind === entry.kind && activeLog?.id === entry.id;
                return (
                  <button
                    key={key}
                    type="button"
                    onClick={() => setSelectedLogKey(key)}
                    className={`border px-2 py-1 text-[10px] font-mono-code flex items-center gap-1.5 transition-colors ${
                      active
                        ? 'border-[#5fd4f0] bg-[#0f232b] text-[#e8f7fc]'
                        : 'border-black bg-[#141712] text-[#9cae91] hover:bg-[#1e241b]'
                    }`}
                  >
                    <FileText size={11} />
                    <span>{entry.kind === 'run' ? '运行日志' : entry.kind === 'scan' ? '任务日志' : entry.kind}</span>
                    <span className="text-[#717d6b]">#{entry.id.slice(0, 12)}</span>
                    <span className="text-[9px] text-[#8e9988]">{entry.owned ? '独占' : '共享'}</span>
                  </button>
                );
              })}
            </div>
          )}
        </div>

        {!activeLog ? (
          <div className="border border-dashed border-[#3b4238] p-5 text-center text-xs font-mono-code text-[#7f8a78]">
            此操作未关联独立日志文件
          </div>
        ) : activeLog.kind === 'scan' ? (
          <OperationLog
            key={`${instanceId}:scan:${activeLog.id}`}
            instanceId={instanceId}
            logId={activeLog.id}
            live={operation.status === 'running'}
          />
        ) : activeLog.kind === 'run' ? (
          <LogsPanel
            embedded
            key={`${instanceId}:run:${activeLog.id}`}
            instanceId={instanceId}
            serverState={serverState}
            focusedLogId={activeLog.id}
          />
        ) : (
          <div className="border border-[#46543b] bg-[#141712] p-3 text-xs font-mono-code text-[#a4ad9f]">
            暂不支持直接预览日志类型「{activeLog.kind}」（ID: {activeLog.id}）
          </div>
        )}
      </section>

      {/* Internal Events (collapsed by default) */}
      <section className="mc-panel-sub p-4" data-testid="operation-events-section">
        <details className="mc-disclosure">
          <summary className="justify-between text-[#cdd6c6] hover:text-white">
            <span className="font-pixel text-xs flex items-center gap-2">
              <ChevronRight size={13} className="mc-disclosure-chevron text-[#8e9988]" />
              <History size={14} className="text-[#5fd4f0]" />
              <span>内部事件（{detail.events.length}）</span>
            </span>
            {detail.events_truncated && (
              <span className="mc-pill mc-pill-warning !text-[10px]">
                已截断，仅展示最近 500 条事件
              </span>
            )}
          </summary>

          <div className="mt-3">
        {detail.events.length === 0 ? (
          <div className="border border-dashed border-[#3b4238] p-5 text-center text-xs font-mono-code text-[#7f8a78]">
            暂无关联内部事件
          </div>
        ) : (
          <ul className="space-y-2 max-h-[420px] overflow-auto mc-scrollbar pr-1">
            {detail.events.map((ev) => {
              const visual = getEventVisual(ev.kind);
              const Icon = visual.Icon;
              const eventSummary = lifecycleEventSummary(ev);
              const hasDetails = isNonEmptyPlainObject(ev.details);
              const matchedLog = ev.log_id
                ? operation.logs.find((l) => l.id === ev.log_id)
                : undefined;

              return (
                <li key={ev.id} className="border border-black bg-[#141712] p-3 text-xs space-y-1.5">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <span className="flex items-center gap-1.5 font-medium" style={{ color: visual.color }}>
                      <Icon size={13} className="shrink-0" />
                      <span title={ev.kind}>{eventKindLabel(ev.kind)}</span>
                    </span>
                    <span className="font-mono-code text-[10px] text-[#819176]">
                      {formatOperationTimestamp(ev.created_at_ms != null ? String(ev.created_at_ms) : ev.created_at)}
                    </span>
                  </div>
                  <div className="text-[#cdd6c6] whitespace-pre-wrap break-words leading-relaxed">
                    {ev.message}
                    {eventSummary && <p>{eventSummary}</p>}
                  </div>
                  <div className="flex flex-wrap items-center gap-3">
                    {matchedLog && (
                      <button
                        type="button"
                        onClick={() => setSelectedLogKey(`${matchedLog.kind}:${matchedLog.id}`)}
                        className="text-[10px] font-mono-code text-[#5fd4f0] underline hover:text-white"
                      >
                        定位到关联日志 ({matchedLog.id})
                      </button>
                    )}
                    {!matchedLog && ev.log_id && onJumpToLegacyRunLog && ev.log_kind !== 'scan' && (
                      <button
                        type="button"
                        onClick={() => onJumpToLegacyRunLog(ev.log_id!)}
                        className="text-[10px] font-mono-code text-[#5fd4f0] underline hover:text-white"
                      >
                        在运行日志中查看 ({ev.log_id})
                      </button>
                    )}
                  </div>
                  {hasDetails && (
                    (() => {
                      const evDetailsObj = (ev.details && typeof ev.details === 'object' && !Array.isArray(ev.details))
                        ? (ev.details as Record<string, unknown>)
                        : null;
                      const evSummary = (evDetailsObj?.summary && typeof evDetailsObj.summary === 'object' && !Array.isArray(evDetailsObj.summary))
                        ? (evDetailsObj.summary as Record<string, unknown>)
                        : null;
                      const evItemList = Array.isArray(evDetailsObj?.items)
                        ? (evDetailsObj!.items as unknown[])
                        : Array.isArray(evDetailsObj?.item_results)
                          ? (evDetailsObj!.item_results as unknown[])
                          : null;
                      const evSinglePath = (typeof evDetailsObj?.path === 'string' && evDetailsObj.path.trim()) ||
                        (typeof evSummary?.path === 'string' && evSummary.path.trim()) ||
                        (typeof evDetailsObj?.file === 'string' && evDetailsObj.file.trim()) ||
                        null;
                      const evSingleDest = (typeof evDetailsObj?.destination === 'string' && evDetailsObj.destination.trim()) ||
                        (typeof evSummary?.destination === 'string' && evSummary.destination.trim()) ||
                        null;

                      return (
                        <div className="space-y-1 pt-1 text-[10px] font-mono-code">
                          {evItemList && evItemList.length > 0 && (
                            <details className="text-[#9cae91]">
                              <summary className="cursor-pointer select-none hover:text-white">
                                涉及路径与状态（共 {evItemList.length} 项 · 点击展开）
                              </summary>
                              <div className="mt-1 max-h-36 overflow-y-auto mc-scrollbar space-y-1 border border-[#2b3327] bg-[#0e110c] p-2">
                                {evItemList.map((it, idx) => {
                                  const itemObj = typeof it === 'object' && it !== null ? (it as Record<string, unknown>) : null;
                                  const src = itemObj ? (itemObj.source || itemObj.path || itemObj.file) : String(it);
                                  const dest = itemObj ? itemObj.destination : null;
                                  const rawStatus = itemObj && typeof itemObj.status === 'string' ? itemObj.status : null;
                                  const norm = rawStatus ? normalizeItemResult({ status: rawStatus }) : null;
                                  return (
                                    <div key={idx} className="flex items-center justify-between gap-2 border-b border-[#1b2218] pb-0.5">
                                      <span className="truncate text-[#cad8c2]">
                                        {String(src)}{dest && dest !== src ? ` → ${String(dest)}` : ''}
                                      </span>
                                      {norm && (
                                        <span className={`border px-1 py-0.2 text-[9px] shrink-0 ${fileItemToneClass(norm.statusTone)}`}>
                                          {norm.statusLabel}
                                        </span>
                                      )}
                                    </div>
                                  );
                                })}
                              </div>
                            </details>
                          )}
                          {!evItemList && evSinglePath && (
                            <details className="text-[#9cae91]">
                              <summary className="cursor-pointer select-none hover:text-white">
                                涉及文件：{evSinglePath}{evSingleDest && evSingleDest !== evSinglePath ? ` → ${evSingleDest}` : ''}（点击展开）
                              </summary>
                              <div className="mt-1 space-y-1 border border-[#2b3327] bg-[#0e110c] p-2 text-[#cad8c2]">
                                <div className="flex items-center justify-between gap-2">
                                  <span className="break-all">
                                    路径：{evSinglePath}
                                    {evSingleDest && evSingleDest !== evSinglePath ? ` → ${evSingleDest}` : ''}
                                  </span>
                                  {typeof evDetailsObj?.result === 'string' && (
                                    <span className={`border px-1 py-0.2 text-[9px] shrink-0 ${fileItemToneClass(normalizeItemResult({ status: evDetailsObj.result }).statusTone)}`}>
                                      {normalizeItemResult({ status: evDetailsObj.result }).statusLabel}
                                    </span>
                                  )}
                                </div>
                                {typeof evSummary?.bytes === 'number' && (
                                  <div className="text-[9px] text-[#8e9988]">
                                    大小：{formatBytes(evSummary.bytes)}
                                  </div>
                                )}
                              </div>
                            </details>
                          )}
                          <details className="text-[#8e9988]">
                            <summary className="cursor-pointer hover:text-[#cad8c2]">事件原始详情</summary>
                            <pre className="mt-1 max-h-40 overflow-auto mc-scrollbar border border-[#2b3327] bg-[#0e110c] p-2 text-[#b9c2b4] whitespace-pre-wrap break-all">
                              {JSON.stringify(ev.details, null, 2)}
                            </pre>
                          </details>
                        </div>
                      );
                    })()
                  )}
                </li>
              );
            })}
          </ul>
        )}
          </div>
        </details>
      </section>

      {/* Delete confirmation dialog */}
      {confirmDeleteOpen && (
        <WorkspaceDialog
          title={operation.cleanup === 'failed' ? '重试清理并删除操作记录' : '确认删除操作记录'}
          compact
          danger
          onClose={() => {
            if (!deleting) setConfirmDeleteOpen(false);
          }}
          footer={
            <div className="flex w-full justify-end gap-2">
              <button
                type="button"
                disabled={deleting}
                onClick={() => setConfirmDeleteOpen(false)}
                className="mc-btn mc-btn-gray !px-3.5 !py-1.5 text-xs disabled:opacity-50"
              >
                取消
              </button>
              <button
                type="button"
                data-testid="operation-delete-confirm-btn"
                disabled={deleting}
                onClick={() => void handleDelete()}
                className="mc-btn mc-btn-red !px-3.5 !py-1.5 text-xs gap-1.5 disabled:opacity-50"
              >
                {deleting ? <Loader2 size={12} className="animate-spin" /> : <Trash2 size={12} />}
                {deleting ? '正在清理删除…' : operation.cleanup === 'failed' ? '重试清理并删除' : '确认删除'}
              </button>
            </div>
          }
        >
          <div className="space-y-3 text-xs">
            <p className="text-[#cad8c2] leading-6">
              将永久删除操作记录 <span className="font-bold text-[#e5c158]">{operationKindLabel(operation.kind)}</span>
              （{operation.id.slice(0, 14)}…），并清理仅属于该操作的独占日志与临时工作区。
            </p>
            <p className="border border-[#384234] bg-[#141712] p-2.5 text-[11px] text-[#9cae91] leading-5">
              不会删除实例数据、已安装的模组文件或被其他事件共享的日志。若清理过程中发生异常，记录将被保留以便重试。
            </p>
            {deleteError && (
              <div role="alert" className="border border-[#684333] bg-[#2b211a] p-2.5 text-[11px] text-[#ffb0b0]">
                {deleteError}
              </div>
            )}
          </div>
        </WorkspaceDialog>
      )}
    </div>
  );
};
