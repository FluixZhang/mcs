import type { TaskRecord } from './taskTypes';

export type TaskPhase =
  | 'running'
  | 'succeeded'
  | 'failed'
  | 'cancelled'
  | 'blocked'
  | 'unknown';

/** Normalizes the backend's status vocabulary into a small, stable set. */
export function normalizePhase(status?: string): TaskPhase {
  switch ((status ?? '').trim().toLowerCase()) {
    case 'running':
    case 'in_progress':
    case 'inprogress':
    case 'processing':
    case 'starting':
      return 'running';
    case 'succeeded':
    case 'success':
    case 'complete':
    case 'completed':
    case 'ready':
      return 'succeeded';
    case 'failed':
    case 'failure':
    case 'error':
      return 'failed';
    case 'cancelled':
    case 'canceled':
      return 'cancelled';
    case 'blocked':
    case 'waiting':
    case 'awaiting':
    case 'paused':
      return 'blocked';
    default:
      return 'unknown';
  }
}

/** Non-terminal tasks keep the drawer polling. */
export const isActivePhase = (phase: TaskPhase): boolean =>
  phase === 'running' || phase === 'blocked';

/** The local wizard can be active before it has a backend task, or after analysis finishes. */
export function activeTaskCount(tasks: readonly TaskRecord[], session: { active: boolean; taskId?: string } | null): number {
  return (session?.active ? 1 : 0) + tasks.filter(task =>
    !(session?.active && session.taskId === task.id) && isActivePhase(normalizePhase(task.status))
  ).length;
}

export const phaseLabel: Record<TaskPhase, string> = {
  running: '进行中',
  succeeded: '已完成',
  failed: '失败',
  cancelled: '已取消',
  blocked: '需要人工介入',
  unknown: '未知',
};

export interface PhaseStyle {
  badge: string;
  dot: string;
  text: string;
  bar: string;
}

export const phaseStyle: Record<TaskPhase, PhaseStyle> = {
  running: {
    badge: 'bg-[#183014] text-[#55ff55] border-[#2b5924]',
    dot: 'bg-[#55ff55] animate-pulse',
    text: 'text-[#55ff55]',
    bar: 'bg-[#55ff55]',
  },
  succeeded: {
    badge: 'bg-[#1a2118] text-[#8fdf76] border-[#2b4c24]',
    dot: 'bg-[#8fdf76]',
    text: 'text-[#8fdf76]',
    bar: 'bg-[#55ff55]',
  },
  failed: {
    badge: 'bg-[#291818] text-[#ff6b6b] border-[#6b2b2b]',
    dot: 'bg-[#ff6b6b]',
    text: 'text-[#ff6b6b]',
    bar: 'bg-[#b83737]',
  },
  cancelled: {
    badge: 'bg-[#241f18] text-[#e5c158] border-[#5a4a20]',
    dot: 'bg-[#e5c158]',
    text: 'text-[#e5c158]',
    bar: 'bg-[#e5c158]',
  },
  blocked: {
    badge: 'bg-[#241f18] text-[#e5c158] border-[#5a4a20]',
    dot: 'bg-[#e5c158] animate-pulse',
    text: 'text-[#e5c158]',
    bar: 'bg-[#e5c158]',
  },
  unknown: {
    badge: 'bg-[#151813] text-[#8e9988] border-[#252a21]',
    dot: 'bg-[#707a6b]',
    text: 'text-[#8e9988]',
    bar: 'bg-[#707a6b]',
  },
};

export function kindLabel(kind?: string): string {
  switch ((kind ?? '').toLowerCase()) {
    case 'import':
      return '导入分析';
    case 'installation':
      return '安装部署';
    case 'server_metadata_sync':
      return '元数据同步';
    default:
      return kind || '任务';
  }
}

function parseCreated(created?: number | string): number | null {
  if (created === null || created === undefined) return null;
  if (typeof created === 'number') {
    if (!Number.isFinite(created)) return null;
    // Backend timestamps are epoch milliseconds; tolerate seconds.
    return created < 1e12 ? created * 1000 : created;
  }
  const raw = created.trim();
  if (!raw) return null;
  const numeric = /^\d+$/.test(raw) ? Number(raw) : NaN;
  if (Number.isFinite(numeric)) {
    return numeric < 1e12 ? numeric * 1000 : numeric;
  }
  const parsed = Date.parse(raw);
  return Number.isNaN(parsed) ? null : parsed;
}

export function formatTaskTime(created?: number | string): string {
  const ms = parseCreated(created);
  if (ms === null) return typeof created === 'string' ? created : '';
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) return typeof created === 'string' ? created : '';
  return date.toLocaleString('zh-CN', { hour12: false });
}

/** Newest first, stable for entries with equal/missing timestamps. */
export function sortTasksNewestFirst(tasks: TaskRecord[]): TaskRecord[] {
  return tasks
    .map((task, index) => ({ task, index }))
    .sort((a, b) => {
      const diff = (parseCreated(b.task.created) ?? 0) - (parseCreated(a.task.created) ?? 0);
      return diff !== 0 ? diff : a.index - b.index;
    })
    .map((entry) => entry.task);
}
