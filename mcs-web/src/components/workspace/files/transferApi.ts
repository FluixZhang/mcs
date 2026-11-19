import {
  FileFailure,
  filesRequest,
  joinPath,
  parentPath,
  validPath,
  type FileEntry,
  type TextDocument,
} from './api.ts';

export type TransferMode = 'copy' | 'move';
export type TransferResolution = 'skip' | 'overwrite';
export type TransferPreflightStatus = 'create' | 'merge' | 'conflict' | 'skip_only';

export type TransferPhase =
  | 'idle'
  | 'preparing'
  | 'ready'
  | 'stale'
  | 'committing'
  | 'uncertain'
  | 'partial_error'
  | 'error';

export interface TransferNodeMetadata {
  path: string;
  kind: string;
  size: number | null;
  mtime: number | null;
  revision: string;
}

export interface TransferPreflightRequestItem {
  path: string;
  expected_revision: string;
}

export interface TransferPreflightRequest {
  mode: TransferMode;
  destination: string;
  items: TransferPreflightRequestItem[];
}

export interface TransferPreflightItem {
  source: TransferNodeMetadata;
  target: TransferNodeMetadata | null;
  destination: string;
  status: TransferPreflightStatus;
  reason?: string;
}

export interface TransferPreflightResponse {
  token: string;
  items: TransferPreflightItem[];
}

export interface TransferDecision {
  destination: string;
  resolution: TransferResolution;
}

export interface TransferCommitRequest {
  mode: TransferMode;
  destination: string;
  items: TransferPreflightRequestItem[];
  token: string;
  confirmed: true;
  decisions: TransferDecision[];
}

export interface TransferCommitResponse {
  completed: number;
  skipped: number;
  failed: number;
  requires_reload: boolean;
  audit_pending: boolean;
  message?: string;
}

export interface TransferCompletedResult {
  audit_pending?: boolean;
  requires_review?: boolean;
}

export class TransferProtocolError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'TransferProtocolError';
  }
}

export type TransferErrorKind =
  | 'stale'
  | 'forbidden'
  | 'not_found'
  | 'limit'
  | 'invalid'
  | 'protocol'
  | 'uncertain'
  | 'network'
  | 'unknown';

export interface ClassifiedTransferError {
  kind: TransferErrorKind;
  message: string;
}

const VALID_STATUSES = new Set<TransferPreflightStatus>([
  'create',
  'merge',
  'conflict',
  'skip_only',
]);

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === 'object' && !Array.isArray(value);
}

function isNonEmptyString(value: unknown): value is string {
  return typeof value === 'string' && value.trim().length > 0;
}

function isNullableFiniteNumber(value: unknown): value is number | null {
  return value === null || (typeof value === 'number' && Number.isFinite(value));
}

function parseNodeMetadata(raw: unknown, label: string): TransferNodeMetadata {
  if (!isPlainObject(raw)) {
    throw new TransferProtocolError(`响应缺少有效的 ${label} 元数据`);
  }
  if (!isNonEmptyString(raw.path)) {
    throw new TransferProtocolError(`响应 ${label}.path 字段缺失或无效`);
  }
  if (!isNonEmptyString(raw.kind)) {
    throw new TransferProtocolError(`响应 ${label}.kind 字段缺失或无效`);
  }
  if (!isNonEmptyString(raw.revision)) {
    throw new TransferProtocolError(`响应 ${label}.revision 字段缺失或无效`);
  }
  if (!isNullableFiniteNumber(raw.size)) {
    throw new TransferProtocolError(`响应 ${label}.size 字段类型无效`);
  }
  if (!isNullableFiniteNumber(raw.mtime)) {
    throw new TransferProtocolError(`响应 ${label}.mtime 字段类型无效`);
  }
  return {
    path: raw.path,
    kind: raw.kind,
    size: raw.size,
    mtime: raw.mtime,
    revision: raw.revision,
  };
}

