import {
  compareMcVersionsDesc,
  isSupportedMcVersion,
  type McPolicySummary,
} from '../../utils/mc-version-policy.ts';

export type Line = { mc_version: string; loader: string };
export type Target = Line & { loader_version: string };
export type VerificationKind = 'direct' | 'optimistic';
export type OptimisticBounds = { low: string; high: string };
export type OptimisticEvidence = { artifact_id: string; low: string; high: string };

export type CatalogTarget = Target & {
  available: boolean;
  verified_artifact_ids?: string[];
  optimistic_artifact_ids?: string[];
  optimistic_evidence?: OptimisticEvidence[];
};

export type ArtifactTargetRow = Target & {
  verification_kind?: VerificationKind;
  optimistic_bounds?: OptimisticBounds | null;
};

export type Artifact = {
  artifact_id: string;
  file: string;
  source?: 'lab' | 'production';
  bridge_version?: string;
  loader: string;
  mc_versions: string[];
  loader_versions: string[];
};

export type Capability = { id: string; label: string; revision: number };

export type RunCheck = {
  capability: string;
  revision?: number;
  status: string;
  detail: string;
};

export type StageLog = {
  phase: string;
  started_at_ms?: number | null;
  lines: string[];
};

export type Run = Target & {
  id: string;
  artifact_id: string;
  file: string;
  sha256?: string;
  log_tail?: string | null;
  phase?: string | null;
  stage_logs?: StageLog[];
  status: string;
  summary: string;
  started_at_ms?: number | null;
  finished_at_ms?: number | null;
  elapsed_ms?: number | null;
  exit_code?: number | null;
  parent_task_id?: string | null;
  checks: RunCheck[];
};

export type SyncScope = 'single' | 'all';

export type SyncJob = {
  id: string;
  mc_version: string;
  scope?: SyncScope;
  mc_versions_total?: number;
  mc_versions_completed?: number;
  current_mc_version?: string | null;
  status: string;
  lines: { loader: string; status: string; count?: number; error?: string }[];
};

export type SeedCleanupPolicy = 'after_target' | 'after_job' | 'retain';
export type AutoMatchScope = 'build' | 'line' | 'mc' | 'all';

export type AutoMatchEffectiveOptions = {
  optimistic_minor_match: boolean;
  ultra_optimistic_match?: boolean;
  stop_on_unmatched: boolean;
  reverify_optimistic: boolean;
  sync_catalog_first: boolean;
  max_candidates: number;
  seed_cleanup_policy: SeedCleanupPolicy;
};

export type StoppedLine = {
  mc_version: string;
  loader: string;
  loader_version: string;
};

export type MatchJob = {
  id: string;
  mc_version: string | null;
  loader: string | null;
  loader_version: string | null;
  scope?: AutoMatchScope;
  stop_on_unmatched?: boolean;
  stop_reason?: string | null;
  stopped_version?: string | null;
  stopped_lines?: StoppedLine[];
  optimistic_minor_match?: boolean;
  ultra_optimistic_match?: boolean;
  optimistic_matched?: number;
  current_mc_version?: string | null;
  current_loader?: string | null;
  effective_options?: AutoMatchEffectiveOptions;
  sync_job_id?: string | null;
  depends_on?: string[];
  waiting_reason?: string | null;
  status: string;
  total: number;
  processed: number;
  matched: number;
  skipped: number;
  current_target: string | null;
  current_run_id: string | null;
  summary: string;
};

export type MatchPage = { job: MatchJob; runs: Run[]; total_runs: number };

export type LabConfig = {
  optimistic_minor_match_default: boolean;
  ultra_optimistic_match_default?: boolean;
  stop_on_unmatched_default: boolean;
  seed_cleanup_policy: SeedCleanupPolicy;
  retain_failed_work_dir: boolean;
  max_retained_work_dirs: number;
  max_retained_seeds: number;
  default_max_candidates: number;
};

