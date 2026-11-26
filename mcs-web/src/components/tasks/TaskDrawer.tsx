import React, { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { ChevronsRight, ListChecks, Loader2, Maximize2, PauseCircle, PlayCircle } from 'lucide-react';
import type { TaskRecord } from './taskTypes';
import { TaskMinimizeButton } from '../ui/TaskMinimizeButton';
import { ManualModsPanel } from './ManualModsPanel';
import {
  formatTaskTime,
  isActivePhase,
  isSystemTask,
  kindLabel,
  normalizePhase,
  phaseLabel,
  phaseStyle,
  type TaskPhase,
} from './taskStatus';
import { isSafeInternalApiUrl, statusLabel, statusPresentation } from './taskSemantics';
import { TaskResultView, formatProgressDetail, type ProgressDetail } from './TaskResultView';
import type { TaskStreamMode } from './useTaskStream';

export interface InstallerSession {
  active: boolean;
  label: string;
  step: string;
  taskId?: string;
}

interface TaskDrawerProps {
  isOpen: boolean;
  onToggle: () => void;
  tasks: TaskRecord[];
  mode: TaskStreamMode;
  installerSession: InstallerSession | null;
  onResumeInstaller: () => void;
}

const logLevelClass = (level?: string): string => {
  switch ((level ?? 'info').toLowerCase()) {
    case 'error':
    case 'fatal':
      return 'text-[#ff7373]';
    case 'warn':
    case 'warning':
      return 'text-[#e8c252]';
    case 'debug':
      return 'text-[#7f8a78]';
    default:
      return 'text-[#b9c6b4]';
  }
};


type UnknownRecord = Record<string, unknown>;

const asRecord = (value: unknown): UnknownRecord | null =>
  value !== null && typeof value === 'object' && !Array.isArray(value)
    ? (value as UnknownRecord)
    : null;

/** Reads a trimmed string from a snapshot field, tolerating numeric ids. */
const asText = (value: unknown): string | null => {
  if (typeof value === 'string') {
    const trimmed = value.trim();
    return trimmed.length > 0 ? trimmed : null;
  }
  if (typeof value === 'number' && Number.isFinite(value)) return String(value);
  return null;
};

export interface TaskLabel {
  action: string;
  target: string;
  version: string | null;
  environment: string | null;
  text: string;
}

/**
 * Builds a human-readable label from the snapshot alone. Every field is
 * optional; absent values are skipped rather than invented.
 *
 * - `import`       -> `分析 <name|filename|整合包> · <pack_version>（MC <mc> <loader>）`
 * - `installation` -> `安装 <result.name|name|import_id|实例> · <pack_version|loader_version>（MC <mc> <loader>）`
 */
export function deriveTaskLabel(task: TaskRecord): TaskLabel {
  const kind = (task.kind ?? '').toLowerCase();
  const result = asRecord(task.result);

  const build = (
    action: string,
    target: string,
    version: string | null,
    mc: string | null,
    loader: string | null
  ): TaskLabel => {
    const envParts = [mc ? `MC ${mc}` : null, loader].filter((part): part is string => !!part);
    const environment = envParts.length > 0 ? envParts.join(' ') : null;
    const text = `${action} ${target}${version ? ` · ${version}` : ''}${environment ? `（${environment}）` : ''}`;
    return { action, target, version, environment, text };
  };

  if (kind === 'import') {
    const target = asText(result?.name) ?? asText(task.filename) ?? '整合包';
    return build(
      '分析',
      target,
      asText(result?.pack_version),
      asText(result?.mc_version),
      asText(result?.loader)
    );
  }

  if (kind === 'installation') {
    const target =
      asText(result?.name) ?? asText(task.name) ?? asText(task.import_id) ?? '实例';
    return build(
      '安装',
      target,
      asText(result?.pack_version) ?? asText(result?.loader_version) ?? asText(task.loader_version),
      asText(result?.mc_version) ?? asText(task.mc_version),
      asText(result?.loader) ?? asText(task.loader)
    );
  }

  if (kind === 'server_metadata_sync') {
    const gen = typeof result?.generation === 'number' ? `Generation #${result.generation}` : null;
    return {
      action: '同步',
      target: '服务端版本信息',
      version: gen,
      environment: null,
      text: gen ? `同步服务端版本信息 · ${gen}` : '同步服务端版本信息',
    };
  }

  if (
    kind === 'bridge_validation_sync' ||
    kind === 'bridge_auto_match' ||
    kind === 'bridge_verify_run' ||
    kind === 'bridge_lab_cleanup' ||
    kind === 'foundation_cache_clear' ||
    kind === 'data_area_clean'
  ) {
    const text = asText(task.name) ?? kindLabel(task.kind);
    const envParts = [
      task.mc_version ? `MC ${task.mc_version}` : null,
      task.loader ?? null,
      task.loader_version ?? null,
    ].filter((part): part is string => !!part);
    return {
      action: kindLabel(task.kind),
      target: text,
      version: null,
      environment: envParts.length > 0 ? envParts.join(' ') : null,
      text,
    };
  }

  const target = asText(result?.name) ?? asText(task.name) ?? asText(task.filename) ?? task.id;
  return build(
    kindLabel(task.kind),
    target,
    asText(result?.pack_version),
    asText(result?.mc_version),
    asText(result?.loader)
  );
}

/** Epoch-milliseconds from the backend, tolerating seconds and formatted strings. */
function parseCreatedMs(created?: number | string): number | null {
  if (created === null || created === undefined) return null;
  if (typeof created === 'number') {
    if (!Number.isFinite(created)) return null;
    return created < 1e12 ? created * 1000 : created;
  }
  const raw = created.trim();
  if (!raw) return null;
  if (/^\d+$/.test(raw)) {
    const numeric = Number(raw);
    return numeric < 1e12 ? numeric * 1000 : numeric;
  }
  const parsed = Date.parse(raw);
  return Number.isNaN(parsed) ? null : parsed;
}

/** Compact "x 分钟前" style time; falls back to the absolute format when stale. */
function formatRelativeTime(created?: number | string): string {
  const ms = parseCreatedMs(created);
  if (ms === null) return typeof created === 'string' ? created : '';
  const diff = Date.now() - ms;
  if (diff < 0) return formatTaskTime(created);
  const seconds = Math.floor(diff / 1000);
  if (seconds < 45) return '刚刚';
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${Math.max(1, minutes)} 分钟前`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours} 小时前`;
  const days = Math.floor(hours / 24);
  if (days < 30) return `${days} 天前`;
  return formatTaskTime(created);
}

const TaskLogs: React.FC<{
  logs?: TaskRecord['logs'];
  scrollRef?: React.RefObject<HTMLDivElement | null>;
}> = ({ logs, scrollRef }) => {
  if (!logs || logs.length === 0) {
    return <div className="px-3 py-2 text-xs italic text-[#717d6b]">暂无日志输出。</div>;
  }
  return (
    <div
      ref={scrollRef}
      className="mc-log-output max-h-[50vh] overflow-y-auto mc-scrollbar bg-[#0c0e0b] border border-black p-2 font-mono-code text-xs leading-relaxed space-y-0.5"
    >
      {logs.map((entry, index) => (
        <div key={entry.seq ?? index} className="flex items-start gap-1.5">
          <span className="shrink-0 text-[#5a6355]">[{entry.stage || 'stage'}]</span>
          <span className={`shrink-0 font-bold ${logLevelClass(entry.level)}`}>
            {(entry.level || 'info').toUpperCase()}
          </span>
          <span className="break-all whitespace-pre-wrap text-[#d8ded3]">{entry.message}</span>
        </div>
      ))}
    </div>
  );
};

const ProgressBar: React.FC<{ phase: TaskPhase; progress?: number; detailText?: string | null }> = ({
  phase,
  progress,
  detailText,
}) => {
  const known = typeof progress === 'number' && Number.isFinite(progress);
  const percent = known ? Math.max(0, Math.min(100, Math.round(progress as number))) : null;
  const active = isActivePhase(phase);
  const style = phaseStyle[phase];
  return (
    <div className="flex items-center gap-2">
      <div className="mc-progress-bar h-2.5 flex-1">
        {percent === null ? (
          active ? <div className={`h-full w-1/3 ${style.bar} animate-pulse`} /> : null
        ) : (
          <div className={`h-full ${style.bar}`} style={{ width: `${percent}%` }} />
        )}
      </div>
      {detailText ? (
        <span className="shrink-0 text-right text-xs font-mono-code text-[#7d8777]">{detailText}</span>
      ) : null}
      <span className="w-10 shrink-0 text-right text-xs font-mono-code text-[#a4ad9f]">
        {percent === null ? (active ? '…' : phase === 'succeeded' ? '100%' : '—') : `${percent}%`}
      </span>
    </div>
  );
};

const TaskItem: React.FC<{
  task: TaskRecord;
  allTasks: readonly TaskRecord[];
  selected: boolean;
  onOpen: (task: TaskRecord) => void;
}> = ({ task, allTasks, selected, onOpen }) => {
  const phase = normalizePhase(task.status);
  const style = phaseStyle[phase];
  const label = deriveTaskLabel(task);
  const badgeText =
    task.status === 'waiting_for_sync' || task.status === 'waiting_for_prerequisite'
      ? statusLabel(task.status)
      : phaseLabel[phase];
  const prereqIds = task.depends_on ?? [];
  const parentTask = task.parent_task_id
    ? allTasks.find((t) => t.id === task.parent_task_id) ?? null
    : null;
  return (
    <button
      type="button"
      onClick={() => onOpen(task)}
      title={label.text}
      aria-label={`查看任务详情：${label.text}`}
      aria-pressed={selected}
      className={`ui-choice task-list-item ${selected ? 'is-selected' : ''}`}
    >
      <div className="flex items-start gap-2">
        <Maximize2 size={13} className="mt-0.5 shrink-0 text-[#a4ad9f]" />
        <span className="min-w-0 flex-1 truncate text-xs font-mono-code text-[#e8ece1]">
          {label.text}
        </span>
      </div>
      <div className="mt-2 flex items-center gap-2 pl-5">
        <span className={`shrink-0 border px-1.5 py-0.5 text-xs font-mono-code ${style.badge}`}>
          {badgeText}
        </span>
        <div className="min-w-0 flex-1">
          <ProgressBar phase={phase} progress={task.progress} />
        </div>
        <span
          className="shrink-0 text-xs font-mono-code text-[#7d8777]"
          title={formatTaskTime(task.created)}
        >
          {formatRelativeTime(task.created)}
        </span>
      </div>
      {task.waiting_reason ? (
        <div className="mt-1 truncate pl-5 text-xs font-mono-code text-[#5fd4f0]">
          {task.waiting_reason}
        </div>
      ) : (
        <div className="mt-1 truncate pl-5 text-xs font-mono-code text-[#7d8777]">
          {task.stage || task.id}
        </div>
      )}
      {(prereqIds.length > 0 || task.parent_task_id) && (
        <div className="mt-1.5 flex flex-wrap items-center gap-1 pl-5">
          {prereqIds.map((depId) => {
            const dep = allTasks.find((t) => t.id === depId);
            const depPres = dep ? statusPresentation(dep.status) : null;
            return (
              <span
                key={depId}
                className="inline-flex items-center gap-1 max-w-full border border-[#2d362a] bg-[#141812] px-1.5 py-0.5 text-[10px] font-mono-code text-[#b9c6b4]"
                title={dep ? `前置任务：${deriveTaskLabel(dep).text}` : `前置任务：${depId}`}
              >
                <span className="text-[#8e9988] shrink-0">前置任务</span>
                <span className="truncate max-w-[140px]">
                  {dep ? deriveTaskLabel(dep).text : depId}
                </span>
                {depPres && (
                  <span className={`shrink-0 px-1 py-0 text-[9px] ${depPres.badge}`}>
                    {depPres.label}
                  </span>
                )}
              </span>
            );
          })}
          {task.parent_task_id && (
            <span
              className="inline-flex items-center gap-1 max-w-full border border-[#2d362a] bg-[#141812] px-1.5 py-0.5 text-[10px] font-mono-code text-[#b9c6b4]"
              title={
                parentTask
                  ? `所属任务：${deriveTaskLabel(parentTask).text}`
                  : `所属任务：${task.parent_task_id}`
              }
            >
              <span className="text-[#8e9988] shrink-0">所属任务</span>
              <span className="truncate max-w-[140px]">
                {parentTask ? deriveTaskLabel(parentTask).text : task.parent_task_id}
              </span>
            </span>
          )}
        </div>
      )}
    </button>
  );
};

const TaskDetailModal: React.FC<{
  task: TaskRecord;
  allTasks: readonly TaskRecord[];
  visible: boolean;
  onMinimize: () => void;
  onSelectTask: (task: TaskRecord) => void;
}> = ({ task, allTasks, visible, onMinimize, onSelectTask }) => {
  const panelRef = useRef<HTMLDivElement>(null);
  const logRef = useRef<HTMLDivElement>(null);
  const restoreRef = useRef<HTMLElement | null>(null);
  const phase = normalizePhase(task.status);
  const style = phaseStyle[phase];
  const label = deriveTaskLabel(task);
  const logs = task.logs ?? [];
  const detailText = formatProgressDetail(
    (task as TaskRecord & { progress_detail?: ProgressDetail }).progress_detail
  );

  const [cancellingTask, setCancellingTask] = useState(false);
  const [cancelNotice, setCancelNotice] = useState('');
  const explicitCancelUrl = isSafeInternalApiUrl(task.cancel_url) ? task.cancel_url : null;
  const fallbackMetadataCancelUrl =
    !explicitCancelUrl &&
    (task.kind ?? '').toLowerCase() === 'server_metadata_sync' &&
    phase === 'running'
      ? `/api/system/server-metadata/sync/${encodeURIComponent(task.id)}/cancel`
      : null;
  const cancelUrl = explicitCancelUrl ?? fallbackMetadataCancelUrl;
  const cancelMethod = (task.cancel_method ?? 'POST').toUpperCase() === 'DELETE' ? 'DELETE' : 'POST';
  const canCancelTask = Boolean(cancelUrl) && isActivePhase(phase) && phase !== 'cancelling';

  const handleCancelTask = async () => {
    if (!canCancelTask || !cancelUrl || cancellingTask) return;
    setCancellingTask(true);
    setCancelNotice('');
    try {
      const res = await fetch(cancelUrl, {
        method: cancelMethod,
        credentials: 'include',
        headers: { Origin: window.location.origin, 'X-MCS-Request': '1' },
      });
      const body = await res.json().catch(() => null);
      if (res.status === 409) {
        setCancelNotice(body?.message || '任务当前阶段无法取消。');
      } else if (!res.ok) {
        setCancelNotice(body?.message || `取消失败（HTTP ${res.status}）`);
      } else {
        setCancelNotice('已发送取消请求。');
      }
    } catch {
      setCancelNotice('取消请求失败，请稍后重试。');
    } finally {
      setCancellingTask(false);
    }
  };

  // Focus the dialog on open and hand focus back to the trigger on close.
  useEffect(() => {
    if (!visible) return;
    restoreRef.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    panelRef.current?.focus();
    return () => {
      restoreRef.current?.focus();
    };
  }, [visible]);

  // Escape minimizes the detail without changing the task.
  useEffect(() => {
    if (!visible) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        onMinimize();
      }
      if (event.key === 'Tab') {
        const items = Array.from(panelRef.current?.querySelectorAll<HTMLElement>('button:not(:disabled), a[href], input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex="0"]') ?? []).filter(node => node.getClientRects().length > 0);
        const first = items[0];
        const last = items[items.length - 1];
        if (!first) { event.preventDefault(); panelRef.current?.focus(); }
        else if (event.shiftKey && (document.activeElement === first || document.activeElement === panelRef.current)) { event.preventDefault(); last.focus(); }
        else if (!event.shiftKey && document.activeElement === last) { event.preventDefault(); first.focus(); }
      }
    };
    document.addEventListener('keydown', handleKeyDown);
    return () => document.removeEventListener('keydown', handleKeyDown);
  }, [visible, onMinimize]);

  // Keep the newest log line in view as the task streams.
  useEffect(() => {
    const element = logRef.current;
    if (visible && element && !window.getSelection()?.toString()) element.scrollTop = element.scrollHeight;
  }, [visible, logs.length, task.id]);

  return createPortal(
    <div
      style={visible ? undefined : { display: 'none' }}
      className="mc-dialog-overlay"
      onClick={onMinimize}
    >
      <div
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby="task-detail-title"
        aria-describedby="task-detail-label"
        tabIndex={-1}
        data-testid="task-detail-modal"
        onClick={(event) => event.stopPropagation()}
        className="mc-dialog-surface mc-dialog-default max-h-[calc(100dvh-2rem)] outline-none"
      >
        <header className="mc-dialog-header">
          <h2 id="task-detail-title" className="mc-dialog-title">任务详情</h2>
          <TaskMinimizeButton label="最小化任务详情" onClick={onMinimize} />
        </header>

        <div className="mc-dialog-body space-y-3">
          <p id="task-detail-label" className="break-words font-mono-code text-[13px] leading-relaxed text-[#e5c158]">
            {label.text}
          </p>
          <div className="space-y-2 border-2 border-black bg-[#1b2118] p-3">
            <div className="flex items-center justify-between gap-2">
              <span className={`border px-1.5 py-0.5 text-xs font-mono-code ${style.badge}`}>
                {task.status === 'waiting_for_sync' || task.status === 'waiting_for_prerequisite'
                  ? statusLabel(task.status)
                  : phaseLabel[phase]}
              </span>
              <span className="text-xs font-mono-code text-[#8e9988]">{kindLabel(task.kind)}</span>
            </div>
            <ProgressBar phase={phase} progress={task.progress} detailText={detailText} />
            {task.waiting_reason && (
              <div className="border border-[#245c73] bg-[#0f232b] px-2.5 py-1.5 text-xs font-mono-code text-[#5fd4f0]">
                {task.waiting_reason}
              </div>
            )}
            {(canCancelTask || cancelNotice) && (
              <div className="flex items-center gap-2 pt-1">
                {canCancelTask && (
                  <button
                    type="button"
                    disabled={cancellingTask}
                    onClick={() => void handleCancelTask()}
                    title={cancellingTask ? '正在发送取消请求' : '取消当前任务'}
                    className="mc-btn mc-btn-red ui-btn ui-btn-sm"
                  >
                    {cancellingTask ? '正在取消…' : '取消任务'}
                  </button>
                )}
                {cancelNotice && (
                  <span className="text-xs font-mono-code text-[#e8c252]">{cancelNotice}</span>
                )}
              </div>
            )}
            <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1 text-xs font-mono-code">
              <dt className="text-[#8e9988]">阶段</dt>
              <dd className="break-words text-[#dfe7d6]">{task.stage || '—'}</dd>
              {label.version && (
                <>
                  <dt className="text-[#8e9988]">版本</dt>
                  <dd className="break-words text-[#dfe7d6]">{label.version}</dd>
                </>
              )}
              {label.environment && (
                <>
                  <dt className="text-[#8e9988]">运行环境</dt>
                  <dd className="break-words text-[#dfe7d6]">{label.environment}</dd>
                </>
              )}
              <dt className="text-[#8e9988]">创建时间</dt>
              <dd className="break-words text-[#dfe7d6]">{formatTaskTime(task.created) || '—'}</dd>
              <dt className="text-[#8e9988]">任务 ID</dt>
              <dd className="break-all text-[#dfe7d6]">{task.id}</dd>
            </dl>
          </div>

          {(() => {
            const prereqs = task.depends_on ?? [];
            const parentId = task.parent_task_id ?? null;
            const parentTask = parentId ? allTasks.find((t) => t.id === parentId) ?? null : null;
            const linkedChildren = allTasks.filter(
              (t) =>
                t.id !== task.id &&
                (t.parent_task_id === task.id || (t.depends_on?.includes(task.id) ?? false)),
            );
            if (prereqs.length === 0 && !parentId && linkedChildren.length === 0) return null;
            return (
              <div className="space-y-2 border border-[#2a3124] bg-[#151913] p-2.5 text-xs font-mono-code">
                {prereqs.length > 0 && (
                  <div className="space-y-1">
                    <div className="text-[#8e9988]">前置任务</div>
                    <div className="flex flex-col gap-1">
                      {prereqs.map((depId) => {
                        const dep = allTasks.find((t) => t.id === depId);
                        const depPres = dep ? statusPresentation(dep.status) : null;
                        if (dep) {
                          return (
                            <button
                              key={depId}
                              type="button"
                              onClick={() => onSelectTask(dep)}
                              className="flex items-center justify-between gap-2 border border-[#2b3528] bg-[#1a2018] px-2 py-1 text-left hover:border-[#5fd4f0] transition-colors"
                              title={`查看前置任务：${deriveTaskLabel(dep).text}`}
                            >
                              <span className="min-w-0 truncate text-[#dfe7d6]">
                                {deriveTaskLabel(dep).text}
                              </span>
                              {depPres && (
                                <span className={`shrink-0 px-1.5 py-0.5 text-[10px] ${depPres.badge}`}>
                                  {depPres.label}
                                </span>
                              )}
                            </button>
                          );
                        }
                        return (
                          <div
                            key={depId}
                            className="border border-[#2b3528] bg-[#171b15] px-2 py-1 text-[#9aa695] break-all"
                          >
                            {depId}
                          </div>
                        );
                      })}
                    </div>
                  </div>
                )}

                {parentId && (
                  <div className="space-y-1">
                    <div className="text-[#8e9988]">所属任务</div>
                    {parentTask ? (
                      <button
                        type="button"
                        onClick={() => onSelectTask(parentTask)}
                        className="flex w-full items-center justify-between gap-2 border border-[#2b3528] bg-[#1a2018] px-2 py-1 text-left hover:border-[#5fd4f0] transition-colors"
                        title={`查看所属任务：${deriveTaskLabel(parentTask).text}`}
                      >
                        <span className="min-w-0 truncate text-[#dfe7d6]">
                          {deriveTaskLabel(parentTask).text}
                        </span>
                        <span className={`shrink-0 px-1.5 py-0.5 text-[10px] ${statusPresentation(parentTask.status).badge}`}>
                          {statusPresentation(parentTask.status).label}
                        </span>
                      </button>
                    ) : (
                      <div className="border border-[#2b3528] bg-[#171b15] px-2 py-1 text-[#9aa695] break-all">
                        {parentId}
                      </div>
                    )}
                  </div>
                )}

                {linkedChildren.length > 0 && (
                  <div className="space-y-1">
                    <div className="text-[#8e9988]">子任务 / 后续任务（{linkedChildren.length}）</div>
                    <div className="flex flex-col gap-1 max-h-36 overflow-y-auto mc-scrollbar">
                      {linkedChildren.map((child) => {
                        const childPres = statusPresentation(child.status);
                        return (
                          <button
                            key={child.id}
                            type="button"
                            onClick={() => onSelectTask(child)}
                            className="flex items-center justify-between gap-2 border border-[#2b3528] bg-[#1a2018] px-2 py-1 text-left hover:border-[#5fd4f0] transition-colors"
                            title={`查看关联任务：${deriveTaskLabel(child).text}`}
                          >
                            <span className="min-w-0 truncate text-[#dfe7d6]">
                              {deriveTaskLabel(child).text}
                            </span>
                            <span className={`shrink-0 px-1.5 py-0.5 text-[10px] ${childPres.badge}`}>
                              {childPres.label}
                            </span>
                          </button>
                        );
                      })}
                    </div>
                  </div>
                )}
              </div>
            );
          })()}

          <ManualModsPanel key={task.id} task={task} />
          {(task.error || phase === 'failed') && (
            <div className="border border-[#6b2b2b] bg-[#241717] p-3 text-xs text-[#f0b0b0] break-words">
              <div className="mb-1 font-mono-code text-xs text-[#ff6b6b]">错误</div>
              {task.error || '任务失败'}
            </div>
          )}

          <div>
            <div className="mb-1 flex items-center justify-between">
              <span className="font-mono-code text-xs text-[#8e9988]">日志</span>
              <span className="text-xs font-mono-code text-[#717d6b]">{logs.length} 条</span>
            </div>
            <TaskLogs logs={task.logs} scrollRef={logRef} />
          </div>

          <div>
            <div className="mb-1 font-mono-code text-xs text-[#8e9988]">结果</div>
            <div className="border border-[#2a3124] bg-[#151913] p-2">
              <TaskResultView task={task} />
            </div>
          </div>
        </div>

      </div>
    </div>,
    document.body,
  );
};

