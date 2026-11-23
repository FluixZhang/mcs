import { lifecycleKindLabels } from './lifecyclePresentation.ts';
import type { InstanceEvent } from './EventsPanel';
import { generateClientRequestId } from './additions/batchTypes.ts';

export type OperationStatus = 'running' | 'blocked' | 'finished';
export type CleanupState = 'retained' | 'pending' | 'failed';

export interface OperationIssue {
  code: string;
  payload: unknown;
}

export interface OperationResult {
  code: string;
  payload: unknown;
  item_results: unknown[];
  issues: OperationIssue[];
}

export interface OperationProgress {
  completed: number;
  total: number | null;
  unit: string;
}

export interface OperationLogRef {
  kind: string;
  id: string;
  owned: boolean;
}

export interface OperationAction {
  method: string;
  url: string;
  body_schema: unknown;
  identity: string;
}

export interface OperationCapabilities {
  delete: boolean;
  cancel_url: string | null;
  resolve_url: string | null;
  cancel_action?: OperationAction | null;
  resolve_action?: OperationAction | null;
}

export interface OperationContext {
  flow?: string | null;
  batch_id?: string | null;
  source_task_id?: string | null;
  task_id?: string | null;
  execution_task_id?: string | null;
  plan_id?: string | null;
  depends_on?: string | null;
  [key: string]: unknown;
}

export interface Operation {
  id: string;
  sequence: number;
  instance_id: string;
  kind: string;
  source_id: string;
  context?: OperationContext | null;
  status: OperationStatus;
  phase: string;
  started_at: string;
  updated_at: string;
  finished_at: string | null;
  progress: OperationProgress | null;
  result: OperationResult | null;
  blockers: OperationIssue[];
  capabilities: OperationCapabilities;
  logs: OperationLogRef[];
  cleanup: CleanupState;
}

export interface OperationPage {
  items: Operation[];
  next_before: number | null;
}

export interface ActivitySummary {
  running: number;
  blocked: number;
  cleanup_pending: number;
}

export interface OperationDetail {
  operation: Operation;
  events: InstanceEvent[];
  events_truncated: boolean;
}

export class OperationApiError extends Error {
  status?: number;
  code?: string;

  constructor(message: string, status?: number, code?: string) {
    super(message);
    this.status = status;
    this.code = code;
  }
}
const KIND_LABELS: Record<string, string> = {
  ...lifecycleKindLabels,
  patch_apply: '整合包 Patch',
  backup_create: '创建备份',
  backup_restore: '回滚存档',
  backup_delete: '删除备份',
  run: '实例运行',
  install: '实例安装',
  register: '实例注册',
  instance_register: '实例注册',
  bridge_install: '安装 Bridge',
  bridge_replace: '更换 Bridge',
  bridge_uninstall: '卸载 Bridge',
  mod_sync: '同步模组信息',
  mod_diagnose: '分析模组依赖',
  mod_batch: '添加模组',
  mod_install_batch: '添加模组',
  mod_install: '安装模组',
  mod_upgrade: '升级模组',
  mod_enable: '启用模组',
  mod_disable: '停用模组',
  mod_delete: '删除模组',
  mod_disable_clients: '停用客户端模组',
  mod_impact_disable: '联动停用模组',
  mod_impact_delete: '联动删除模组',
  mod_metadata_clear: '清理模组缓存',
  mod_scan: '模组扫描',
  mod_refresh: '模组刷新',
  community_prepare: '社区模组检查',
  community_batch: '添加社区模组',
  upload_inspect: '上传模组检验',
  mod_local_install: '安装本地模组',
  recovery_accept: '确认恢复状态',
  // 文件管理操作
  file_edit: '编辑文件',
  file_create: '新建文件或目录',
  file_upload: '上传文件',
  file_delete: '删除文件或目录',
  file_move: '移动或重命名',
  file_copy: '复制文件',
  file_cut: '剪切移动',
  file_copy_batch: '批量复制文件',
  file_move_batch: '批量剪切移动',
  file_transfer: '文件传输',
  // 系统与配置文件操作
  jvm_config: 'JVM 配置更新',
  jvm_import: 'JVM 配置导入',
  properties_update: '配置文件更新',
  properties_raw: '原始配置编辑',
  java_runtime: 'Java 运行时配置',
};

export function operationKindLabel(kind: string): string {
  return KIND_LABELS[kind] ?? kind;
}

