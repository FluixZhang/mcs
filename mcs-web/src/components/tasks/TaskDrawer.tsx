import React, { useEffect, useRef, useState } from 'react';
import { ChevronsRight, ListChecks, Loader2, Maximize2, PauseCircle, PlayCircle, X } from 'lucide-react';
import type { TaskRecord } from './taskTypes';
import { ManualModsPanel } from './ManualModsPanel';
import {
  formatTaskTime,
  isActivePhase,
  kindLabel,
  normalizePhase,
  phaseLabel,
  phaseStyle,
  type TaskPhase,
} from './taskStatus';
import { TaskResultView, formatProgressDetail, type ProgressDetail } from './TaskResultView';
import type { TaskStreamMode } from './useTaskStream';

export interface InstallerSession {
  active: boolean;
  label: string;
  step: string;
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
      return 'text-[#ff6b6b]';
    case 'warn':
    case 'warning':
      return 'text-[#e5c158]';
    case 'debug':
      return 'text-[#7f8a78]';
    default:
      return 'text-[#8fdf76]';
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
    return <div className="px-3 py-2 text-[10px] italic text-[#717d6b]">暂无日志输出。</div>;
  }
  return (
    <div
      ref={scrollRef}
      className="max-h-[50vh] overflow-y-auto mc-scrollbar bg-[#0c0e0b] border border-black p-2 font-mono-code text-[10px] leading-relaxed space-y-0.5"
    >
      {logs.map((entry, index) => (
        <div key={entry.seq ?? index} className="flex items-start gap-1.5">
          <span className="shrink-0 text-[#5a6355]">[{entry.stage || 'stage'}]</span>
          <span className={`shrink-0 font-bold ${logLevelClass(entry.level)}`}>
            {(entry.level || 'info').toUpperCase()}
          </span>
          <span className="break-all text-[#d8ded3]">{entry.message}</span>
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
      <div className="h-2.5 flex-1 bg-[#0d0f0c] border border-black overflow-hidden">
        {percent === null ? (
          active ? <div className={`h-full w-1/3 ${style.bar} animate-pulse`} /> : null
        ) : (
          <div className={`h-full ${style.bar}`} style={{ width: `${percent}%` }} />
        )}
      </div>
      {detailText ? (
        <span className="shrink-0 text-right text-[9px] font-mono-code text-[#7d8777]">{detailText}</span>
      ) : null}
      <span className="w-10 shrink-0 text-right text-[10px] font-mono-code text-[#a4ad9f]">
        {percent === null ? (active ? '…' : phase === 'succeeded' ? '100%' : '—') : `${percent}%`}
      </span>
    </div>
  );
};

const TaskItem: React.FC<{ task: TaskRecord; onOpen: (task: TaskRecord) => void }> = ({
  task,
  onOpen,
}) => {
  const phase = normalizePhase(task.status);
  const style = phaseStyle[phase];
  const label = deriveTaskLabel(task);
  return (
    <button
      type="button"
      onClick={() => onOpen(task)}
      title={label.text}
      aria-label={`查看任务详情：${label.text}`}
      className="w-full text-left border-2 border-black bg-[#1b2118] p-2.5 hover:bg-[#222b1d] focus:outline-none focus:border-[#55ff55] transition-colors"
    >
      <div className="flex items-start gap-2">
        <Maximize2 size={13} className="mt-0.5 shrink-0 text-[#a4ad9f]" />
        <span className="min-w-0 flex-1 truncate text-[11px] font-mono-code text-[#e8ece1]">
          {label.text}
        </span>
      </div>
      <div className="mt-2 flex items-center gap-2 pl-5">
        <span className={`shrink-0 border px-1.5 py-0.5 text-[9px] font-pixel ${style.badge}`}>
          {phaseLabel[phase]}
        </span>
        <div className="min-w-0 flex-1">
          <ProgressBar phase={phase} progress={task.progress} />
        </div>
        <span
          className="shrink-0 text-[9px] font-mono-code text-[#7d8777]"
          title={formatTaskTime(task.created)}
        >
          {formatRelativeTime(task.created)}
        </span>
      </div>
      <div className="mt-1 truncate pl-5 text-[9px] font-mono-code text-[#7d8777]">
        {task.stage || task.id}
      </div>
    </button>
  );
};

const TaskDetailModal: React.FC<{ task: TaskRecord; onClose: () => void }> = ({ task, onClose }) => {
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

  // Focus the dialog on open and hand focus back to the trigger on close.
  useEffect(() => {
    restoreRef.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    panelRef.current?.focus();
    return () => {
      restoreRef.current?.focus();
    };
  }, []);

  // Escape closes the dialog.
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        onClose();
      }
    };
    document.addEventListener('keydown', handleKeyDown);
    return () => document.removeEventListener('keydown', handleKeyDown);
  }, [onClose]);

  // Keep the newest log line in view as the task streams.
  useEffect(() => {
    const element = logRef.current;
    if (element) element.scrollTop = element.scrollHeight;
  }, [logs.length, task.id]);

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/80 p-0 sm:p-4 backdrop-blur-xs"
      onClick={onClose}
    >
      <div
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby="task-detail-title"
        tabIndex={-1}
        data-testid="task-detail-modal"
        onClick={(event) => event.stopPropagation()}
        className="mc-panel flex h-[100dvh] max-h-[100dvh] w-full max-w-[720px] flex-col border-4 border-black bg-[#242823] text-[#e8ece1] shadow-2xl outline-none sm:h-auto sm:max-h-[calc(100dvh-2rem)]"
      >
        <header className="flex shrink-0 items-start justify-between gap-3 border-b-2 border-black bg-[#1a1e18] px-4 py-3">
          <div className="min-w-0">
            <div className="font-pixel text-[10px] text-[#8e9988]">任务详情</div>
            <h2 id="task-detail-title" className="mt-1 break-words font-mono-code text-[13px] leading-relaxed text-[#e5c158]">
              {label.text}
            </h2>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭任务详情"
            className="shrink-0 border border-transparent p-2 text-[#97a391] hover:border-black hover:bg-[#2b3327] hover:text-white transition-colors"
          >
            <X size={16} />
          </button>
        </header>

        <div className="mc-scrollbar min-h-0 flex-1 space-y-3 overflow-y-auto p-3">
          <div className="space-y-2 border-2 border-black bg-[#1b2118] p-3">
            <div className="flex items-center justify-between gap-2">
              <span className={`border px-1.5 py-0.5 text-[9px] font-pixel ${style.badge}`}>
                {phaseLabel[phase]}
              </span>
              <span className="text-[10px] font-mono-code text-[#8e9988]">{kindLabel(task.kind)}</span>
            </div>
            <ProgressBar phase={phase} progress={task.progress} detailText={detailText} />
            <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1 text-[11px] font-mono-code">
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

          <ManualModsPanel key={task.id} task={task} />
          {(task.error || phase === 'failed') && (
            <div className="border border-[#6b2b2b] bg-[#241717] p-3 text-[11px] text-[#f0b0b0] break-words">
              <div className="mb-1 font-pixel text-[10px] text-[#ff6b6b]">错误</div>
              {task.error || '任务失败'}
            </div>
          )}

          <div>
            <div className="mb-1 flex items-center justify-between">
              <span className="font-pixel text-[10px] text-[#8e9988]">日志</span>
              <span className="text-[9px] font-mono-code text-[#717d6b]">{logs.length} 条</span>
            </div>
            <TaskLogs logs={task.logs} scrollRef={logRef} />
          </div>

          <div>
            <div className="mb-1 font-pixel text-[10px] text-[#8e9988]">结果</div>
            <div className="border border-[#2a3124] bg-[#151913] p-2">
              <TaskResultView task={task} />
            </div>
          </div>
        </div>
      </div>
    </div>
  );
};