export function parsePreflightResponse(raw: unknown): TransferPreflightResponse {
  if (!isPlainObject(raw)) {
    throw new TransferProtocolError('预检响应格式无效');
  }
  if (!isNonEmptyString(raw.token)) {
    throw new TransferProtocolError('预检响应缺少有效的 token');
  }
  if (!Array.isArray(raw.items)) {
    throw new TransferProtocolError('预检响应缺少 items 列表');
  }

  const seenDestinations = new Set<string>();
  const items: TransferPreflightItem[] = raw.items.map((entry, index) => {
    if (!isPlainObject(entry)) {
      throw new TransferProtocolError(`预检条目 #${index + 1} 格式无效`);
    }
    if (!isNonEmptyString(entry.destination)) {
      throw new TransferProtocolError(`预检条目 #${index + 1} 缺少 destination`);
    }
    if (seenDestinations.has(entry.destination)) {
      throw new TransferProtocolError(`预检条目 destination 重复：${entry.destination}`);
    }
    seenDestinations.add(entry.destination);

    if (typeof entry.status !== 'string' || !VALID_STATUSES.has(entry.status as TransferPreflightStatus)) {
      throw new TransferProtocolError(`预检条目 ${entry.destination} 状态无效`);
    }
    const status = entry.status as TransferPreflightStatus;

    const source = parseNodeMetadata(entry.source, `items[${index}].source`);
    let target: TransferNodeMetadata | null = null;
    if (entry.target !== null) {
      target = parseNodeMetadata(entry.target, `items[${index}].target`);
    }
    if (status === 'conflict' && !target) {
      throw new TransferProtocolError(`冲突条目 ${entry.destination} 缺少目标元数据`);
    }
    if (entry.reason !== undefined && typeof entry.reason !== 'string') {
      throw new TransferProtocolError(`预检条目 ${entry.destination} 的 reason 字段无效`);
    }

    return {
      source,
      target,
      destination: entry.destination,
      status,
      ...(entry.reason !== undefined ? { reason: entry.reason } : {}),
    };
  });

  return { token: raw.token, items };
}

export function parseCommitResponse(raw: unknown): TransferCommitResponse {
  if (!isPlainObject(raw)) {
    throw new TransferProtocolError('提交响应格式无效，结果待核对');
  }
  const { completed, skipped, failed, requires_reload, audit_pending, message } = raw;
  if (
    typeof completed !== 'number' ||
    !Number.isFinite(completed) ||
    completed < 0 ||
    typeof skipped !== 'number' ||
    !Number.isFinite(skipped) ||
    skipped < 0 ||
    typeof failed !== 'number' ||
    !Number.isFinite(failed) ||
    failed < 0 ||
    typeof requires_reload !== 'boolean' ||
    typeof audit_pending !== 'boolean' ||
    (message !== undefined && typeof message !== 'string')
  ) {
    throw new TransferProtocolError('提交响应缺少完整确认字段，结果待核对；请勿重复提交');
  }

  return {
    completed,
    skipped,
    failed,
    requires_reload,
    audit_pending,
    ...(message !== undefined ? { message } : {}),
  };
}

export function validateTransferInputs(
  sources: ReadonlyArray<Pick<FileEntry, 'path' | 'name' | 'kind' | 'revision'>>,
  destination: string,
  writable: boolean,
  mode: TransferMode,
): string | null {
  if (!writable) {
    return '实例运行中或状态未就绪，当前不可执行粘贴操作';
  }
  if (mode !== 'copy' && mode !== 'move') {
    return '无效的传输模式';
  }
  if (!sources.length) {
    return '没有可粘贴的源文件或目录';
  }
  if (destination !== '' && !validPath(destination)) {
    return '目标目录路径无效';
  }
  for (const src of sources) {
    if (!isNonEmptyString(src.path) || !validPath(src.path)) {
      return `源路径无效：${src.path || '(空)'}`;
    }
    if (!isNonEmptyString(src.name)) {
      return `源条目缺少名称：${src.path}`;
    }
    if (!isNonEmptyString(src.kind)) {
      return `源条目缺少类型：${src.path}`;
    }
    if (!isNonEmptyString(src.revision)) {
      return `源条目缺少版本信息（revision），请刷新目录后重试：${src.path}`;
    }
    if (src.kind === 'restricted' || (mode === 'move' && src.path === 'server.properties')) {
      return `受保护项目不可执行粘贴操作：${src.path}`;
    }
    if (
      src.kind === 'directory' &&
      (destination === src.path || destination.startsWith(`${src.path}/`))
    ) {
      return `不能将目录「${src.name}」粘贴到其自身或子目录中`;
    }
    const targetPath = joinPath(destination, src.name);
    if (targetPath === 'server.properties') {
      return '根目录 server.properties 为受保护核心配置文件，不可覆盖或写入';
    }
    if (mode === 'move' && parentPath(src.path) === destination) {
      return `「${src.name}」已在目标目录中，无需移动`;
    }
  }
  return null;
}