const PHASE_LABELS: Record<string, string> = {
  uploading: '上传文件',
  extracting: '解压文件',
  analyzing: '分析冲突',
  awaiting_confirmation: '待确认',
  copying: '复制文件',
  reanalyzing: '依赖分析',
  cleaning: '清理工作区',
  archiving: '处理归档中',
  resuming: '恢复自动保存',
  notified: '已发送公告',
  countdown: '倒计时中',
  queued: '排队中',
  running: '执行中',
  preparing: '准备文件中',
  review: '待确认升级',
  executing: '执行中',
  starting: '启动中',
  stopping: '停止中',
  stopped: '已停止',
  crashed: '异常崩溃',
  interrupted: '已中断',
  spawn_failed: '启动失败',
  killed: '已强制终止',
  finished: '已结束',
  succeeded: '已完成',
  committed: '已完成',
  failed: '失败',
  cancelled: '已取消',
  blocked: '等待处理',
  awaiting_files: '待补齐文件',
  selection_ready: '待选择前置模组',
  final_review: '待确认安装',
  plan_ready: '待确认安装',
  acquiring: '下载文件中',
  inspecting: '校验中',
  resolving_metadata: '解析依赖中',
  hashing: '核对文件',
  syncing: '同步信息',
  diagnosing: '依赖分析中',
  publishing: '写入配置中',
  saving: '保存中',
  finalizing: '收尾中',
  submitted: '已提交安装',
  completed: '已完成安装',
  expired: '已过期',
  stale: '已失效',
  unavailable: '暂不可用',
  receiving_upload: '接收上传中',
  releasing_staging: '清理临时文件中',
  waiting_mod_scan: '等待扫描完成',
  draining_mod_scan: '等待扫描结束',
  verifying_inventory: '核对本地清单中',
  staging_candidates: '准备文件中',
  staging: '准备文件中',
  downloading: '下载中',
  installing: '安装中',
  resolving_dependencies: '检查依赖中',
  validating_selection: '检查所选模组中',
  plan_unavailable: '安装计划已失效',
  publication_state_unknown: '安装状态待核实',
  local_state_unavailable: '安装状态待核实',
  cancelling: '正在取消',
  recovering: '恢复状态中',
  recovery_required: '需先恢复状态',
  batch_state_unavailable: '安装状态待核实',
  started: '开始处理',
  preflight: '预检中',
  transferring: '传输中',
  validating: '校验中',
  outcome_unknown: '结果待核实',
};

export function operationProgressUnit(unit: string): string {
  return unit === 'files' ? '个文件' : unit === 'steps' ? '步' : unit;
}

export function operationPhaseLabel(phase: string): string {
  const key = (phase || '').trim().toLowerCase();
  return PHASE_LABELS[key] ?? (phase || '未知阶段');
}

const RESULT_CODE_LABELS: Record<string, string> = {
  succeeded: '执行成功',
  committed: '已完成',
  stopped: '正常停止',
  crashed: '异常退出',
  interrupted: '执行中断',
  spawn_failed: '启动失败',
  killed: '已终止',
  failed: '执行失败',
  partial_failure: '部分失败',
  batch_incomplete: '批量部分失败',
  cancelled: '已取消',
  partial: '部分完成',
  committed_unknown: '已提交待核实',
  outcome_unknown: '结果待核实',
  durability_unknown: '持久化状态待核实',
  http_error: '请求失败',
  audit_pending: '审计待同步',
  already_satisfied: '已满足无需更改',
  expired: '已过期',
  stale: '已失效',
  unavailable: '不可用',
};

export function operationResultLabel(code: string, kind?: string): string {
  const key = (code || '').trim().toLowerCase();
  if (kind === 'mod_upgrade') {
    if (key === 'succeeded') return '升级完成';
    if (key === 'failed') return '升级失败';
    if (key === 'interrupted') return '升级中断';
  }
  if (kind === 'mod_install_batch' || kind === 'mod_local_install') {
    if (key === 'succeeded') return '安装成功';
    if (key === 'failed') return '安装失败';
    if (key === 'interrupted') return '安装中断';
  }
  return RESULT_CODE_LABELS[key] ?? (code || '未知结果');
}

export function operationStatusMeta(status: OperationStatus): {
  label: string;
  badgeClass: string;
  dotClass: string;
  pulse: boolean;
} {
  switch (status) {
    case 'running':
      return {
        label: '进行中',
        badgeClass: 'border-[#2b5924] bg-[#183014] text-[#8fdf76]',
        dotClass: 'bg-[#55ff55]',
        pulse: true,
      };
    case 'blocked':
      return {
        label: '待处理',
        badgeClass: 'border-[#7a5a1a] bg-[#2e2410] text-[#e5c158]',
        dotClass: 'bg-[#e5c158]',
        pulse: true,
      };
    case 'finished':
    default:
      return {
        label: '已结束',
        badgeClass: 'border-[#3b4238] bg-[#151813] text-[#a4ad9f]',
        dotClass: 'bg-[#707a6b]',
        pulse: false,
      };
  }
}

export function operationOutcomeTone(op: Pick<Operation, 'status' | 'result' | 'phase'>): 'active' | 'blocked' | 'success' | 'warning' | 'danger' | 'neutral' {
  if (op.status === 'running') return 'active';
  if (op.status === 'blocked') return 'blocked';
  const code = (op.result?.code || op.phase || '').toLowerCase();
  if (['crashed', 'failed', 'partial_failure', 'spawn_failed', 'killed', 'error', 'http_error'].includes(code)) return 'danger';
  if (['interrupted', 'cancelled', 'expired', 'stale', 'partial', 'batch_incomplete', 'unavailable', 'outcome_unknown', 'durability_unknown'].includes(code)) return 'warning';
  if (['succeeded', 'committed', 'stopped', 'already_satisfied'].includes(code)) return 'success';
  return 'neutral';
}

