// Canonical task & operation status vocabulary and 5-tone semantic presentation.
// Aligned with index.css semantic tokens (--mc-sem-*, .mc-pill-*, .mc-progress-fill-*).
// Pure TypeScript (no JSX / Vite-only syntax) so Node `--experimental-strip-types`
// unit tests can import this module directly.

export type SemanticTone = 'running' | 'success' | 'warning' | 'danger' | 'neutral';

export type CanonicalTaskStatus =
  | 'queued'
  | 'waiting'
  | 'running'
  | 'cancelling'
  | 'blocked'
  | 'succeeded'
  | 'partial'
  | 'stopped'
  | 'cancelled'
  | 'failed'
  | 'not_tested'
  | 'unknown';

export interface ToneStyle {
  badge: string;
  dot: string;
  text: string;
  bar: string;
  pulse: boolean;
}

export interface StatusPresentation extends ToneStyle {
  canonical: CanonicalTaskStatus;
  tone: SemanticTone;
  label: string;
  active: boolean;
}

export const TONE_STYLES: Record<SemanticTone, ToneStyle> = {
  running: {
    badge: 'mc-pill mc-pill-running',
    dot: 'bg-[#5fd4f0] animate-pulse',
    text: 'text-[#5fd4f0]',
    bar: 'mc-progress-fill-running',
    pulse: true,
  },
  success: {
    badge: 'mc-pill mc-pill-success',
    dot: 'bg-[#7be068]',
    text: 'text-[#7be068]',
    bar: 'mc-progress-fill-success',
    pulse: false,
  },
  warning: {
    badge: 'mc-pill mc-pill-warning',
    dot: 'bg-[#e8c252]',
    text: 'text-[#e8c252]',
    bar: 'mc-progress-fill-warning',
    pulse: false,
  },
  danger: {
    badge: 'mc-pill mc-pill-danger',
    dot: 'bg-[#ff7373]',
    text: 'text-[#ff7373]',
    bar: 'mc-progress-fill-danger',
    pulse: false,
  },
  neutral: {
    badge: 'mc-pill mc-pill-neutral',
    dot: 'bg-[#626c5e]',
    text: 'text-[#9aa695]',
    bar: 'bg-[#626c5e]',
    pulse: false,
  },
};

export const CANONICAL_STATUS_LABELS: Record<CanonicalTaskStatus, string> = {
  queued: '排队中',
  waiting: '等待前置任务',
  running: '进行中',
  cancelling: '取消中',
  blocked: '待处理',
  succeeded: '已完成',
  partial: '部分完成',
  stopped: '已停止',
  cancelled: '已取消',
  failed: '失败',
  not_tested: '未测试',
  unknown: '未知',
};

export function normalizeTaskStatus(status?: string | null): CanonicalTaskStatus {
  switch ((status ?? '').trim().toLowerCase()) {
    case 'queued':
    case 'pending':
      return 'queued';
    case 'waiting_for_sync':
    case 'waiting_for_prerequisite':
      return 'waiting';
    case 'running':
    case 'in_progress':
    case 'inprogress':
    case 'processing':
    case 'starting':
    case 'syncing':
    case 'publishing':
    case 'executing':
      return 'running';
    case 'cancelling':
    case 'canceling':
      return 'cancelling';
    case 'blocked':
    case 'waiting':
    case 'awaiting':
    case 'awaiting_files':
    case 'awaiting_confirmation':
    case 'paused':
      return 'blocked';
    case 'succeeded':
    case 'success':
    case 'complete':
    case 'completed':
    case 'passed':
    case 'committed':
    case 'ready':
    case 'already_satisfied':
      return 'succeeded';
    case 'partial':
    case 'partial_failure':
    case 'batch_incomplete':
      return 'partial';
    case 'stopped':
    case 'unmatched':
    case 'finished':
      return 'stopped';
    case 'cancelled':
    case 'canceled':
      return 'cancelled';
    case 'failed':
    case 'failure':
    case 'error':
    case 'crashed':
    case 'interrupted':
    case 'spawn_failed':
    case 'killed':
    case 'http_error':
      return 'failed';
    case 'not_tested':
    case 'skipped':
      return 'not_tested';
    default:
      return 'unknown';
  }
}

export function isActiveStatus(status?: string | null): boolean {
  const canonical = normalizeTaskStatus(status);
  return (
    canonical === 'queued' ||
    canonical === 'waiting' ||
    canonical === 'running' ||
    canonical === 'cancelling' ||
    canonical === 'blocked'
  );
}

export function statusTone(status?: string | null): SemanticTone {
  switch (normalizeTaskStatus(status)) {
    case 'waiting':
    case 'running':
      return 'running';
    case 'succeeded':
      return 'success';
    case 'cancelling':
    case 'blocked':
    case 'partial':
    case 'stopped':
    case 'cancelled':
      return 'warning';
    case 'failed':
      return 'danger';
    case 'queued':
    case 'not_tested':
    case 'unknown':
    default:
      return 'neutral';
  }
}

export function statusLabel(status?: string | null): string {
  const raw = (status ?? '').trim().toLowerCase();
  if (raw === 'waiting_for_sync') return '等待目录同步';
  if (raw === 'waiting_for_prerequisite') return '等待前置任务';
  if (raw === 'passed') return '通过';
  if (raw === 'unmatched') return '未匹配';
  if (raw === 'interrupted') return '已中断';
  if (raw === 'skipped') return '未检查';
  return CANONICAL_STATUS_LABELS[normalizeTaskStatus(status)];
}

export function toneStyle(tone: SemanticTone): ToneStyle {
  return TONE_STYLES[tone];
}

export function statusPresentation(status?: string | null): StatusPresentation {
  const canonical = normalizeTaskStatus(status);
  const tone = statusTone(canonical);
  const base = TONE_STYLES[tone];
  const pulse =
    canonical === 'waiting' ||
    canonical === 'running' ||
    canonical === 'cancelling' ||
    canonical === 'blocked';
  return {
    ...base,
    dot: pulse && !base.dot.includes('animate-pulse') ? `${base.dot} animate-pulse` : base.dot,
    pulse,
    canonical,
    tone,
    label: statusLabel(status),
    active: isActiveStatus(canonical),
  };
}

/** Validates that a backend-provided action URL is a safe same-origin `/api/...` path. */
export function isSafeInternalApiUrl(url?: string | null): url is string {
  if (typeof url !== 'string') return false;
  const trimmed = url.trim();
  if (!trimmed.startsWith('/api/')) return false;
  if (trimmed.startsWith('//') || trimmed.includes('..') || /[\r\n]/.test(trimmed)) return false;
  return true;
}