export const DEFAULT_LAB_CONFIG: LabConfig = {
  optimistic_minor_match_default: true,
  ultra_optimistic_match_default: false,
  stop_on_unmatched_default: true,
  seed_cleanup_policy: 'after_target',
  retain_failed_work_dir: false,
  max_retained_work_dirs: 5,
  max_retained_seeds: 0,
  default_max_candidates: 2,
};

export type LabStorageSummary = {
  total_lab_unique_bytes: number;
  seeds_count: number;
  seeds_unique_bytes: number;
  work_dirs_count: number;
  retained_work_dirs_count: number;
  work_dirs_bytes: number;
  runtimes_count: number;
  runtimes_bytes: number;
};

export type LabSeedItem = {
  loader: string;
  mc_version: string;
  loader_version: string;
  logical_bytes: number;
  unique_bytes: number;
  modified_at_ms: number;
};

export type LabWorkDirItem = {
  name: string;
  retained: boolean;
  mc_version: string | null;
  loader: string | null;
  loader_version: string | null;
  run_id: string | null;
  bytes: number;
  modified_at_ms: number;
};

export type LabRuntimeItem = {
  name: string;
  bytes: number;
};

export type LabStorage = {
  filesystem: { total_bytes: number; available_bytes: number };
  total_lab_unique_bytes: number;
  foundation_cache: {
    object_count: number;
    total_bytes: number;
    reference_count: number;
    indexed_at_ms: number | null;
  };
  seeds: {
    count: number;
    logical_bytes: number;
    unique_bytes: number;
    shared_bytes: number;
    items: LabSeedItem[];
  };
  work_dirs: {
    count: number;
    retained_count: number;
    orphaned_count: number;
    total_bytes: number;
    items: LabWorkDirItem[];
  };
  runtimes: {
    count: number;
    total_bytes: number;
    items: LabRuntimeItem[];
  };
  candidates: { count: number; total_bytes: number };
  journal_bytes: number;
};

export type CleanupScope =
  | 'work_dirs'
  | 'orphaned_work_dirs'
  | 'selected_work_dirs'
  | 'seeds'
  | 'selected_seeds'
  | 'runtimes'
  | 'all_lab';

export type CleanupRequest = {
  scope: CleanupScope;
  mc_version?: string;
  loader?: string;
  targets?: Target[];
  work_dir_names?: string[];
};

export type CleanupResponse = {
  removed_seeds: number;
  removed_work_dirs: number;
  removed_runtimes: number;
  freed_bytes: number;
  storage: LabStorage;
};

export type SyncRequest = {
  scope?: SyncScope;
  mc_version?: string;
  mc_versions?: string[];
  loader?: string;
  loaders?: string[];
};

export type AutoMatchRequest = {
  scope?: AutoMatchScope;
  mc_version?: string;
  mc_versions?: string[];
  loader?: string;
  loaders?: string[];
  loader_version?: string;
  stop_on_unmatched?: boolean;
  optimistic_minor_match?: boolean;
  ultra_optimistic_match?: boolean;
  reverify_optimistic?: boolean;
  sync_catalog_first?: boolean;
  max_candidates?: number;
  seed_cleanup_policy?: SeedCleanupPolicy;
};

export type VerifyRequest = Target & { artifact_id: string };

export type Catalog = {
  auto_match_jobs?: MatchJob[];
  sync_jobs: SyncJob[];
  targets: CatalogTarget[];
  artifacts: Artifact[];
  capabilities: Capability[];
  runs: Run[];
  mc_policy?: McPolicySummary;
  lab_config?: LabConfig;
  storage_summary?: LabStorageSummary;
};

export const loaders = { forge: 'Forge', fabric: 'Fabric', neoforge: 'NeoForge' } as const;
export type LoaderId = keyof typeof loaders;
export const LOADER_IDS: LoaderId[] = ['forge', 'fabric', 'neoforge'];
export const loaderName = (id: string) => loaders[id as LoaderId] ?? id;

