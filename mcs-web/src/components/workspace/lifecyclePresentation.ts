import type { Operation } from './operationsTypes';
import { delayLabel } from './restartSettings.ts';

export const lifecycleKindLabels: Record<string, string> = {
  lifecycle_stop: '停止实例',
  lifecycle_restart: '重启实例',
};

export const lifecycleEventLabels: Record<string, string> = {
  lifecycle_announcement: '倒计时提醒',
};

function seconds(value: unknown): number | null {
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0 ? value : null;
}

export function lifecycleOperationSummary(op: Pick<Operation, 'kind' | 'context'>): string {
  if (!Object.hasOwn(lifecycleKindLabels, op.kind) || !op.context) return '';
  const parts = [];
  if (op.context.trigger === 'daily') parts.push('每日定时重启');
  if (op.context.trigger === 'manual') parts.push('手动触发');
  const delay = seconds(op.context.delay_seconds);
  if (delay !== null) parts.push(delay === 0 ? '不使用倒计时' : `倒计时：${delayLabel(delay)}`);
  return parts.join(' · ');
}

// History is a snapshot. Never turn a recorded announcement into a live timer.
export function lifecycleEventSummary(ev: {kind: string; details?: Record<string, unknown> | null}): string {
  if (ev.kind !== 'lifecycle_announcement') return '';
  const remaining = seconds(ev.details?.remaining_seconds);
  return remaining === null ? '' : `记录时剩余 ${remaining} 秒`;
}

export function lifecycleResultSummary(op: Pick<Operation, 'kind' | 'result'>): string {
  if (!Object.hasOwn(lifecycleKindLabels, op.kind) || !op.result) return '';
  const {code, payload} = op.result;
  if (code === 'succeeded') return op.kind === 'lifecycle_restart' ? '实例已停止并重新启动。' : '实例已正常停止。';
  if (!payload || typeof payload !== 'object') return '';
  if (code === 'interrupted' && 'reason' in payload) {
    if (payload.reason === 'supervisor_shutdown') return '管理服务关闭，操作已中断。';
    if (payload.reason === 'supervisor_restarted') return '管理服务已重启，原操作未恢复。';
  }
  if (code === 'failed' && 'phase' in payload) {
    switch (payload.phase) {
      case 'countdown': return '操作在倒计时阶段失败。';
      case 'stopping': return '操作在停止实例阶段失败。';
      case 'starting': return '操作在重新启动阶段失败。';
    }
  }
  return '';
}
