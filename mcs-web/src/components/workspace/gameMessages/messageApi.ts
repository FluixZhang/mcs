export interface GameMessage {
  type: string;
  timestamp_ms: number;
  player_uuid?: string;
  player_name?: string;
  text: string;
  source?: string;
  details?: Record<string, unknown> | null;
}
export interface MessageBatch {
  run_id: string;
  sequence: number;
  messages: GameMessage[];
  dropped: number;
}
export interface MessageStatus {
  connected: boolean;
  supported: boolean;
  capabilities?: string[];
  run_id: string | null;
  dropped: number;
  storage_failed: boolean;
}
export interface MessageSnapshot {
  instance_id: string;
  run_id: string | null;
  batches: MessageBatch[];
  next_after: number;
  status: MessageStatus;
}
export interface MessageRun { run_id: string; size_bytes: number }
export interface MessageConfig { retention_runs: number; max_total_bytes: number; batch_interval_ms: number }

export function parseMessageConfig(value: unknown): MessageConfig {
  if (!value || typeof value !== 'object') throw new Error('游戏消息设置响应格式错误。');
  const config = value as MessageConfig;
  if (![config.retention_runs, config.max_total_bytes, config.batch_interval_ms].every(Number.isSafeInteger) ||
      config.retention_runs < 1 || config.retention_runs > 500 || config.max_total_bytes < 1048576 || config.max_total_bytes > 1073741824 ||
      config.batch_interval_ms < 50 || config.batch_interval_ms > 5000) throw new Error('游戏消息设置超出允许范围。');
  return { retention_runs: config.retention_runs, max_total_bytes: config.max_total_bytes, batch_interval_ms: config.batch_interval_ms };
}
export interface MessageRow extends GameMessage { key: string }

const object = (value: unknown): value is Record<string, unknown> => !!value && typeof value === 'object' && !Array.isArray(value);
const nonnegative = (value: unknown): value is number => typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;

export function parseMessageSnapshot(value: unknown, instanceId: string, selectedRun: string | null): MessageSnapshot {
  if (!object(value) || value.instance_id !== instanceId || !(value.run_id === null || typeof value.run_id === 'string') ||
      (selectedRun !== null && value.run_id !== selectedRun) || !nonnegative(value.next_after) || !Array.isArray(value.batches) || value.batches.length > 100 || !object(value.status)) {
    throw new Error('游戏消息响应格式错误或实例不匹配，请刷新重试。');
  }
  const status = value.status;
  if (typeof status.connected !== 'boolean' || typeof status.supported !== 'boolean' || typeof status.storage_failed !== 'boolean' ||
      !(status.run_id === null || typeof status.run_id === 'string') || !nonnegative(status.dropped)) throw new Error('游戏消息状态响应格式错误。');
  if (status.capabilities !== undefined && (!Array.isArray(status.capabilities) || status.capabilities.some(capability => typeof capability !== 'string'))) throw new Error('游戏消息能力响应格式错误。');
  let previous = 0;
  for (const batch of value.batches) {
    if (!object(batch) || batch.run_id !== value.run_id || !nonnegative(batch.sequence) || batch.sequence <= previous ||
        !nonnegative(batch.dropped) || !Array.isArray(batch.messages) || batch.messages.length > 256) throw new Error('游戏消息批次响应格式错误。');
    previous = batch.sequence;
    for (const message of batch.messages) {
      if (!object(message) || typeof message.type !== 'string' || !nonnegative(message.timestamp_ms) || typeof message.text !== 'string' || message.text.length > 32768 ||
          (message.player_name != null && typeof message.player_name !== 'string') || (message.player_uuid != null && typeof message.player_uuid !== 'string')) throw new Error('游戏消息内容响应格式错误。');
      if ((message.source !== undefined && typeof message.source !== 'string') || (message.details != null && !object(message.details))) throw new Error('游戏消息来源响应格式错误。');
    }
  }
  if (previous > value.next_after) throw new Error('游戏消息游标响应格式错误。');
  return value as unknown as MessageSnapshot;
}

export function messageRows(batches: MessageBatch[]): MessageRow[] {
  return batches.flatMap(batch => batch.messages.map((message, index) => ({ ...message, key: `${batch.run_id}:${batch.sequence}:${index}` })));
}

export function mergeMessageRows(existing: MessageRow[], incoming: MessageRow[], limit = 1000): MessageRow[] {
  const rows = new Map(existing.map(row => [row.key, row]));
  incoming.forEach(row => rows.set(row.key, row));
  return [...rows.values()].slice(-limit);
}

export function messageSendError(message: string): string | null {
  if (!message.trim()) return '请输入要发送的消息。';
  if ([...message].length > 996) return '消息不能超过 996 个字符。';
  if (/[\u0000-\u001f\u007f-\u009f]/u.test(message)) return '消息不能包含换行或其他控制字符。';
  return null;
}
function boundedDetail(message: GameMessage, key: string): string | null {
  if (message.source !== 'bridge') return null;
  const value = message.details?.[key];
  return typeof value === 'string' && value.length > 0 && value.length <= 4096 ? value : null;
}

export function messageDisplayText(message: GameMessage): string {
  const key = message.type === 'advancement' ? 'title_legacy' : message.type === 'chat' || message.type === 'death' ? 'message_legacy' : null;
  return (key ? boundedDetail(message, key) : null) ?? message.text;
}

export function messageDescription(message: GameMessage): string | null {
  return message.type === 'advancement' ? boundedDetail(message, 'description_legacy') ?? boundedDetail(message, 'description') : null;
}
export const MESSAGE_CAPABILITIES = [
  ['event_chat', '聊天'], ['event_player_join', '加入'], ['event_player_leave', '离开'],
  ['event_player_death', '死亡'], ['event_player_advancement', '进度'],
] as const;

export function messageSourceLabel(source: unknown): string {
  return source === 'panel_accepted' ? '面板提交 · 广播未确认' : source === 'bridge' ? 'Bridge 捕获' : '来源未标注';
}

export function messageKindLabel(kind: string): string {
  switch (kind) {
    case 'chat': return '聊天'; case 'join': return '加入'; case 'leave': return '离开';
    case 'death': return '死亡'; case 'advancement': return '进度'; case 'system': return '系统';
    default: return '消息';
  }
}

export function messageEndpoint(instanceId: string): string { return `/api/instances/${encodeURIComponent(instanceId)}/messages`; }

export async function messageRequest<T>(url: string, init: RequestInit = {}): Promise<T> {
  const headers = new Headers(init.headers);
  headers.set('X-MCS-Request', '1');
  let response: Response;
  try { response = await fetch(url, { credentials: 'include', ...init, headers }); }
  catch (reason) {
    if (init.signal?.aborted) throw reason;
    throw new Error('无法连接游戏消息服务，请检查网络后重试。');
  }
  if (!response.ok) {
    const errors: Record<number, string> = {
      400: '消息或设置不符合要求，请检查后重试。', 401: '登录已失效，请重新登录。',
      403: '没有管理员权限，或请求来源校验失败。', 404: '消息记录不存在、已清理或服务尚未支持此功能。',
      409: '当前实例状态不允许此操作，请确认服务器已运行。', 413: '提交内容过大，请缩短消息。',
      503: '消息服务暂不可用，请稍后重试。',
    };
    throw new Error(errors[response.status] || `游戏消息请求失败（HTTP ${response.status}）。`);
  }
  try { return await response.json() as T; }
  catch { throw new Error('游戏消息服务返回了无效数据，请刷新重试。'); }
}