const validationLabels: Record<string, string> = {
  pending: '等待中',
  waiting_for_sync: '等待目录同步',
  waiting_for_prerequisite: '等待前置任务',
  queued: '已排队',
  running: '运行中',
  completed: '已完成',
  failed: '失败',
  passed: '通过',
  stopped: '已停止',
  unmatched: '未匹配',
  publishing: '发布结果',
  cancelling: '取消中',
  cancelled: '已取消',
  interrupted: '已中断',
  not_tested: '未测试',
  partial: '部分通过',
  skipped: '未检查',
  preparing: '准备环境',
  preparing_exact_seed: '准备服务端 Seed',
  staging_libraries: '准备运行依赖',
  checking_seed: '检查已有 Seed',
  resolving_java: '查找 Java',
  installing_java: '安装 Java',
  preparing_fabric: '准备 Fabric',
  cleaning_up: '清理临时实例',
  preparing_vanilla: '准备原版服务端',
  downloading_installer: '下载加载器安装包',
  warming_installer: '复用安装依赖',
  installing_server: '安装服务端',
  publishing_seed: '保存 Seed',
  launching: '启动临时服务端',
  waiting_for_bridge: '等待 Bridge 连接',
  probing: '探测 Bridge 能力',
  stopping: '停止临时服务端',
};

export const validationLabel = (value: string) => validationLabels[value] ?? value;

export const cleanupPolicyLabels: Record<SeedCleanupPolicy, string> = {
  after_target: '单目标完成后删除',
  after_job: '任务结束后删除',
  retain: '保留测试实例',
};

export const cleanupPolicyLabel = (policy: SeedCleanupPolicy | string | undefined) =>
  (policy && cleanupPolicyLabels[policy as SeedCleanupPolicy]) || '单目标完成后删除';

export const scopeLabels: Record<AutoMatchScope, string> = {
  all: '全部受支持 MC',
  mc: '单个 MC 版本',
  line: '单个加载器目录',
  build: '单个加载器版本',
};

export const newest = (a: string, b: string) => b.localeCompare(a, 'en', { numeric: true });
export const newestMc = compareMcVersionsDesc;

/** Strict validation catalog filter: >= 1.20.2 and 26.x+ releases only (no historical unlock). */
export const maintainedMcVersion = (version: string) => isSupportedMcVersion(version);

export const targetKey = (t: Target) => JSON.stringify([t.mc_version, t.loader, t.loader_version]);

export function formatBytes(bytes: number | null | undefined): string {
  if (typeof bytes !== 'number' || !Number.isFinite(bytes) || bytes < 0) return '—';
  if (bytes < 1024) return `${bytes} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${kb.toFixed(1)} KB`;
  const mb = kb / 1024;
  if (mb < 1024) return `${mb.toFixed(1)} MB`;
  return `${(mb / 1024).toFixed(2)} GB`;
}

export function formatDurationMs(ms: number | null | undefined): string {
  if (typeof ms !== 'number' || !Number.isFinite(ms) || ms < 0) return '—';
  if (ms < 1000) return `${Math.round(ms)} ms`;
  const secs = ms / 1000;
  if (secs < 60) return `${secs.toFixed(1)}s`;
  const mins = Math.floor(secs / 60);
  const rem = Math.round(secs % 60);
  return `${mins}m ${rem}s`;
}

// Presentation hints only. Do not use these recommendations to select installation bytes.
function declaredRange(rule: string, version: string) {
  if (!/^\d+(\.\d+)*$/.test(version)) return false;
  const parts = version.split('.').map(BigInt);
  return rule.trim().split(/\s+/).every(token => {
    const match = /^(>=|<=|>|<|=)?(\d+(?:\.\d+)*)$/.exec(token);
    if (!match) return false;
    const bound = match[2].split('.').map(BigInt);
    let difference = 0n;
    for (let i = 0; !difference && i < Math.max(parts.length, bound.length); i++) {
      difference = (parts[i] ?? 0n) - (bound[i] ?? 0n);
    }
    switch (match[1]) {
      case '>=': return difference >= 0n;
      case '<=': return difference <= 0n;
      case '>': return difference > 0n;
      case '<': return difference < 0n;
      default: return difference === 0n;
    }
  });
}