export function cleanupLabel(cleanup: CleanupState): {
  label: string;
  toneClass: string;
} {
  switch (cleanup) {
    case 'pending':
      return {
        label: '待清理资源',
        toneClass: 'border-[#7a5a1a] bg-[#2e2410] text-[#e5c158]',
      };
    case 'failed':
      return {
        label: '清理失败（可重试删除）',
        toneClass: 'border-[#684333] bg-[#2b211a] text-[#ff8888]',
      };
    case 'retained':
    default:
      return {
        label: '已保留',
        toneClass: 'border-[#2b3327] bg-[#151813] text-[#8e9988]',
      };
  }
}

/**
 * Current timestamps are zero-padded decimal epoch-ms strings (e.g. "00000001793922824003").
 * Reliable legacy run timestamps are retained verbatim (including historical date strings).
 */
export function formatOperationTimestamp(raw: string | null | undefined): string {
  if (!raw || !raw.trim()) return '—';
  const trimmed = raw.trim();
  if (/^\d+$/.test(trimmed)) {
    const ms = Number(trimmed);
    if (Number.isFinite(ms) && ms > 0) {
      const date = new Date(ms);
      if (!Number.isNaN(date.getTime())) {
        return date.toLocaleString();
      }
    }
    return trimmed;
  }
  const parsed = Date.parse(trimmed);
  if (!Number.isNaN(parsed)) {
    return new Date(parsed).toLocaleString();
  }
  return trimmed;
}

/**
 * Capabilities are authoritative. Clients must never synthesize action URLs,
 * and may only invoke explicit same-origin `/api/...` paths provided by the backend.
 */
export function isSafeInternalApiUrl(url: string | null | undefined): url is string {
  if (typeof url !== 'string') return false;
  const trimmed = url.trim();
  if (!trimmed.startsWith('/api/')) return false;
  if (trimmed.startsWith('//') || trimmed.includes('..') || /[\r\n]/.test(trimmed)) return false;
  return true;
}

/**
 * Merges a freshly polled head page into the existing paginated list.
 * - `resetTail = true` replaces the entire list (instance/filter switch or manual refresh).
 * - `resetTail = false` updates/prepends the head window while preserving strictly older
 *   cursor-loaded rows (`sequence < minHeadSeq`), ensuring newly inserted operations at the
 *   top or deletions within the head window never lose consistency.
 */
export function mergeOperationsHead(
  existing: Operation[],
  head: Operation[],
  resetTail: boolean,
): Operation[] {
  const dedupeHead: Operation[] = [];
  const headIds = new Set<string>();
  for (const op of head) {
    if (!headIds.has(op.id)) {
      headIds.add(op.id);
      dedupeHead.push(op);
    }
  }
  dedupeHead.sort((a, b) => b.sequence - a.sequence);

  if (resetTail || existing.length === 0) return dedupeHead;
  if (dedupeHead.length === 0) return [];

  let minHeadSeq = dedupeHead[0].sequence;
  for (const op of dedupeHead) {
    if (op.sequence < minHeadSeq) minHeadSeq = op.sequence;
  }

  const tail = existing.filter((op) => !headIds.has(op.id) && op.sequence < minHeadSeq);
  return [...dedupeHead, ...tail].sort((a, b) => b.sequence - a.sequence);
}

/** Filters recent operations for non-run active/blocked summary previews. Counts must still come from `/api/operations/activity`. */
export function nonRunActiveOperations(items: Operation[]): Operation[] {
  return items.filter((op) => op.kind !== 'run' && op.status !== 'finished');
}

function summaryPriority(op: Operation): number {
  if (op.status === 'blocked') return 0;
  if (op.status === 'running') return 1;
  if (op.cleanup === 'failed') return 2;
  return 3;
}

/**
 * Selects & prioritizes non-run operations requiring attention on HomePanel:
 * `blocked` > `running` > `cleanup === 'failed'`, deduplicated by `id` and
 * ordered newest `sequence` first within each priority tier.
 */
export function prioritizeNonRunSummaries(items: Operation[], limit = 4): Operation[] {
  const byId = new Map<string, Operation>();
  for (const op of items) {
    if (op.kind === 'run') continue;
    const relevant =
      op.status === 'blocked' ||
      op.status === 'running' ||
      (op.status === 'finished' && op.cleanup === 'failed');
    if (!relevant) continue;
    const prev = byId.get(op.id);
    if (!prev || op.sequence > prev.sequence || op.updated_at > prev.updated_at) {
      byId.set(op.id, op);
    }
  }
  return Array.from(byId.values())
    .sort((a, b) => {
      const pDiff = summaryPriority(a) - summaryPriority(b);
      if (pDiff !== 0) return pDiff;
      return b.sequence - a.sequence;
    })
    .slice(0, Math.max(0, limit));
}

