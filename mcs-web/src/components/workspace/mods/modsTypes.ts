import type { AnalysisInput } from '../modAnalysis';
import type { DependencyRelations } from '../ModDependenciesView';
import type { DuplicateGroup, ArchiveFact } from '../ArchiveIdentities';
import type { CatalogProjectRef } from '../../catalog/catalog-api';
import type { UpgradeProject } from '../upgrades/UpgradeVersionChooser';
import type { CommunityFailure } from '../modAdditionsTypes';
import type { InstancePendingRequests } from '../additions/useAdditionBatch';
import type { BatchView } from '../additions/batchTypes';
import type { TerrainTarget } from '../world/TerrainAction';

export type BatchSummary = Pick<BatchView, 'batch_id' | 'phase' | 'revision' | 'expires_at_ms'>;

export type ModTask = {
  id: string;
  kind: string;
  status: string;
  phase: string;
  depends_on?: string | null;
  log_id?: string | null;
  total: number;
  completed: number;
  hashed: number;
  failed: number;
  current_file?: string | null;
  cancel_requested: boolean;
  error?: string | null;
};

export type UnifiedTaskItem = {
  id: string;
  kind: string;
  status: string;
  phase: string;
  total: number;
  completed: number;
  current_file?: string | null;
  error?: string | null;
  cancel_requested?: boolean;
  depends_on?: string | null;
  log_id?: string | null;
  changed_files?: string[] | null;
  refresh_error?: string | null;
  plan_expires_at_ms?: number | null;
  community_failure?: CommunityFailure | null;
  batch_id?: string | null;
};

export type Assessment = {
  auto_disable?: boolean;
  filter_deferred?: boolean;
  required_by?: { file: string }[];
  incompatible_reason?: string | null;
};

export type Mod = AnalysisInput & {
  file: string;
  name?: string;
  mod_id?: string;
  version?: string;
  authors: string[];
  description?: string;
  enabled: boolean;
  size: number;
  icon_url?: string;
  environment?: string;
  verified_client_only?: boolean;
  is_bridge: boolean;
  toggleable: boolean;
  deletable: boolean;
  catalog_projects?: CatalogProjectRef[];
  upgrade_projects?: UpgradeProject[];
  platforms: (UpgradeProject & { url?: string })[];
  hashes: { sha1: string; sha512: string };
  synced_ms?: number;
  parse_error?: string;
  archive_kind?: 'loader_library' | 'mod' | 'unknown';
  dependency_relations?: DependencyRelations;
  diagnosis?: {
    dependencies?: { mod_id: string; status: string }[];
    compatible?: boolean;
    incompatible_reason?: string;
    metadata_assessment?: Assessment;
    dependency_relations?: DependencyRelations;
  } | null;
};

export type ModsInformation = {
  instance_id?: string;
  mc_version?: string;
  loader?: string;
  loader_version?: string;
  mods: Mod[];
  counts: { total: number; synced: number; pending: number };
  diagnostic?: {
    local_facts?: ArchiveFact[];
    duplicate_groups?: DuplicateGroup[];
    client_batch_scope_schema?: number;
    operation_id: string;
    candidates: string[];
    counts: Record<string, number>;
  } | null;
};

export type ModTasks = {
  sync?: ModTask | null;
  diagnosis?: ModTask | null;
};

export type TerrainTrip = { target?: TerrainTarget };

export interface ModsPanelProps {
  visible?: boolean;
  terrainTrip?: TerrainTrip;
  onBackToWorld?: () => void;
  onKeepMountedChange?: (keep: boolean) => void;
  instanceId: string;
  serverState?: string;
  recoveryNeeded?: boolean;
  externalPendingLocks?: InstancePendingRequests;
  onExternalPendingLocksChange?: (locks: InstancePendingRequests) => void;
}

export class ApiFailure extends Error {
  constructor(message: string, public code?: string, public status?: number) {
    super(message);
  }
}

export const BUTTON_CLASS = 'ui-btn';

export const isActiveTask = (task?: { status: string } | null) =>
  !!task && ['queued', 'running'].includes(task.status);