const InstallerSessionItem: React.FC<{ session: InstallerSession; task?: TaskRecord; onResume: () => void; onDetail: (task: TaskRecord) => void }> = ({ session, task, onResume, onDetail }) => (
  <div className="border-2 border-[#5a4a20] bg-[#241f18] p-2.5" data-testid="installer-session-entry">
    <div className="flex items-center gap-2">
      <PlayCircle size={13} className="shrink-0 text-[#e5c158]" />
      <span className="min-w-0 flex-1 truncate text-xs font-mono-code text-[#e8ece1]">
        进行中的新建{session.label ? ` · ${session.label}` : ''}
      </span>
      <span className="shrink-0 border border-[#5a4a20] bg-[#33260f] px-1.5 py-0.5 text-xs font-mono-code text-[#e5c158]">
        未完成
      </span>
    </div>
    <div className="mt-1 pl-5 text-xs font-mono-code text-[#8e9988]">
      {session.step ? `当前步骤：${session.step}` : '安装向导进行中'}
    </div>
    {task && <ProgressBar phase={normalizePhase(task.status)} progress={task.progress} />}
    <button
      type="button"
      onClick={onResume}
      className="ui-btn mc-btn mc-btn-green mt-2 w-full"
    >
      <ChevronsRight size={12} /> 继续
    </button>
    {task && <button type="button" className="ui-btn mt-2 w-full" onClick={() => onDetail(task)}>查看任务详情</button>}
  </div>
);