export function bridgeVersion(a: Artifact) {
  return a.bridge_version || /-(\d+\.\d+\.\d+(?:\.\d+)*)\.jar$/i.exec(a.file)?.[1] || '';
}

function nearestPrior(rules: string[], target: string) {
  if (!/^\d+(?:\.\d+)*$/.test(target)) return '';
  return rules.flatMap(rule => rule.trim().split(/\s+/)
    .map(token => /^(?:<=|=)?(\d+(?:\.\d+)*)$/.exec(token)?.[1])
    .filter((pin): pin is string => !!pin && declaredRange(rule, pin) && declaredRange('<' + target, pin)))
    .sort(newest)[0] ?? '';
}

export type CandidateRankTag = 'exact' | 'range' | 'wildcard' | 'prior' | 'mc' | 'experimental';

export function candidates(artifacts: Artifact[], target: Target) {
  return artifacts.filter(a => a.loader === target.loader).map(artifact => {
    const exact = artifact.loader_versions.includes(target.loader_version);
    const range = artifact.loader_versions.some(rule => declaredRange(rule, target.loader_version));
    const mc = artifact.mc_versions.includes(target.mc_version) || artifact.mc_versions.some(rule => declaredRange(rule, target.mc_version));
    if (mc && artifact.loader_versions.includes('*')) {
      return {
        artifact,
        rank: 2,
        tag: 'wildcard' as CandidateRankTag,
        prior: '',
        reason: '通配候选 · 实测通过后才可安装',
      };
    }
    const prior = mc && !exact && !range ? nearestPrior(artifact.loader_versions, target.loader_version) : '';
    const rank = !mc ? -1 : exact ? 3 : range ? 2 : prior ? 1 : 0;
    const tag: CandidateRankTag = !mc ? 'experimental' : exact ? 'exact' : range ? 'range' : prior ? 'prior' : 'mc';
    const reason = !mc
      ? '实验备选 · MC 未声明匹配'
      : exact
        ? '推荐 · MC 与加载器精确匹配'
        : range
          ? '推荐 · 清单范围包含目标'
          : prior
            ? `邻近候选 · 同 MC 较早构建 ${prior}`
            : '备选 · 同 MC 未声明此构建';
    return { artifact, rank, tag, reason, prior };
  }).sort((a, b) =>
    b.rank - a.rank ||
    newest(a.prior, b.prior) ||
    newest(bridgeVersion(a.artifact), bridgeVersion(b.artifact)) ||
    a.artifact.file.localeCompare(b.artifact.file),
  );
}

const endpoint = '/api/admin/bridge-validation';

const ERROR_MESSAGES: Record<string, string> = {
  unknown_validation_target: '目标版本尚未同步到验证目录或不在受支持目录中，请先同步该 MC 目录后重试',
  unsupported_mc_version: '所选 Minecraft 版本不受官方 Bridge 验证支持（需 ≥ 1.20 或 26.x+）',
  auto_match_in_progress: '已有自动匹配任务正在运行',
  sync_in_progress: '目录同步正在进行中，请稍候',
  validation_in_progress: '已有实测验证任务正在运行',
};

async function request(path: string, options: RequestInit) {
  const response = await fetch(endpoint + path, { credentials: 'include', ...options });
  if (!response.ok) {
    const error = await response.json().catch(() => null);
    const code = typeof error?.error === 'string' ? error.error : '';
    const rawMessage = error?.message || error?.error?.message || code;
    const friendly =
      code && (!rawMessage || rawMessage === code) ? ERROR_MESSAGES[code] : undefined;
    throw new Error(friendly || rawMessage || `HTTP ${response.status}`);
  }
  return response;
}