export const MOD_TASK_PHASES: Record<string, string> = {
  queued: '准备中',
  waiting_sync: '等待更新模组信息',
  waiting_mod_scan: '等待模组扫描完成',
  draining_mod_scan: '正在结束准备，等待扫描完成',
  verifying_inventory: '重新核对文件清单',
  hashing: '核对文件',
  syncing: '正在更新模组信息',
  diagnosing: '正在分析模组信息',
  publishing: '保存中',
  saving: '保存中',
  finished: '已结束',
  inspecting: '检验中',
  downloading: '下载中',
  installing: '安装中',
  plan_ready: '待确认安装',
  plan_submitted: '已提交安装',
  plan_expired: '计划已过期',
  plan_cancelled: '计划已取消',
  plan_unavailable: '计划已失效',
  staging: '校验文件中',
  staging_candidates: '下载文件中',
  finalizing: '更新配置中',
  recovering: '确认恢复状态',
  resolving_metadata: '解析依赖中',
  selection_ready: '待选择前置模组',
  acquiring: '下载文件中',
  awaiting_files: '待补齐文件',
  final_review: '待确认安装',
  submitted: '已提交安装',
  completed: '已完成安装',
  expired: '已过期',
  stale: '已失效',
  unavailable: '暂不可用',
  recovery_required: '需恢复状态',
};

export const MOD_TASK_STATUSES: Record<string, string> = {
  succeeded: '已完成',
  failed: '失败',
  cancelled: '已取消',
  interrupted: '已中断',
};

export const isMaintenanceTask = (kind: string) => kind === 'sync' || kind === 'diagnose';

export const taskKindLabel = (kind: string) => {
  switch (kind) {
    case 'sync': return '更新模组信息';
    case 'diagnose': return '模组信息分析';
    case 'community_prepare': return '社区模组检查';
    case 'community_batch': return '社区模组添加';
    case 'upload_inspect': return '上传模组检查';
    case 'install': return '模组安装';
    case 'recovery_accept': return '确认恢复现状';
    default: return '模组任务';
  }
};

export const isTaskPlanReady = (
  task: { status: string; phase: string; plan_expires_at_ms?: number | null },
  now: number
) => {
  if (task.status !== 'succeeded' || task.phase !== 'plan_ready') return false;
  if (task.plan_expires_at_ms != null && now >= task.plan_expires_at_ms) return false;
  return true;
};

export const taskPhaseSummary = (
  task: { kind: string; status: string; phase: string; cancel_requested?: boolean; plan_expires_at_ms?: number | null },
  now: number
) => {
  if (task.status === 'failed' || task.status === 'cancelled' || task.status === 'interrupted') {
    return MOD_TASK_STATUSES[task.status];
  }
  if (task.status === 'succeeded') {
    if (task.phase === 'plan_submitted' || task.phase === 'submitted') return '已提交安装';
    if (task.phase === 'plan_expired' || task.phase === 'expired') return '计划已过期';
    if (task.phase === 'plan_cancelled' || task.phase === 'cancelled') return '计划已取消';
    if (task.phase === 'plan_unavailable' || task.phase === 'unavailable' || task.phase === 'stale') return '计划已失效';
    if (task.phase === 'selection_ready') return '待选择前置模组';
    if (task.phase === 'awaiting_files') return '待补齐文件';
    if (task.phase === 'final_review') return '待确认安装';
    if (task.phase === 'completed') return '已完成安装';
    if (task.phase === 'plan_ready') {
      return isTaskPlanReady(task, now) ? '待确认安装' : '有效期已到，状态待核实';
    }
    return MOD_TASK_STATUSES.succeeded;
  }
  if (task.status === 'queued' || task.status === 'running') {
    if (task.phase === 'draining_mod_scan' || (task.cancel_requested && task.phase === 'waiting_mod_scan')) {
      return '正在结束准备，等待扫描完成';
    }
    if (task.cancel_requested) {
      return isMaintenanceTask(task.kind) ? '正在取消' : '正在结束准备';
    }
    return MOD_TASK_PHASES[task.phase] || '处理中';
  }
  return MOD_TASK_STATUSES[task.status] || '处理中';
};

export const safeLink = (url?: string) => {
  try {
    const parsed = new URL(url || '');
    return ['https:', 'http:'].includes(parsed.protocol) ? parsed.href : undefined;
  } catch {
    return undefined;
  }
};

export const platformLabel = (provider: string) =>
  provider === 'modrinth' ? 'Modrinth' : provider === 'curseforge' ? 'CurseForge' : provider;

export async function requestModApi<T>(
  url: string,
  method = 'GET',
  body?: unknown,
  signal?: AbortSignal
): Promise<T> {
  const response = await fetch(url, {
    method,
    credentials: 'same-origin',
    signal,
    headers: {
      'X-MCS-Request': '1',
      ...(body === undefined ? {} : { 'Content-Type': 'application/json' }),
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (response.status === 204) return undefined as T;
  const value = await response.json().catch(() => null);
  if (!response.ok || !value) {
    throw new ApiFailure(
      value?.message || (response.status === 401 ? '请重新登录' : '操作请求失败'),
      value?.error,
      response.status
    );
  }
  return value;
}