export function buildPreflightItems(
  sources: ReadonlyArray<Pick<FileEntry, 'path' | 'revision'>>,
): TransferPreflightRequestItem[] {
  return sources.map((src) => {
    if (!isNonEmptyString(src.path) || !isNonEmptyString(src.revision)) {
      throw new TransferProtocolError(`源条目缺少必要字段 path/revision：${src.path || '(空)'}`);
    }
    return {
      path: src.path,
      expected_revision: src.revision,
    };
  });
}

export function initTransferDecisions(
  items: ReadonlyArray<TransferPreflightItem>,
): Record<string, TransferResolution> {
  const next: Record<string, TransferResolution> = Object.create(null);
  for (const item of items) {
    if (item.status === 'skip_only') {
      next[item.destination] = 'skip';
    }
  }
  return next;
}

export function applyBatchResolution(
  items: ReadonlyArray<TransferPreflightItem>,
  current: Record<string, TransferResolution>,
  resolution: TransferResolution,
  scope: 'all' | 'unresolved',
): {
  decisions: Record<string, TransferResolution>;
  appliedCount: number;
  skippedOnlyCount: number;
} {
  const next: Record<string, TransferResolution> = { ...current };
  let appliedCount = 0;
  let skippedOnlyCount = 0;

  for (const item of items) {
    if (item.status !== 'conflict' && item.status !== 'skip_only') continue;
    if (scope === 'unresolved' && next[item.destination]) continue;

    if (item.status === 'skip_only') {
      next[item.destination] = 'skip';
      if (resolution === 'overwrite') {
        skippedOnlyCount++;
      } else {
        appliedCount++;
      }
      continue;
    }

    next[item.destination] = resolution;
    appliedCount++;
  }

  return { decisions: next, appliedCount, skippedOnlyCount };
}

export function summarizeTransferPlan(
  items: ReadonlyArray<TransferPreflightItem>,
  decisions: Record<string, TransferResolution>,
): {
  createCount: number;
  mergeCount: number;
  conflictCount: number;
  skipOnlyCount: number;
  actionableTotal: number;
  resolved: number;
  unresolved: number;
  overwriteCount: number;
  skipCount: number;
  readyToCommit: boolean;
} {
  let createCount = 0;
  let mergeCount = 0;
  let conflictCount = 0;
  let skipOnlyCount = 0;
  let resolved = 0;
  let overwriteCount = 0;
  let skipCount = 0;

  for (const item of items) {
    if (item.status === 'create') {
      createCount++;
      continue;
    }
    if (item.status === 'merge') {
      mergeCount++;
      continue;
    }
    if (item.status === 'skip_only') {
      skipOnlyCount++;
      if (decisions[item.destination] === 'skip') {
        resolved++;
        skipCount++;
      }
      continue;
    }
    if (item.status === 'conflict') {
      conflictCount++;
      const choice = decisions[item.destination];
      if (choice === 'overwrite') {
        resolved++;
        overwriteCount++;
      } else if (choice === 'skip') {
        resolved++;
        skipCount++;
      }
    }
  }

  const actionableTotal = conflictCount + skipOnlyCount;
  const unresolved = actionableTotal - resolved;

  return {
    createCount,
    mergeCount,
    conflictCount,
    skipOnlyCount,
    actionableTotal,
    resolved,
    unresolved,
    overwriteCount,
    skipCount,
    readyToCommit: items.length > 0 && unresolved === 0,
  };
}

export type TransferItemTier = 'unresolved' | 'skip_only' | 'marked' | 'clean';

export function classifyTransferItemTier(
  item: TransferPreflightItem,
  decisions: Record<string, TransferResolution>,
): TransferItemTier {
  if (item.status === 'conflict') {
    return decisions[item.destination] ? 'marked' : 'unresolved';
  }
  if (item.status === 'skip_only') {
    return 'skip_only';
  }
  return 'clean';
}