export async function readCatalog(signal: AbortSignal): Promise<Catalog> {
  const data = await (await request('', { signal })).json();
  if (!['targets', 'artifacts', 'runs', 'capabilities', 'sync_jobs'].every(key => Array.isArray(data?.[key]))) {
    throw new Error('验证目录格式不正确');
  }
  return {
    ...data,
    targets: (data.targets as CatalogTarget[]).filter(t => maintainedMcVersion(t.mc_version)),
  };
}

export type Activity = { auto_match_jobs?: MatchJob[]; run: Run | null; sync_jobs: SyncJob[] };
export const cancellableMatch = (status: string) =>
  ['waiting_for_sync', 'waiting_for_prerequisite', 'queued', 'running'].includes(status);
export const active = (status: string) => cancellableMatch(status) || status === 'pending' || status === 'cancelling';

export async function readActivity(signal: AbortSignal): Promise<Activity> {
  const data = await (await request('/activity', { signal })).json();
  if (!Array.isArray(data?.sync_jobs) || !(data.run === null || typeof data.run?.id === 'string')) {
    throw new Error('活动状态格式不正确');
  }
  return data;
}

export function needsCatalog(catalog: Catalog, { run, sync_jobs, auto_match_jobs }: Activity) {
  const known = run && catalog.runs.find(r => r.id === run.id);
  const oldJobs = catalog.auto_match_jobs ?? [];
  const nextJobs = auto_match_jobs ?? [];
  const matchTransition = nextJobs.some(j => {
    const prev = oldJobs.find(o => o.id === j.id);
    if (!prev) return true;
    if (active(prev.status) && !active(j.status)) return true;
    if ((j.matched ?? 0) !== (prev.matched ?? 0) || (j.optimistic_matched ?? 0) !== (prev.optimistic_matched ?? 0)) {
      return true;
    }
    return false;
  }) || oldJobs.some(o => active(o.status) && !nextJobs.some(j => j.id === o.id));

  return (
    Boolean(run && (!known || (active(known.status) && !active(run.status)))) ||
    catalog.runs.some(r => active(r.status) && r.id !== run?.id) ||
    sync_jobs.some(j =>
      !catalog.sync_jobs.some(old => old.id === j.id) ||
      (!active(j.status) && catalog.sync_jobs.some(old => old.id === j.id && active(old.status))),
    ) ||
    catalog.sync_jobs.some(old => active(old.status) && !sync_jobs.some(j => j.id === old.id)) ||
    matchTransition
  );
}

export async function readMcVersions(signal: AbortSignal): Promise<string[]> {
  const response = await fetch('/api/mc/versions?include_historical=false', { signal, credentials: 'include' });
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  const payload = await response.json();
  const rows = Array.isArray(payload)
    ? payload
    : Array.isArray(payload?.versions)
      ? payload.versions
      : Array.isArray(payload?.items)
        ? payload.items
        : null;
  if (!rows) throw new Error('MC 版本列表格式不正确');
  const ids = rows.flatMap((row: unknown) => {
    if (!row || typeof row !== 'object') return [];
    const r = row as { id?: unknown; version?: unknown; type?: unknown; supported?: unknown };
    const id = typeof r.id === 'string' ? r.id : typeof r.version === 'string' ? r.version : '';
    if (!id || r.type === 'snapshot') return [];
    if (!isSupportedMcVersion(id, typeof r.supported === 'boolean' ? r.supported : undefined)) return [];
    return [id];
  });
  if (!ids.length) throw new Error('MC 版本列表为空');
  return [...new Set<string>(ids)].sort(newestMc);
}

