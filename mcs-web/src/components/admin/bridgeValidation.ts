export type Line = { mc_version: string; loader: string };
export type Target = Line & { loader_version: string };
export type Artifact = { artifact_id: string; file: string; source?: 'lab' | 'production'; bridge_version?: string; loader: string; mc_versions: string[]; loader_versions: string[] };
export type Capability = { id: string; label: string; revision: number };
export type Run = Target & { id: string; artifact_id: string; file: string; sha256?: string; log_tail?: string | null; phase?: string | null; stage_logs?: { phase: string; started_at_ms?: number | null; lines: string[] }[]; status: string; summary: string;
  checks: { capability: string; revision?: number; status: string; detail: string }[] };
export type SyncJob = { id: string; mc_version: string; status: string; lines: { loader: string; status: string; count?: number; error?: string }[] };
export type MatchJob = Line & { stop_on_unmatched?: boolean; stop_reason?: string | null; stopped_version?: string | null; id: string; loader_version: string | null; status: string; total: number; processed: number;
  matched: number; skipped: number; current_target: string | null; current_run_id: string | null; summary: string };
export type MatchPage = { job: MatchJob; runs: Run[]; total_runs: number };
export type Catalog = { auto_match_jobs?: MatchJob[]; sync_jobs: SyncJob[]; targets: (Target & { available: boolean; verified_artifact_ids?: string[] })[]; artifacts: Artifact[]; capabilities: Capability[]; runs: Run[] };
export const loaders = { forge: 'Forge', fabric: 'Fabric', neoforge: 'NeoForge' };
export const loaderName = (id: string) => loaders[id as keyof typeof loaders] ?? id;
const validationLabels: Record<string, string> = {
  pending: '等待中', queued: '已排队', running: '运行中', completed: '已完成', failed: '失败', passed: '通过',
  stopped: '已停止', unmatched: '未匹配', publishing: '发布验证结果',
  cancelling: '正在取消', cancelled: '已取消',
  interrupted: '已中断', not_tested: '未测试', partial: '部分完成', skipped: '未检查',
  preparing: '准备验证环境', preparing_exact_seed: '准备指定版本的服务端', staging_libraries: '准备运行依赖',
  checking_seed: '检查已有验证环境', resolving_java: '查找 Java 运行时', installing_java: '安装 Java 运行时',
  preparing_fabric: '准备 Fabric 服务端', cleaning_up: '清理临时文件',
  preparing_vanilla: '准备原版服务端', downloading_installer: '下载加载器安装包', warming_installer: '复用安装依赖',
  installing_server: '安装服务端', publishing_seed: '保存验证环境',
  launching: '启动临时服务端', waiting_for_bridge: '等待 Bridge 连接', probing: '检查 Bridge 能力', stopping: '停止临时服务端',
};
export const validationLabel = (value: string) => validationLabels[value] ?? value;
export const newest = (a: string, b: string) => b.localeCompare(a, 'en', { numeric: true });
// Keep historical releases selectable. A version string is not proof of compatibility.
export const maintainedMcVersion = (version: string) => version.length <= 32 && /^\d+(?:\.\d+)+$/.test(version);
export const targetKey = (t: Target) => JSON.stringify([t.mc_version, t.loader, t.loader_version]);