export function sortTransferPreflightItems(
  items: ReadonlyArray<TransferPreflightItem>,
  decisions: Record<string, TransferResolution>,
): TransferPreflightItem[] {
  const tierWeight: Record<TransferItemTier, number> = {
    unresolved: 0,
    skip_only: 1,
    marked: 2,
    clean: 3,
  };
  return [...items].sort((a, b) => {
    const tierA = classifyTransferItemTier(a, decisions);
    const tierB = classifyTransferItemTier(b, decisions);
    if (tierA !== tierB) {
      return tierWeight[tierA] - tierWeight[tierB];
    }
    return a.destination.localeCompare(b.destination);
  });
}

export function buildCommitDecisions(
  items: ReadonlyArray<TransferPreflightItem>,
  decisions: Record<string, TransferResolution>,
): TransferDecision[] {
  const result: TransferDecision[] = [];
  for (const item of items) {
    if (item.status === 'skip_only') {
      if (decisions[item.destination] !== 'skip') {
        throw new TransferProtocolError(`仅跳过条目 ${item.destination} 决策无效`);
      }
      result.push({ destination: item.destination, resolution: 'skip' });
    } else if (item.status === 'conflict') {
      const choice = decisions[item.destination];
      if (choice !== 'skip' && choice !== 'overwrite') {
        throw new TransferProtocolError(`冲突条目 ${item.destination} 尚未选择处理方式`);
      }
      result.push({ destination: item.destination, resolution: choice });
    }
  }
  return result;
}

export function classifyTransferError(
  error: unknown,
  context: 'preflight' | 'commit',
): ClassifiedTransferError {
  if (error instanceof TransferProtocolError) {
    if (context === 'commit') {
      return { kind: 'uncertain', message: error.message };
    }
    return { kind: 'protocol', message: error.message };
  }

  if (error instanceof FileFailure) {
    if (error.status === 409 || error.status === 428) {
      return {
        kind: 'stale',
        message:
          context === 'preflight'
            ? '源文件版本已过期（409），当前剪贴板不会自动刷新；请关闭此窗口，刷新文件列表后重新复制或剪切。'
            : '文件或目录版本已变化（409），本次未执行覆盖。若目标变化可点击「重新检查对比」；若源文件版本已过期，原剪贴板不会自动刷新，请关闭窗口刷新列表后重新复制或剪切。',
      };
    }
    if (error.status === 403) {
      return { kind: 'forbidden', message: error.message };
    }
    if (error.status === 404) {
      return { kind: 'not_found', message: error.message };
    }
    if (error.status === 413) {
      return { kind: 'limit', message: error.message };
    }
    if (error.status === 400 || error.status === 422) {
      return { kind: 'invalid', message: error.message };
    }
    if (context === 'commit' && (error.status === 408 || error.status >= 500 || error.status === 0)) {
      return {
        kind: 'uncertain',
        message: '提交请求已发出但响应异常，结果待核对；请勿重复提交，请刷新目录核实。',
      };
    }
    return { kind: 'unknown', message: error.message };
  }

  if (context === 'commit') {
    return {
      kind: 'uncertain',
      message: '连接中断，提交结果尚不确定；请勿重复提交，请关闭并刷新目录核对。',
    };
  }
  return {
    kind: 'network',
    message: '网络连接中断，无法完成预检对比，请重试。',
  };
}

async function transferRequest(
  base: string,
  route: string,
  body: unknown,
  signal?: AbortSignal,
): Promise<{ status: number; data: unknown }> {
  const response = await fetch(base + route, {
    method: 'POST',
    signal,
    credentials: 'same-origin',
    cache: 'no-store',
    headers: {
      'X-MCS-Request': '1',
      'Content-Type': 'application/json',
    },
    body: JSON.stringify(body),
  });

  const data = await response.json().catch(() => null);
  if (!response.ok) {
    const customMessage =
      isPlainObject(data) && typeof data.message === 'string' ? data.message : undefined;
    throw new FileFailure(response.status, customMessage);
  }
  return { status: response.status, data };
}