const ISSUE_CODE_LABELS: Record<string, string> = {
  patch_confirmation_required: '等待确认 Patch 文件清单',
  local_state_unavailable: '暂时无法读取安装状态',
  plan_unavailable: '安装计划已失效',
  selection_required: '待选择前置模组',
  missing_files: '需人工补齐文件',
  confirmation_required: '待确认安装',
  plan_blocked: '安装前还有问题需要处理',
  publication_recovery_required: '请核对中断后的安装状态',
  upgrade_review: '请在模组管理中确认升级计划',
  upgrade_recovery: '请在模组管理中核对升级结果',
  publication_state_unknown: '安装状态待核实',
  verify_state: '请核实实例实际状态',
  batch_state_unavailable: '暂时无法读取安装状态',
  distribution_restricted: '供方限制自动分发',
  download_unavailable: '供方未提供直接下载地址',
  hash_mismatch: '文件摘要校验不符',
  unsafe_origin: '非受信任下载来源',
  artifact_invalid: '模组文件无效',
  post_refresh_failed: '后续依赖刷新异常',
  refresh_failed: '后续依赖分析未完成',
  partial_publication: '部分文件已写入实例',
  already_satisfied: '依赖已满足',
  recovery_required: '实例需先完成恢复',
  missing_file: '缺少必需文件',
  dependency_missing: '缺少必需依赖',
  dependency_conflict: '依赖版本冲突',
  incompatible_loader: '加载器不兼容',
  incompatible_mc_version: 'Minecraft 版本不兼容',
  partial_failure: '部分条目执行失败',
  cleanup_failed: '关联资源清理失败',
  cancelled: '操作已取消',
  interrupted: '操作已中断',
  expired: '安装计划已过期',
  stale: '前置状态已失效',
  // 文件操作与短操作异常
  invalid_request: '请求格式或参数无效',
  path_read_only: '路径只读或无写权限',
  resource_not_found: '文件或资源未找到',
  transfer_timeout: '文件传输超时',
  state_or_revision_conflict: '状态或版本冲突',
  size_limit_exceeded: '文件大小超出限制',
  validation_failed: '参数或路径校验失败',
  revision_required: '缺少版本号 (revision)',
  capacity_exhausted: '存储空间或配额不足',
  durability_unknown: '写入持久化状态待核实',
  verify_executor_state: '请核实操作状态',
  request_rejected: '请求被拒绝',
  audit_pending: '审计记录待写入',
  event_write_failed: '事件记录写入失败',
  batch_incomplete: '批量操作部分失败',
};

export function issueCodeLabel(code: string): string {
  const key = (code || '').trim().toLowerCase();
  return ISSUE_CODE_LABELS[key] ?? ISSUE_CODE_LABELS[code] ?? '未分类提示';
}

const ITEM_ACTION_LABELS: Record<string, string> = {
  install: '安装',
  download: '下载',
  official_download: '官方下载',
  manual_upload: '手动上传',
  upload_exact: '手动上传',
  modrinth_exact: 'Modrinth 精确同步',
  enable: '启用',
  disable: '停用',
  delete: '删除',
  remove: '移除',
  verify: '校验',
  hash: '计算摘要',
  scan: '扫描',
  refresh: '刷新',
  sync: '同步',
  diagnose: '诊断',
  skip: '跳过',
  // 文件管理操作动作
  edit: '编辑',
  create: '新建',
  upload: '上传',
  move: '移动',
  copy: '复制',
  cut: '剪切',
  transfer: '传输',
  overwrite: '覆盖',
};

const ITEM_STATUS_LABELS: Record<string, { label: string; tone: 'success' | 'warning' | 'danger' | 'neutral' }> = {
  succeeded: { label: '成功', tone: 'success' },
  success: { label: '成功', tone: 'success' },
  ok: { label: '成功', tone: 'success' },
  completed: { label: '已完成', tone: 'success' },
  committed: { label: '已完成', tone: 'success' },
  directory: { label: '目录已完成', tone: 'success' },
  installed: { label: '已安装', tone: 'success' },
  verified: { label: '校验通过', tone: 'success' },
  changed: { label: '已变更', tone: 'success' },
  enabled: { label: '已启用', tone: 'success' },
  disabled: { label: '已停用', tone: 'neutral' },
  deleted: { label: '已删除', tone: 'neutral' },
  skipped: { label: '已跳过', tone: 'neutral' },
  retained: { label: '已保留', tone: 'neutral' },
  not_attempted: { label: '未尝试', tone: 'neutral' },
  already_satisfied: { label: '已满足', tone: 'neutral' },
  acquiring: { label: '下载中', tone: 'neutral' },
  awaiting_file: { label: '待补文件', tone: 'warning' },
  pending: { label: '待处理', tone: 'warning' },
  partial: { label: '部分完成', tone: 'warning' },
  cancelled: { label: '已取消', tone: 'warning' },
  committed_unknown: { label: '结果待核实', tone: 'warning' },
  outcome_unknown: { label: '结果待核实', tone: 'warning' },
  conflict: { label: '存在冲突', tone: 'warning' },
  skip_only: { label: '仅可跳过', tone: 'warning' },
  failed: { label: '失败', tone: 'danger' },
  error: { label: '失败', tone: 'danger' },
  invalid: { label: '文件无效', tone: 'danger' },
  rejected: { label: '已拒绝', tone: 'danger' },
  hash_mismatch: { label: '摘要不符', tone: 'danger' },
};

export interface NormalizedItemResult {
  file: string | null;
  source?: string | null;
  destination?: string | null;
  kind?: string | null;
  action: string | null;
  actionLabel: string | null;
  status: string | null;
  statusLabel: string;
  statusTone: 'success' | 'warning' | 'danger' | 'neutral';
  error: string | null;
  raw: unknown;
}

