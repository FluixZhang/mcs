export interface RestartSettings {
  enabled: boolean;
  time: string;
  delay_seconds: number;
  delay_options: number[];
  timezone: string;
}

export function normalizeTime(input: string): string | null {
  const match = /^(\d{1,2})(?::(\d{2}))?$/.exec(input);
  if (!match || Number(match[1]) > 23 || Number(match[2] ?? 0) > 59) return null;
  return `${match[1].padStart(2, '0')}:${match[2] ?? '00'}`;
}

export function delayLabel(seconds: number) {
  if (!seconds) return '立即';
  return seconds % 60 === 0 ? `${seconds / 60} 分钟` : `${seconds} 秒`;
}

async function request(instanceId: string, resource: string, signal: AbortSignal, method: string, payload?: object) {
  const response = await fetch(`/api/instances/${encodeURIComponent(instanceId)}/${resource}`, {
    method, signal, credentials: 'include',
    ...(payload && { headers: { 'Content-Type': 'application/json', 'X-MCS-Request': '1' }, body: JSON.stringify(payload) }),
  });
  const data = await response.json().catch(() => null);
  if (!response.ok) throw new Error(data?.message || (response.status === 409 ? '已有操作进行中，请稍后重试。' : `请求失败（${response.status}）`));
  return data;
}

export async function restartSettings(id: string, signal: AbortSignal, payload?: Pick<RestartSettings, 'time' | 'enabled' | 'delay_seconds'>): Promise<RestartSettings> {
  const data = await request(id, 'restart-settings', signal, payload ? 'PUT' : 'GET', payload);
  if (typeof data?.enabled !== 'boolean' || typeof data.time !== 'string' || normalizeTime(data.time) !== data.time ||
      typeof data.timezone !== 'string' || !Array.isArray(data.delay_options) || !data.delay_options.length ||
      !data.delay_options.every((n: number) => Number.isSafeInteger(n) && n > 0) ||
      (data.delay_seconds !== 0 && !data.delay_options.includes(data.delay_seconds))) throw new Error('重启设置格式无效');
  return data;
}

export async function lifecycleAction(id: string, signal: AbortSignal, action: 'stop' | 'restart', delay_seconds: number): Promise<string> {
  const data = await request(id, 'lifecycle-action', signal, 'POST', { action, delay_seconds });
  if (!data?.operation_id || typeof data.operation_id !== 'string') throw new Error('结果尚未确认，请查看操作与事件。');
  return data.operation_id;
}