export async function preflightTransfer(
  base: string,
  params: {
    mode: TransferMode;
    destination: string;
    sources: ReadonlyArray<Pick<FileEntry, 'path' | 'revision'>>;
  },
  signal?: AbortSignal,
): Promise<{ requestItems: TransferPreflightRequestItem[]; response: TransferPreflightResponse }> {
  const requestItems = buildPreflightItems(params.sources);
  const requestBody: TransferPreflightRequest = {
    mode: params.mode,
    destination: params.destination,
    items: requestItems,
  };
  const { data } = await transferRequest(base, '/transfer/preflight', requestBody, signal);
  return {
    requestItems,
    response: parsePreflightResponse(data),
  };
}

export async function executeTransfer(
  base: string,
  params: {
    mode: TransferMode;
    destination: string;
    requestItems: TransferPreflightRequestItem[];
    preflight: TransferPreflightResponse;
    decisions: Record<string, TransferResolution>;
  },
  signal?: AbortSignal,
): Promise<{ status: number; result: TransferCommitResponse }> {
  if (!isNonEmptyString(params.preflight.token)) {
    throw new TransferProtocolError('缺少预检 token，无法执行粘贴');
  }
  if (!params.requestItems.length) {
    throw new TransferProtocolError('缺少源条目列表，无法执行粘贴');
  }
  const decisionList = buildCommitDecisions(params.preflight.items, params.decisions);
  const requestBody: TransferCommitRequest = {
    mode: params.mode,
    destination: params.destination,
    items: params.requestItems,
    token: params.preflight.token,
    confirmed: true,
    decisions: decisionList,
  };
  const { status, data } = await transferRequest(base, '/transfer', requestBody, signal);
  return {
    status,
    result: parseCommitResponse(data),
  };
}

export const TEXT_COMPARE_MAX_BYTES = 1024 * 1024;

export function canTextCompareConflict(item: TransferPreflightItem): boolean {
  if (item.status !== 'conflict' || !item.target) return false;
  if (item.source.kind !== 'file' || item.target.kind !== 'file') return false;
  if (
    typeof item.source.size !== 'number' ||
    !Number.isFinite(item.source.size) ||
    item.source.size < 0 ||
    item.source.size > TEXT_COMPARE_MAX_BYTES
  ) {
    return false;
  }
  if (
    typeof item.target.size !== 'number' ||
    !Number.isFinite(item.target.size) ||
    item.target.size < 0 ||
    item.target.size > TEXT_COMPARE_MAX_BYTES
  ) {
    return false;
  }
  return true;
}

export function classifyTextCompareError(error: unknown): string {
  if (error instanceof FileFailure) {
    if (error.status === 415) {
      return '文件为二进制或非支持文本编码，无法比较内容，请退回使用上方元数据判断。';
    }
    if (error.status === 413) {
      return '文件内容超过文本比较限制（1 MiB / 50000 行 / 单行 16 KiB），请退回使用上方元数据判断。';
    }
    if (error.status === 409 || error.status === 404) {
      return '读取文本时文件版本已过期或不存在，请退回使用上方元数据判断，或重新检查对比 / 关闭后刷新目录。';
    }
    return `${error.message}（请退回使用上方元数据判断）`;
  }
  return '加载文本内容失败，请退回使用上方元数据判断。';
}

export async function fetchTransferTextPair(
  base: string,
  item: TransferPreflightItem,
  signal?: AbortSignal,
): Promise<{ targetDoc: TextDocument; sourceDoc: TextDocument }> {
  if (!canTextCompareConflict(item) || !item.target) {
    throw new TransferProtocolError('仅支持对比双方均不超过 1 MiB 的普通文件');
  }
  const [targetDoc, sourceDoc] = await Promise.all([
    filesRequest<TextDocument>(
      base,
      `/text?${new URLSearchParams({
        path: item.target.path,
        expected_revision: item.target.revision,
      })}`,
      'GET',
      undefined,
      signal,
    ),
    filesRequest<TextDocument>(
      base,
      `/text?${new URLSearchParams({
        path: item.source.path,
        expected_revision: item.source.revision,
      })}`,
      'GET',
      undefined,
      signal,
    ),
  ]);
  return { targetDoc, sourceDoc };
}