function pickStringField(obj: Record<string, unknown>, keys: string[]): string | null {
  for (const key of keys) {
    const val = obj[key];
    if (typeof val === 'string' && val.trim()) return val.trim();
  }
  return null;
}

export function normalizeItemResult(raw: unknown): NormalizedItemResult {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    const rawTrimmed = typeof raw === 'string' ? raw.trim().toLowerCase() : '';
    const mapped = rawTrimmed ? ITEM_STATUS_LABELS[rawTrimmed] : undefined;
    return {
      file: null,
      source: null,
      destination: null,
      kind: null,
      action: null,
      actionLabel: null,
      status: typeof raw === 'string' && raw.trim() ? raw.trim() : null,
      statusLabel: mapped ? mapped.label : typeof raw === 'string' && raw.trim() ? raw.trim() : '已记录',
      statusTone: mapped ? mapped.tone : 'neutral',
      error: null,
      raw,
    };
  }
  const obj = raw as Record<string, unknown>;
  const source = pickStringField(obj, ['source', 'source_path', 'src', 'from']);
  const destination = pickStringField(obj, ['destination', 'destination_path', 'dest', 'target_path', 'to']);
  const kind = pickStringField(obj, ['kind', 'type']);
  const explicitFile = pickStringField(obj, ['file', 'filename', 'file_name', 'target', 'path', 'name', 'mod_id', 'id']);
  const file = explicitFile ?? source ?? destination ?? null;
  const rawAction = pickStringField(obj, ['action', 'operation', 'method', 'acquired_via', 'step']);
  const action = rawAction ?? (obj.changed === true ? 'write_instance' : null);
  const actionKey = action ? action.toLowerCase() : null;
  const actionLabel = actionKey
    ? (actionKey === 'write_instance' ? '写入实例' : (ITEM_ACTION_LABELS[actionKey] ?? action))
    : null;

  let status = pickStringField(obj, ['status', 'outcome', 'state', 'result']);
  if (!status && typeof obj.ok === 'boolean') status = obj.ok ? 'succeeded' : 'failed';
  if (!status && typeof obj.success === 'boolean') status = obj.success ? 'succeeded' : 'failed';
  if (!status && obj.changed === true) status = 'changed';
  if (!status && obj.skipped === true) status = 'skipped';
  const statusKey = status ? status.toLowerCase() : '';
  const mappedStatus = statusKey ? ITEM_STATUS_LABELS[statusKey] : undefined;
  const error = pickStringField(obj, ['error', 'message', 'reason', 'detail']);

  const statusTone = mappedStatus
    ? mappedStatus.tone
    : error
      ? 'danger'
      : 'neutral';
  const statusLabel = mappedStatus
    ? mappedStatus.label
    : status
      ? status
      : error
        ? '异常'
        : '已记录';

  return {
    file,
    source,
    destination,
    kind,
    action,
    actionLabel,
    status,
    statusLabel,
    statusTone,
    error,
    raw,
  };
}

export function isStructuredFileItem(item: NormalizedItemResult): boolean {
  return Boolean(item.file || item.source || item.destination || item.action || item.status || item.error);
}

export interface OperationFileSummary {
  primaryPath: string | null;
  destination: string | null;
  action: string | null;
  actionLabel: string | null;
  files: string[];
  items: NormalizedItemResult[];
  totalCount: number;
  isFileOperation: boolean;
  truncated: boolean;
  itemLimit: number;
  bytes: number | null;
  reason: string | null;
  message: string | null;
}

/**
 * Extracts and unifies file management information from an operation:
 * - Reads `result.payload.summary`: action/path/destination/item_count/bytes/label/message/reason
 * - Reads batch `result.item_results`: [{ source, destination, kind?, status }]
 * - Honors `summary.item_result_count`, `summary.items_truncated`, and `summary.item_result_limit` (cap 64)
 * - Supports single edit/upload/create/delete/move and batch copy/cut/move operations
 */