// Presentation hints only. Do not use these recommendations to select installation bytes.
function declaredRange(rule: string, version: string) {
  if (!/^\d+(\.\d+)*$/.test(version)) return false;
  const parts = version.split('.').map(BigInt);
  return rule.trim().split(/\s+/).every(token => {
    const match = /^(>=|<=|>|<|=)?(\d+(?:\.\d+)*)$/.exec(token);
    if (!match) return false; // Unknown qualifiers remain available as experimental choices.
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
// Standard release filenames end in the Bridge version. Prefer explicit manifest metadata.
export function bridgeVersion(a: Artifact) {
  return a.bridge_version || /-(\d+\.\d+\.\d+(?:\.\d+)*)\.jar$/i.exec(a.file)?.[1] || '';
}
function nearestPrior(rules: string[], target: string) {
  if (!/^\d+(?:\.\d+)*$/.test(target)) return '';
  // Only use actual pins or included numeric endpoints, not a fabricated build below an exclusive bound.
  return rules.flatMap(rule => rule.trim().split(/\s+/)
    .map(token => /^(?:<=|=)?(\d+(?:\.\d+)*)$/.exec(token)?.[1])
    .filter((pin): pin is string => !!pin && declaredRange(rule, pin) && declaredRange('<' + target, pin)))
    .sort(newest)[0] ?? '';
}
export function candidates(artifacts: Artifact[], target: Target) {
  return artifacts.filter(a => a.loader === target.loader).map(artifact => {
    const exact = artifact.loader_versions.includes(target.loader_version);
    const range = artifact.loader_versions.some(rule => declaredRange(rule, target.loader_version));
    const mc = artifact.mc_versions.includes(target.mc_version) || artifact.mc_versions.some(rule => declaredRange(rule, target.mc_version));
    if (mc && artifact.loader_versions.includes('*')) {
      return { artifact, rank: 2, prior: '', reason: '可验证：加载器版本不限；当前组合实测通过后才能安装' };
    }
    const prior = mc && !exact && !range ? nearestPrior(artifact.loader_versions, target.loader_version) : '';
    const rank = !mc ? -1 : exact ? 3 : range ? 2 : prior ? 1 : 0;
    const reason = !mc ? '实验备选：仅加载器类型相同，清单未明确匹配目标 MC' : exact ? '推荐：MC 匹配且加载器版本精确一致' : range ? '推荐：清单范围包含目标加载器版本' : prior ? `试验候选：同一 MC 的较早加载器构建 ${prior}，优先接近目标的构建；目标版本未经验证` : '备选：MC 与加载器类型相同，清单未明确匹配此加载器版本';
    return { artifact, rank, reason, prior };
  }).sort((a, b) => b.rank - a.rank || newest(a.prior, b.prior) || newest(bridgeVersion(a.artifact), bridgeVersion(b.artifact)) || a.artifact.file.localeCompare(b.artifact.file));
}

const endpoint = '/api/admin/bridge-validation';
async function request(path: string, options: RequestInit) {
  const response = await fetch(endpoint + path, { credentials: 'include', ...options });
  if (!response.ok) {
    const error = await response.json().catch(() => null);
    throw new Error(error?.message || error?.error?.message || (typeof error?.error === 'string' && error.error) || `HTTP ${response.status}`);
  }
  return response;
}
export async function readCatalog(signal: AbortSignal): Promise<Catalog> {
  const data = await (await request('', { signal })).json();
  if (!['targets', 'artifacts', 'runs', 'capabilities', 'sync_jobs'].every(key => Array.isArray(data?.[key]))) throw new Error('验证目录格式不正确');
  return data;
}
export type Activity = { auto_match_jobs?: MatchJob[]; run: Run | null; sync_jobs: SyncJob[] };
export const cancellableMatch = (status: string) => ['queued', 'running'].includes(status);
export const active = (status: string) => cancellableMatch(status) || status === 'pending' || status === 'cancelling';
export async function readActivity(signal: AbortSignal): Promise<Activity> {
  const data = await (await request('/activity', { signal })).json();
  if (!Array.isArray(data?.sync_jobs) || !(data.run === null || typeof data.run?.id === 'string')) throw new Error('活动状态格式不正确');
  return data;
}
// A newer run may have displaced a run we never observed finishing. Reconcile the
// history at transitions, but never read the manifest inventory for a routine log update.
export function needsCatalog(catalog: Catalog, { run, sync_jobs }: Activity) {
  const known = run && catalog.runs.find(r => r.id === run.id);
  return (run && (!known || (active(known.status) && !active(run.status))))
    || catalog.runs.some(r => active(r.status) && r.id !== run?.id)
    || sync_jobs.some(j => !catalog.sync_jobs.some(old => old.id === j.id)
      || (!active(j.status) && catalog.sync_jobs.some(old => old.id === j.id && active(old.status))))
    || catalog.sync_jobs.some(old => active(old.status) && !sync_jobs.some(j => j.id === old.id));
}
export async function readMcVersions(signal: AbortSignal): Promise<string[]> {
  const response = await fetch('/api/mc/versions', { signal, credentials: 'include' });
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  const rows = await response.json();
  if (!Array.isArray(rows)) throw new Error('MC 版本列表格式不正确');
  const ids = rows.flatMap(row => typeof row?.id === 'string' && row.id && row.type !== 'snapshot' ? [row.id] : []);
  if (!ids.length) throw new Error('MC 版本列表为空');
  return ids;
}
export type CancelKind = 'auto-match' | 'runs' | 'sync';
export function cancelValidation(kind: CancelKind, id: string) {
  return request(`/${kind}/${encodeURIComponent(id)}/cancel`, { method: 'POST', headers: { 'X-MCS-Request': '1' } });
}
export async function readMatchPage(id: string, offset: number, limit: number, signal: AbortSignal): Promise<MatchPage> {
  const page = await (await request(`/auto-match/${encodeURIComponent(id)}?offset=${offset}&limit=${limit}`, { signal })).json();
  if (page?.job?.id !== id || !Array.isArray(page?.runs) || !Number.isInteger(page.total_runs)) throw new Error('任务详情格式不正确');
  return page;
}
export async function readArtifactTargets(id: string, signal: AbortSignal): Promise<Target[]> {
  const result = await (await request(`/artifacts/${encodeURIComponent(id)}/targets`, { signal })).json();
  if (result?.artifact_id !== id || !Array.isArray(result.targets)) throw new Error('关联版本格式不正确');
  return result.targets;
}
export function submit(path: 'sync' | 'verify' | 'auto-match', body: { mc_version: string } | (Target & { artifact_id: string })) {
  return request('/' + path, { method: 'POST', headers: { 'Content-Type': 'application/json', 'X-MCS-Request': '1' }, body: JSON.stringify(body) });
}