const InstallerSessionItem: React.FC<{ session: InstallerSession; onResume: () => void }> = ({ session, onResume }) => (
  <div className="border-2 border-[#5a4a20] bg-[#241f18] p-2.5" data-testid="installer-session-entry">
    <div className="flex items-center gap-2">
      <PlayCircle size={13} className="shrink-0 text-[#e5c158]" />
      <span className="min-w-0 flex-1 truncate text-[11px] font-mono-code text-[#e8ece1]">
        进行中的新建{session.label ? ` · ${session.label}` : ''}
      </span>
      <span className="shrink-0 border border-[#5a4a20] bg-[#33260f] px-1.5 py-0.5 text-[9px] font-pixel text-[#e5c158]">
        未完成
      </span>
    </div>
    <div className="mt-1 pl-5 text-[9px] font-mono-code text-[#8e9988]">
      {session.step ? `当前步骤：${session.step}` : '安装向导进行中'}
    </div>
    <button
      type="button"
      onClick={onResume}
      className="mc-btn mc-btn-green mt-2 w-full py-1.5 px-3 text-[10px] flex items-center justify-center gap-1.5"
    >
      <ChevronsRight size={12} /> 继续
    </button>
  </div>
);

export const TaskDrawer: React.FC<TaskDrawerProps> = ({
  isOpen,
  onToggle,
  tasks,
  mode,
  installerSession,
  onResumeInstaller,
}) => {
  const [selectedTaskId, setSelectedTaskId] = useState<string | null>(null);
  const activeCount = tasks.filter((task) => isActivePhase(normalizePhase(task.status))).length;
  const showSession = !!installerSession?.active;
  const selectedTask = selectedTaskId ? tasks.find((task) => task.id === selectedTaskId) ?? null : null;

  // Collapsing the drawer hides the list, so drop any open detail view.
  useEffect(() => {
    if (!isOpen) setSelectedTaskId(null);
  }, [isOpen]);

  if (!isOpen) {
    return (
      <aside className="shrink-0 w-10 border-l-4 border-black bg-[#1f241d] flex flex-col items-center py-3 gap-3">
        <button
          type="button"
          onClick={onToggle}
          title="展开任务面板"
          className="relative p-1.5 text-[#a4ad9f] hover:text-white hover:bg-[#2b3327] border border-transparent hover:border-black transition-colors"
        >
          <ListChecks size={16} />
          {(activeCount > 0 || showSession) && (
            <span className="absolute -top-1 -right-1 min-w-[14px] h-[14px] px-0.5 grid place-items-center bg-[#e5c158] text-[#121411] text-[8px] font-pixel border border-black">
              {activeCount + (showSession ? 1 : 0)}
            </span>
          )}
        </button>
        <span className="font-pixel text-[9px] text-[#717d6b] [writing-mode:vertical-rl]">任务</span>
      </aside>
    );
  }

  return (
    <aside className="shrink-0 w-[420px] sm:w-[480px] max-w-[100vw] border-l-4 border-black bg-[#1f241d] flex flex-col overflow-hidden">
      <div className="bg-[#171a15] px-3 py-2.5 border-b-2 border-black flex items-center justify-between gap-2">
        <div className="flex items-center gap-2 min-w-0">
          <ListChecks size={14} className="shrink-0 text-[#55ff55]" />
          <span className="font-pixel text-[11px] text-[#e5c158] truncate">任务</span>
        </div>
        <button
          type="button"
          onClick={onToggle}
          title="收起任务面板"
          className="p-1 text-[#97a391] hover:text-white hover:bg-[#2b3327] border border-transparent hover:border-black transition-colors"
        >
          <ChevronsRight size={14} />
        </button>
      </div>

      <div className="flex-1 overflow-y-auto mc-scrollbar p-2.5 space-y-2">
        {showSession && installerSession && (
          <InstallerSessionItem session={installerSession} onResume={onResumeInstaller} />
        )}
        {tasks.length === 0 && !showSession ? (
          <div className="flex flex-col items-center gap-2 py-10 text-center text-[11px] text-[#717d6b] font-mono-code">
            <PauseCircle size={20} className="text-[#5a6355]" />
            <span>暂无后台任务</span>
            <span className="text-[10px] text-[#5a6355]">导入或安装任务会实时显示在这里</span>
          </div>
        ) : (
          tasks.map((task) => (
            <TaskItem key={task.id} task={task} onOpen={(opened) => setSelectedTaskId(opened.id)} />
          ))
        )}
        {mode === 'polling' && tasks.length > 0 && (
          <div className="flex items-center justify-center gap-1.5 pt-1 text-[9px] font-mono-code text-[#8e9988]">
            <Loader2 size={11} className="animate-spin" />
            实时通道不可用，正在轮询任务列表
          </div>
        )}
      </div>

      {selectedTask && <TaskDetailModal task={selectedTask} onClose={() => setSelectedTaskId(null)} />}
    </aside>
  );
};