export function extractOperationFiles(op: Operation): OperationFileSummary {
  const isFileKind = op.kind.startsWith('file_') || ['mod_local_install', 'upload_inspect'].includes(op.kind);
  const filesSet = new Set<string>();
  const addFile = (f: unknown) => {
    if (typeof f === 'string' && f.trim()) {
      filesSet.add(f.trim());
    }
  };

  const payload = op.result?.payload && typeof op.result.payload === 'object' && !Array.isArray(op.result.payload)
    ? (op.result.payload as Record<string, unknown>)
    : null;

  const summary = payload?.summary && typeof payload.summary === 'object' && !Array.isArray(payload.summary)
    ? (payload.summary as Record<string, unknown>)
    : null;

  const context = op.context && typeof op.context === 'object' ? op.context : null;

  // Extract primary paths & destination
  const primaryPath = (typeof summary?.path === 'string' && summary.path.trim()) ||
    (typeof payload?.path === 'string' && payload.path.trim()) ||
    (typeof payload?.file === 'string' && payload.file.trim()) ||
    (typeof payload?.filename === 'string' && payload.filename.trim()) ||
    (typeof payload?.file_name === 'string' && payload.file_name.trim()) ||
    (typeof context?.path === 'string' && context.path.trim()) ||
    (typeof context?.file_name === 'string' && context.file_name.trim()) ||
    null;

  if (primaryPath) addFile(primaryPath);

  const destination = (typeof summary?.destination === 'string' && summary.destination.trim()) ||
    (typeof payload?.destination === 'string' && payload.destination.trim()) ||
    (typeof context?.destination === 'string' && context.destination.trim()) ||
    null;

  // Extract action & actionLabel
  const rawAction = (typeof summary?.action === 'string' && summary.action.trim()) ||
    (typeof payload?.action === 'string' && payload.action.trim()) ||
    null;

  const explicitLabel = (typeof summary?.label === 'string' && summary.label.trim()) || null;

  let actionLabel = explicitLabel;
  if (!actionLabel && rawAction) {
    actionLabel = ITEM_ACTION_LABELS[rawAction.toLowerCase()] ?? rawAction;
  }
  if (!actionLabel) {
    if (op.kind === 'file_edit') actionLabel = '编辑文件';
    else if (op.kind === 'file_create') actionLabel = '新建文件/目录';
    else if (op.kind === 'file_upload') actionLabel = '上传文件';
    else if (op.kind === 'file_delete') actionLabel = '删除文件';
    else if (op.kind === 'file_move') actionLabel = '移动/重命名';
    else if (op.kind === 'file_copy') actionLabel = '复制文件';
    else if (op.kind === 'file_cut') actionLabel = '剪切移动';
    else if (op.kind === 'file_copy_batch') actionLabel = '批量复制';
    else if (op.kind === 'file_move_batch') actionLabel = '批量剪切移动';
  }

  // Check array fields in summary & payload
  const arraySources = [
    summary?.files,
    summary?.file_names,
    payload?.files,
    payload?.file_names,
    payload?.changed_files,
    payload?.planned_files,
    payload?.cascade_files,
    payload?.failed_files,
    payload?.retained_files,
    payload?.removed_files,
    context?.files,
  ];

  for (const arr of arraySources) {
    if (Array.isArray(arr)) {
      for (const item of arr) {
        addFile(item);
      }
    }
  }

  // Parse item_results
  const rawItems = op.result?.item_results ?? [];
  const normalizedItems: NormalizedItemResult[] = [];
  for (const raw of rawItems) {
    const norm = normalizeItemResult(raw);
    normalizedItems.push(norm);
    if (norm.source) addFile(norm.source);
    if (norm.file) addFile(norm.file);
  }

  const files = Array.from(filesSet);
  const reportedTotal = typeof summary?.item_count === 'number'
    ? summary.item_count
    : typeof summary?.item_result_count === 'number'
      ? summary.item_result_count
      : typeof payload?.total === 'number'
        ? payload.total
        : null;

  const totalCount = Math.max(files.length, normalizedItems.length, reportedTotal ?? 0);
  const itemsTruncated = summary?.items_truncated === true || (Boolean(reportedTotal) && reportedTotal! > files.length);
  const itemLimit = typeof summary?.item_result_limit === 'number' ? summary.item_result_limit : 64;
  const bytes = typeof summary?.bytes === 'number' ? summary.bytes : (typeof payload?.bytes === 'number' ? payload.bytes : null);
  const reason = (typeof summary?.reason === 'string' && summary.reason.trim()) || null;
  const message = (typeof summary?.message === 'string' && summary.message.trim()) || null;

  return {
    primaryPath,
    destination,
    action: rawAction,
    actionLabel,
    files,
    items: normalizedItems,
    totalCount,
    isFileOperation: isFileKind || files.length > 0 || destination !== null,
    truncated: itemsTruncated,
    itemLimit,
    bytes,
    reason,
    message,
  };
}

async function readApiJson<T>(url: string, init?: RequestInit): Promise<T> {
  const response = await fetch(url, {
    credentials: 'include',
    ...init,
    headers: {
      Accept: 'application/json',
      ...(init?.headers ?? {}),
    },
  });
  if (response.status === 204) return undefined as T;
  const body = await response.json().catch(() => null);
  if (!response.ok) {
    const message =
      body && typeof body === 'object' && typeof (body as { message?: unknown }).message === 'string'
        ? (body as { message: string }).message
        : `HTTP ${response.status}`;
    const errorCode =
      body && typeof body === 'object' && typeof (body as { error?: unknown }).error === 'string'
        ? (body as { error: string }).error
        : undefined;
    throw new OperationApiError(message, response.status, errorCode);
  }
  return body as T;
}

export async function fetchOperationActivity(
  instanceId?: string,
  signal?: AbortSignal,
): Promise<ActivitySummary> {
  const query = instanceId ? `?instance_id=${encodeURIComponent(instanceId)}` : '';
  const data = await readApiJson<Partial<ActivitySummary>>(`/api/operations/activity${query}`, { signal });
  return {
    running: typeof data?.running === 'number' && Number.isFinite(data.running) ? data.running : 0,
    blocked: typeof data?.blocked === 'number' && Number.isFinite(data.blocked) ? data.blocked : 0,
    cleanup_pending:
      typeof data?.cleanup_pending === 'number' && Number.isFinite(data.cleanup_pending)
        ? data.cleanup_pending
        : 0,
  };
}

