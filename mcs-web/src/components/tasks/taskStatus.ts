import type { TaskRecord } from './taskTypes';
import {
  TONE_STYLES,
  isActiveStatus,
  normalizeTaskStatus,
  statusPresentation,
  type CanonicalTaskStatus,
} from './taskSemantics.ts';

export type TaskPhase =
  | 'queued'
  | 'running'
  | 'cancelling'
  | 'succeeded'
  | 'partial'
  | 'stopped'
  | 'failed'
  | 'cancelled'
  | 'blocked'
  | 'unknown';

/** Normalizes the backend's status vocabulary into a stable set. */
export function normalizePhase(status?: string): TaskPhase {
  const canonical: CanonicalTaskStatus = normalizeTaskStatus(status);
  switch (canonical) {
    case 'queued':
      return 'queued';
    case 'waiting':
    case 'running':
      return 'running';
    case 'cancelling':
      return 'cancelling';
    case 'succeeded':
      return 'succeeded';
    case 'partial':
      return 'partial';
    case 'stopped':
      return 'stopped';
    case 'failed':
      return 'failed';
    case 'cancelled':
      return 'cancelled';
    case 'blocked':
      return 'blocked';
    default:
      return 'unknown';
  }
}

/** Non-terminal tasks keep the drawer active and increment the header badge. */
export const isActivePhase = (phase: TaskPhase): boolean => isActiveStatus(phase);

/** The local wizard can be active before it has a backend task, or after analysis finishes. */
export function activeTaskCount(tasks: readonly TaskRecord[], session: { active: boolean; taskId?: string } | null): number {
  return (session?.active ? 1 : 0) + tasks.filter(task =>
    !(session?.active && session.taskId === task.id) && isActivePhase(normalizePhase(task.status))
  ).length;
}

export const phaseLabel: Record<TaskPhase, string> = {
  queued: '排队中',
  running: '进行中',
  cancelling: '取消中',
  succeeded: '已完成',
  partial: '部分完成',
  stopped: '已停止',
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
  queued: TONE_STYLES.neutral,
  running: TONE_STYLES.running,
  cancelling: {
    ...TONE_STYLES.warning,
    dot: 'bg-[#e8c252] animate-pulse',
  },
  succeeded: TONE_STYLES.success,
  partial: TONE_STYLES.warning,
  stopped: TONE_STYLES.warning,
  failed: TONE_STYLES.danger,
  cancelled: TONE_STYLES.warning,
  blocked: {
    ...TONE_STYLES.warning,
    dot: 'bg-[#e8c252] animate-pulse',
  },
  unknown: TONE_STYLES.neutral,
};

export function taskStatusPresentation(status?: string) {
  return statusPresentation(status);
}

export function isSystemTask(task: Pick<TaskRecord, 'kind' | 'scope'>): boolean {
  if (task.scope === 'system') return true;
  if (task.scope === 'user') return false;
  const kind = (task.kind ?? '').toLowerCase();
  return kind !== 'import' && kind !== 'installation';
}

export function kindLabel(kind?: string): string {
  switch ((kind ?? '').toLowerCase()) {
    case 'import':
      return '导入分析';
    case 'installation':
      return '安装部署';
    case 'server_metadata_sync':
      return '元数据同步';
    case 'bridge_validation_sync':
      return 'Bridge 目录同步';
    case 'bridge_auto_match':
      return 'Bridge 自动匹配';
    case 'bridge_verify_run':
      return 'Bridge 实测验证';
    case 'bridge_lab_cleanup':
      return '实验室存储清理';
    case 'foundation_cache_clear':
      return '基础缓存清理';
    case 'data_area_clean':
      return '全局数据清理';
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