type TaskDrawerFilter = 'all' | 'active' | 'system' | 'user';

export const TaskDrawer: React.FC<TaskDrawerProps> = ({
  isOpen,
  onToggle,
  tasks,
  mode,
  installerSession,
  onResumeInstaller,
}) => {
  const [selectedTaskId, setSelectedTaskId] = useState<string | null>(null);
  const [detailOpen, setDetailOpen] = useState(false);
  const [filter, setFilter] = useState<TaskDrawerFilter>('all');
  const showSession = !!installerSession?.active;
  const selectedTask = selectedTaskId ? tasks.find((task) => task.id === selectedTaskId) ?? null : null;

  const sessionTask = showSession ? tasks.find(task => task.id === installerSession?.taskId) : undefined;
  const openDetail = (task: TaskRecord) => { setSelectedTaskId(task.id); setDetailOpen(true); };

  const visibleTasks = tasks.filter((task) => {
    if (task === sessionTask) return false;
    if (filter === 'active') return isActivePhase(normalizePhase(task.status));
    if (filter === 'system') return isSystemTask(task);
    if (filter === 'user') return !isSystemTask(task);
    return true;
  });

  // Collapsing the drawer hides the list, so drop any open detail view.
  useEffect(() => {
    if (!isOpen) setDetailOpen(false);
  }, [isOpen]);

  return (
    <>
    {isOpen && <>
    <button type="button" className="workspace-task-backdrop" aria-label="关闭任务面板" onClick={onToggle} />
    <aside id="task-drawer" aria-label="任务" className="task-drawer" onKeyDown={event => {
      if (event.key === 'Escape' && !detailOpen) { event.preventDefault(); onToggle(); }
    }}>
      <div className="workspace-panel-heading">
        <div className="ui-panel-title">
          <ListChecks size={16} />
          <h2>全局任务</h2>
        </div>
        <button
          type="button"
          onClick={onToggle}
          title="收起任务面板"
          aria-label="收起任务面板"
          className="ui-btn ui-btn-icon"
        >
          <ChevronsRight size={16} />
        </button>
      </div>

      {tasks.length > 0 && (
        <div className="flex flex-wrap items-center gap-1.5 border-b border-black bg-[#171a16] px-2.5 py-2 shrink-0">
          {(
            [
              ['all', '全部'],
              ['active', '进行中'],
              ['system', '系统'],
              ['user', '导入安装'],
            ] as const
          ).map(([id, label]) => (
            <button
              key={id}
              type="button"
              aria-pressed={filter === id}
              onClick={() => setFilter(id)}
              className={`mc-btn ui-btn ui-btn-sm ${filter === id ? 'mc-btn-toggle-active' : 'mc-btn-gray'}`}
            >
              {label}
            </button>
          ))}
        </div>
      )}

      <div className="flex-1 overflow-y-auto mc-scrollbar p-2.5 space-y-2">
        {showSession && installerSession && (
          <InstallerSessionItem session={installerSession} task={sessionTask} onResume={onResumeInstaller} onDetail={openDetail} />
        )}
        {tasks.length === 0 && !showSession ? (
          <div className="flex flex-col items-center gap-2 py-10 text-center text-xs text-[#717d6b] font-mono-code">
            <PauseCircle size={20} className="text-[#5a6355]" />
            <span>暂无后台任务</span>
            <span className="text-xs text-[#5a6355]">系统同步、Bridge 验证、导入与安装任务会实时显示在这里</span>
          </div>
        ) : visibleTasks.length === 0 && !showSession ? (
          <div className="py-8 text-center text-xs font-mono-code text-[#717d6b]">
            当前筛选条件下暂无任务
          </div>
        ) : (
          visibleTasks.map((task) => (
            <TaskItem key={task.id} task={task} allTasks={tasks} selected={selectedTaskId === task.id} onOpen={openDetail} />
          ))
        )}
        {mode === 'polling' && tasks.length > 0 && (
          <div className="flex items-center justify-center gap-1.5 pt-1 text-xs font-mono-code text-[#8e9988]">
            <Loader2 size={11} className="animate-spin" />
            实时通道不可用，正在轮询任务列表
          </div>
        )}
      </div>
    </aside>
    </>}
    {/* Keep local manual-upload progress alive while its task is minimized. */}
    {selectedTask && (
      <TaskDetailModal
        key={selectedTask.id}
        visible={isOpen && detailOpen}
        task={selectedTask}
        allTasks={tasks}
        onMinimize={() => setDetailOpen(false)}
        onSelectTask={openDetail}
      />
    )}
    </>
  );
};