export async function fetchInstanceOperations(
  instanceId: string,
  options?: { status?: OperationStatus; before?: number; limit?: number },
  signal?: AbortSignal,
): Promise<OperationPage> {
  const params = new URLSearchParams();
  if (options?.status) params.set('status', options.status);
  if (typeof options?.before === 'number' && options.before > 0) params.set('before', String(options.before));
  if (typeof options?.limit === 'number' && options.limit > 0) params.set('limit', String(options.limit));
  const qs = params.toString();
  const data = await readApiJson<OperationPage>(
    `/api/instances/${encodeURIComponent(instanceId)}/operations${qs ? `?${qs}` : ''}`,
    { signal },
  );
  return {
    items: Array.isArray(data?.items) ? data.items : [],
    next_before: typeof data?.next_before === 'number' ? data.next_before : null,
  };
}

export async function fetchOperationDetail(
  instanceId: string,
  operationId: string,
  signal?: AbortSignal,
): Promise<OperationDetail> {
  return readApiJson<OperationDetail>(
    `/api/instances/${encodeURIComponent(instanceId)}/operations/${encodeURIComponent(operationId)}`,
    { signal },
  );
}

export async function deleteInstanceOperation(
  instanceId: string,
  operationId: string,
): Promise<void> {
  await readApiJson<void>(
    `/api/instances/${encodeURIComponent(instanceId)}/operations/${encodeURIComponent(operationId)}`,
    {
      method: 'DELETE',
      headers: {
        Origin: window.location.origin,
        'X-MCS-Request': '1',
      },
    },
  );
}

/**
 * Authoritative action resolution. Never fabricates URLs when capabilities leave
 * `cancel_action`/`cancel_url` or `resolve_action`/`resolve_url` null.
 * Validates same-origin `/api/...` paths strictly.
 */
export function sameOriginApiUrl(url: string | null | undefined): string | null {
  if (!isSafeInternalApiUrl(url)) return null;
  const trimmed = url.trim();
  if (typeof window !== 'undefined' && window.location?.origin) {
    try {
      const resolved = new URL(trimmed, window.location.origin);
      if (resolved.origin !== window.location.origin) return null;
      if (!resolved.pathname.startsWith('/api/')) return null;
      return `${resolved.pathname}${resolved.search}`;
    } catch {
      return null;
    }
  }
  return trimmed;
}

export function resolveEffectiveCancelAction(capabilities: OperationCapabilities): OperationAction | null {
  const candidate = capabilities.cancel_action;
  if (candidate && sameOriginApiUrl(candidate.url) && candidate.method.trim().toUpperCase() === 'POST') {
    return {
      method: 'POST',
      url: sameOriginApiUrl(candidate.url)!,
      body_schema: candidate.body_schema ?? null,
      identity: candidate.identity || '',
    };
  }
  const aliasUrl = sameOriginApiUrl(capabilities.cancel_url);
  if (aliasUrl) {
    return {
      method: 'POST',
      url: aliasUrl,
      body_schema: null,
      identity: '',
    };
  }
  return null;
}

export function resolveEffectiveResolveAction(capabilities: OperationCapabilities): OperationAction | null {
  const candidate = capabilities.resolve_action;
  if (candidate && sameOriginApiUrl(candidate.url) && candidate.method.trim().toUpperCase() === 'GET') {
    return {
      method: 'GET',
      url: sameOriginApiUrl(candidate.url)!,
      body_schema: candidate.body_schema ?? null,
      identity: candidate.identity || '',
    };
  }
  const aliasUrl = sameOriginApiUrl(capabilities.resolve_url);
  if (aliasUrl) {
    return {
      method: 'GET',
      url: aliasUrl,
      body_schema: null,
      identity: '',
    };
  }
  return null;
}

export type ResolveTarget =
  | { kind: 'batch'; batchId: string; url: string }
  | { kind: 'task'; taskId: string; url: string }
  | { kind: 'recovery'; url: string }
  | { kind: 'unsupported'; url: string };