export type CancelKind = 'auto-match' | 'runs' | 'sync';
export function cancelValidation(kind: CancelKind, id: string) {
  return request(`/${kind}/${encodeURIComponent(id)}/cancel`, {
    method: 'POST',
    headers: { 'X-MCS-Request': '1' },
  });
}

export async function readMatchPage(id: string, offset: number, limit: number, signal: AbortSignal): Promise<MatchPage> {
  const page = await (await request(`/auto-match/${encodeURIComponent(id)}?offset=${offset}&limit=${limit}`, { signal })).json();
  if (page?.job?.id !== id || !Array.isArray(page?.runs) || !Number.isInteger(page.total_runs)) {
    throw new Error('任务详情格式不正确');
  }
  return page;
}

export async function readArtifactTargets(id: string, signal: AbortSignal): Promise<ArtifactTargetRow[]> {
  const result = await (await request(`/artifacts/${encodeURIComponent(id)}/targets`, { signal })).json();
  if (result?.artifact_id !== id || !Array.isArray(result.targets)) {
    throw new Error('关联版本格式不正确');
  }
  return result.targets;
}

export function submit(
  path: 'sync' | 'verify' | 'auto-match',
  body: SyncRequest | VerifyRequest | AutoMatchRequest,
) {
  return request('/' + path, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-MCS-Request': '1' },
    body: JSON.stringify(body),
  });
}

export async function readLabConfig(signal: AbortSignal): Promise<LabConfig> {
  const data = await (await request('/config', { signal })).json();
  return { ...DEFAULT_LAB_CONFIG, ...(data && typeof data === 'object' ? data : {}) };
}

export async function updateLabConfig(patch: Partial<LabConfig>): Promise<LabConfig> {
  const data = await (await request('/config', {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json', 'X-MCS-Request': '1' },
    body: JSON.stringify(patch),
  })).json();
  return { ...DEFAULT_LAB_CONFIG, ...(data && typeof data === 'object' ? data : {}) };
}

export async function readLabStorage(signal: AbortSignal): Promise<LabStorage> {
  const data = await (await request('/storage', { signal })).json();
  if (!data || typeof data !== 'object' || !data.seeds || !data.work_dirs || !data.runtimes) {
    throw new Error('存储统计格式不正确');
  }
  return data as LabStorage;
}

export async function cleanupLabStorage(body: CleanupRequest): Promise<CleanupResponse> {
  const data = await (await request('/storage/cleanup', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-MCS-Request': '1' },
    body: JSON.stringify(body),
  })).json();
  return data as CleanupResponse;
}

export type BundleImportMode = 'merge' | 'overwrite';

export type BundleImportReport = {
  artifacts_imported: number;
  artifacts_skipped: number;
  artifacts_removed?: number;
  evidence_imported: number;
  evidence_skipped: number;
  evidence_removed?: number;
  targets_registered: number;
  conflicts?: string[];
};

export async function exportBridgeBundle(): Promise<string> {
  const response = await request('/bundle/export', { method: 'GET' });
  const blob = await response.blob();
  const disposition = response.headers.get('Content-Disposition') || '';
  const match = /filename="?([^"]+)"?/i.exec(disposition);
  const filename = match?.[1] || `bridge_artifacts_with_verification_${Date.now()}.zip`;
  const url = URL.createObjectURL(blob);
  try {
    const link = document.createElement('a');
    link.href = url;
    link.download = filename;
    document.body.appendChild(link);
    link.click();
    link.remove();
  } finally {
    URL.revokeObjectURL(url);
  }
  return filename;
}

export async function importBridgeBundle(
  file: File,
  mode: BundleImportMode = 'merge',
): Promise<BundleImportReport> {
  const path = mode === 'overwrite' ? '/bundle/import?mode=overwrite' : '/bundle/import';
  const data = await (
    await request(path, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/zip',
        'X-MCS-Request': '1',
      },
      body: file,
    })
  ).json();
  return data as BundleImportReport;
}