export function classifyResolveTarget(
  capabilities: OperationCapabilities,
  context?: OperationContext | null,
): ResolveTarget | null {
  const action = resolveEffectiveResolveAction(capabilities);
  if (!action) return null;

  const batchMatch = action.url.match(/^\/api\/instances\/[^/]+\/mods\/additions\/batches\/([^/?#]+)$/);
  if (batchMatch) {
    let decoded = batchMatch[1];
    try {
      decoded = decodeURIComponent(batchMatch[1]);
    } catch {
      // keep raw
    }
    const batchId = (typeof context?.batch_id === 'string' && context.batch_id.trim()) || decoded;
    if (!batchId) return { kind: 'unsupported', url: action.url };
    return { kind: 'batch', batchId, url: action.url };
  }

  const taskMatch = action.url.match(/^\/api\/instances\/[^/]+\/mods\/additions\/tasks\/([^/?#]+)$/);
  if (taskMatch) {
    let decoded = taskMatch[1];
    try {
      decoded = decodeURIComponent(taskMatch[1]);
    } catch {
      // keep raw
    }
    const taskId = decoded.trim();
    if (!taskId) return { kind: 'unsupported', url: action.url };
    return { kind: 'task', taskId, url: action.url };
  }

  if (/^\/api\/instances\/[^/]+\/mods\/additions\/recovery$/.test(action.url)) {
    return { kind: 'recovery', url: action.url };
  }

  return { kind: 'unsupported', url: action.url };
}

export function resolveResumeButtonLabel(
  operation: Pick<Operation, 'status' | 'phase'>,
  target: ResolveTarget | null,
): string | null {
  if (operation.status === 'finished' || !target || target.kind === 'unsupported') return null;
  if (target.kind === 'recovery') return '检查安装状态';
  if (target.kind === 'task') {
    if (operation.status === 'blocked') {
      if (operation.phase === 'final_review') return '确认安装';
      return '继续安装';
    }
    return '查看进度';
  }
  if (operation.status === 'blocked') {
    if (operation.phase === 'awaiting_files') return '补齐文件';
    if (operation.phase === 'selection_ready') return '选择前置模组';
    if (operation.phase === 'final_review') return '确认安装';
    return '继续安装';
  }
  return '查看进度';
}

export function requiresClientRequestId(bodySchema: unknown): boolean {
  if (!bodySchema || typeof bodySchema !== 'object' || Array.isArray(bodySchema)) return false;
  const schema = bodySchema as { required?: unknown; properties?: unknown };
  if (Array.isArray(schema.required) && schema.required.includes('client_request_id')) return true;
  if (schema.properties && typeof schema.properties === 'object' && 'client_request_id' in schema.properties) {
    return true;
  }
  return false;
}

export interface BuiltCancelRequest {
  method: 'POST';
  url: string;
  body: { client_request_id: string } | undefined;
}

export function buildCancelRequest(
  action: OperationAction,
  nonceGenerator: () => string = () => generateClientRequestId('opcancel'),
): BuiltCancelRequest {
  const safeUrl = sameOriginApiUrl(action.url);
  if (!safeUrl || action.method.trim().toUpperCase() !== 'POST') {
    throw new OperationApiError('不可用的取消能力端点', 400, 'invalid_capability');
  }
  if (requiresClientRequestId(action.body_schema)) {
    return {
      method: 'POST',
      url: safeUrl,
      body: { client_request_id: nonceGenerator() },
    };
  }
  return {
    method: 'POST',
    url: safeUrl,
    body: undefined,
  };
}

export async function executeOperationCancel(action: OperationAction): Promise<unknown> {
  const req = buildCancelRequest(action);
  const headers: Record<string, string> = {
    Origin: window.location.origin,
    'X-MCS-Request': '1',
  };
  if (req.body !== undefined) {
    headers['Content-Type'] = 'application/json';
  }
  return readApiJson<unknown>(req.url, {
    method: req.method,
    headers,
    body: req.body !== undefined ? JSON.stringify(req.body) : undefined,
  });
}

// --- Publication Recovery Models (`GET .../mods/additions/recovery`, `POST .../recovery/confirm`) ---

export interface RecoveryJournal {
  operation_id?: string;
  started_ms?: number;
  finished_ms?: number | null;
  in_progress?: boolean;
  planned_files?: string[];
  changed_files?: string[];
  failed_files?: string[];
  refresh_error?: string | null;
}

export interface PhysicalFileStatus {
  file_name: string;
  sha512?: string | null;
  is_planned: boolean;
  is_changed_by_journal: boolean;
}

export interface RecoveryRiskView {
  code: string;
  message: string;
}

export interface RecoveryStatus {
  has_pending: boolean;
  journal: RecoveryJournal | null;
  physical_files: PhysicalFileStatus[];
  unknown_files: string[];
  risks: RecoveryRiskView[];
  can_accept: boolean;
  can_rollback: boolean;
  confirm_token?: string | null;
  expires_at_ms?: number | null;
}

export interface RecoveryConfirmRequest {
  action: 'accept' | 'rollback';
  confirm_token: string;
  expires_at_ms: number;
}

export interface RecoveryConfirmResponse {
  action_taken: string;
  cleared_journal: boolean;
  retained_files: string[];
  removed_files: string[];
}

export async function fetchAdditionRecovery(url: string, signal?: AbortSignal): Promise<RecoveryStatus> {
  const safeUrl = sameOriginApiUrl(url);
  if (!safeUrl || !/^\/api\/instances\/[^/]+\/mods\/additions\/recovery$/.test(safeUrl)) {
    throw new OperationApiError('恢复状态接口地址无效', 400, 'invalid_capability');
  }
  return readApiJson<RecoveryStatus>(safeUrl, { signal });
}

export async function confirmAdditionRecovery(
  instanceId: string,
  req: RecoveryConfirmRequest,
): Promise<RecoveryConfirmResponse> {
  return readApiJson<RecoveryConfirmResponse>(
    `/api/instances/${encodeURIComponent(instanceId)}/mods/additions/recovery/confirm`,
    {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Origin: window.location.origin,
        'X-MCS-Request': '1',
      },
      body: JSON.stringify(req),
    },
  );
}
