import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { AlertCircle, CheckCircle2, FileSearch, Loader2, Package, RefreshCw, Search, Trash2, BookOpen, ExternalLink, Play, PowerOff, Plus, Download, Broom } from 'lucide-react';
import { renderMarkdownToHtml, sanitizeHtmlLinks } from '../../utils/markdown-renderer';
import { OperationLog } from './OperationLog';
import { WorkspaceDialog } from './WorkspaceDialog';
import { ModDependenciesView, dependencyDisplayStatus, type Dependency, type DependencyRelations } from './ModDependenciesView';
import { ArchiveIdentities, indexDuplicateGroups, type DuplicateGroup, type ArchiveFact } from './ArchiveIdentities';
import { ModAdditionsDialog } from './ModAdditionsDialog';
import { ModImpactDialog } from './ModImpactDialog';
import { UpgradeVersionChooser, type UpgradeProject } from './upgrades/UpgradeVersionChooser';
import { UpgradeWorkspace } from './upgrades/UpgradeWorkspace';
import { useUpgrade } from './upgrades/useUpgrade';
import { isLive, pin, upgradePhases } from './upgrades/upgradeApi';
import { type AdditionTask, type CommunityFailure, isTrustedOfficialWebUrl, isCommunityManualDownloadEligible, getCommunityFailureLabel } from './modAdditionsTypes';
import type { InstancePendingRequests } from './additions/useAdditionBatch';
import { OperationDetailView } from './OperationDetailView';
import { operationKindLabel, operationStatusMeta } from './operationsTypes';
import { mutationFiles, useModMutationOperations } from './useModMutationOperations';

function createMergedSignal(signals: (AbortSignal | undefined)[]): { signal: AbortSignal; cleanup: () => void } {
  const active = signals.filter((s): s is AbortSignal => Boolean(s));
  const controller = new AbortController();
  const cleanups: (() => void)[] = [];

  for (const s of active) {
    if (s.aborted) {
      controller.abort();
      return { signal: controller.signal, cleanup: () => {} };
    }
    const handler = () => controller.abort();
    s.addEventListener('abort', handler, { once: true });
    cleanups.push(() => s.removeEventListener('abort', handler));
  }

  return {
    signal: controller.signal,
    cleanup: () => {
      for (const c of cleanups) c();
    },
  };
}

type Task = { id: string; kind: string; status: string; phase: string; depends_on?: string | null; log_id?: string | null; total: number; completed: number; hashed: number; failed: number; current_file?: string | null; cancel_requested: boolean; error?: string | null };
type Assessment = { auto_disable?: boolean; filter_deferred?: boolean; required_by?: { file: string }[]; incompatible_reason?: string | null };
type Mod = { file: string; name?: string; mod_id?: string; version?: string; authors: string[]; description?: string; enabled: boolean; size: number; icon_url?: string; environment?: string; is_bridge: boolean; toggleable: boolean; deletable: boolean; upgrade_projects?: UpgradeProject[]; platforms: (UpgradeProject & { url?: string })[]; hashes: { sha1: string; sha512: string }; synced_ms?: number; parse_error?: string; archive_kind?: 'loader_library' | 'mod' | 'unknown'; dependency_relations?: DependencyRelations; diagnosis?: { compatible?: boolean; incompatible_reason?: string; dependencies: Dependency[]; metadata_assessment?: Assessment; dependency_relations?: DependencyRelations } | null };

type Information = { instance_id?: string; mc_version?: string; loader?: string; loader_version?: string; mods: Mod[]; counts: { total: number; synced: number; pending: number }; diagnostic?: { local_facts?: ArchiveFact[]; duplicate_groups?: DuplicateGroup[]; operation_id: string; candidates: string[]; counts: Record<string, number> } | null };
type Tasks = { sync?: Task | null; diagnosis?: Task | null };
type DisablePreview = { report_id: string; revision: unknown; candidate_count: number; cascade_count: number; total_count: number; files: { file: string; reason: 'client_candidate' | 'mandatory_dependency'; causes: { file: string; dependency: string }[] }[]; inventory_hash: string; confirmation_token: string };
import type { TerrainTarget } from './world/TerrainAction';
type TerrainTrip = { target?: TerrainTarget };
interface Props { terrainTrip?: TerrainTrip; onBackToWorld?: () => void; onKeepMountedChange?: (keep: boolean) => void; instanceId: string; serverState?: string; recoveryNeeded?: boolean; externalPendingLocks?: InstancePendingRequests; onExternalPendingLocksChange?: (locks: InstancePendingRequests) => void }
class ApiFailure extends Error { constructor(message: string, public code?: string, public status?: number) { super(message); } }
const active = (task?: { status: string } | null) => !!task && ['queued', 'running'].includes(task.status);
const phases: Record<string, string> = {
  queued: '准备中',
  waiting_sync: '等待信息同步',
  waiting_mod_scan: '等待模组扫描完成',
  draining_mod_scan: '正在结束准备，等待扫描完成',
  verifying_inventory: '重新核对文件清单',
  hashing: '核对文件',
  syncing: '同步信息',
  diagnosing: '依赖分析中',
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
const statuses: Record<string, string> = { succeeded: '已完成', failed: '失败', cancelled: '已取消', interrupted: '已中断' };
const taskKindLabel = (kind: string) => {
  switch (kind) {
    case 'sync': return '信息同步';
    case 'diagnosis': return '依赖分析';
    case 'community_prepare': return '社区模组检查';
    case 'community_batch': return '社区模组添加';
    case 'upload_inspect': return '上传模组检查';
    case 'install': return '模组安装';
    case 'recovery_accept': return '确认恢复现状';
    default: return '模组任务';
  }
};
const isTaskPlanReady = (
  task: { status: string; phase: string; plan_expires_at_ms?: number | null },
  now: number
) => {
  if (task.status !== 'succeeded' || task.phase !== 'plan_ready') return false;
  if (task.plan_expires_at_ms != null && now >= task.plan_expires_at_ms) return false;
  return true;
};
const taskPhaseSummary = (
  task: { kind: string; status: string; phase: string; cancel_requested?: boolean; plan_expires_at_ms?: number | null },
  now: number
) => {
  if (task.status === 'failed' || task.status === 'cancelled' || task.status === 'interrupted') {
    return statuses[task.status];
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
    return statuses.succeeded;
  }
  if (task.status === 'queued' || task.status === 'running') {
    if (task.phase === 'draining_mod_scan' || (task.cancel_requested && task.phase === 'waiting_mod_scan')) {
      return '正在结束准备，等待扫描完成';
    }
    if (task.cancel_requested) {
      return task.kind === 'sync' || task.kind === 'diagnosis' ? '正在取消' : '正在结束准备';
    }
    return phases[task.phase] || '处理中';
  }
  return statuses[task.status] || '处理中';
};
const button = 'ui-btn';
const environment = (value?: string) => ({ client: '仅客户端', client_only: '仅客户端', server: '仅服务端', server_only: '仅服务端', both: '双端', client_and_server: '双端', client_or_server: '双端', client_only_server_optional: '客户端为主', server_only_client_optional: '服务端为主' }[value || ''] || '未声明');
const servicePolicy = (mod: Mod) => {
  const assessment = mod.diagnosis?.metadata_assessment;
  if (assessment?.required_by?.length) return '服务端：依赖保留';
  if (assessment?.filter_deferred) return '服务端：停用待确认';
  if (assessment?.auto_disable) return mod.enabled ? '服务端不适用 · 建议停用' : '服务端不适用';
  if (mod.diagnosis?.incompatible_reason === '仅客户端模组') return '服务端不适用';
  return null;
};
function diagnosisIssues(mod: Mod): string[] {
  const diagnosis = mod.diagnosis;
  if (!diagnosis) return [];
  const view = mod.dependency_relations ?? diagnosis.dependency_relations;
  const client = view?.verification_scope === 'client_files';
  const clientStatuses = new Set<string>(), otherStatuses = new Set<string>();
  for (const dep of diagnosis.dependencies ?? []) {
    const scoped = dep.verification_scope === 'client_files' || client && !!dep.display_status;
    (scoped ? clientStatuses : otherStatuses).add(dependencyDisplayStatus(dep, scoped));
  }
  // Some client declarations exist only in the projected file checks, not in
  // the original dedicated-server diagnosis. Keep these visible in the list.
  if (client) for (const row of view?.outgoing ?? []) {
    if (row.status === 'mixed') otherStatuses.add('mixed');
    for (const ev of row.evidence?.length ? row.evidence : [row]) {
      (ev.source === 'file' ? clientStatuses : otherStatuses).add(ev.status);
    }
  }
  const statuses = new Set([...clientStatuses, ...otherStatuses]);
  const abnormal = ['missing', 'disabled', 'version_mismatch', 'conflict'];
  const labels = [];
  if (statuses.has('mixed')) labels.push('来源检查结果不同');
  if (abnormal.some(s => clientStatuses.has(s))) labels.push('客户端文件依赖异常');
  if (abnormal.some(s => otherStatuses.has(s))) labels.push('依赖异常');
  if (statuses.has('client_unverified') || client && !view?.client_inventory_complete) labels.push('客户端文件未核验');
  if (statuses.has('ambiguous_provider')) labels.push('提供文件待核对');
  if (statuses.has('root_matches_nested_mismatch') || statuses.has('client_candidates_mixed')) labels.push('内嵌副本版本提示');
  if (statuses.has('alias_only_unverified')) labels.push('仅有别名证据');
  // The server assessment includes side in its compatibility bit. A side-only
  // rejection remains visible as policy, not as an unrelated version error.
  const reason = diagnosis.incompatible_reason ?? diagnosis.metadata_assessment?.incompatible_reason;
  if (diagnosis.compatible === false && reason !== '仅客户端模组') {
    // Older reports may only have the aggregate boolean, which includes side.
    labels.push(client && !reason ? '服务端兼容性待核对' : '服务端不兼容');
  }
  return labels;
}
const diagnosticLabel = (mod: Mod) => {
  if (!mod.diagnosis) return '未分析';
  const view = mod.dependency_relations ?? mod.diagnosis.dependency_relations;
  return diagnosisIssues(mod).join(' · ') || (view?.verification_scope === 'client_files' ? '已核对客户端文件' : '已分析');
};
const safeLink = (url?: string) => { try { const parsed = new URL(url || ''); return ['https:', 'http:'].includes(parsed.protocol) ? parsed.href : undefined; } catch { return undefined; } };
async function request<T>(url: string, method = 'GET', body?: unknown, signal?: AbortSignal): Promise<T> {
  const response = await fetch(url, { method, credentials: 'same-origin', signal, headers: { 'X-MCS-Request': '1', ...(body === undefined ? {} : { 'Content-Type': 'application/json' }) }, body: body === undefined ? undefined : JSON.stringify(body) });
  if (response.status === 204) return undefined as T;
  const value = await response.json().catch(() => null);
  if (!response.ok || !value) throw new ApiFailure(value?.message || (response.status === 401 ? '请重新登录' : '操作请求失败'), value?.error, response.status);
  return value;
}

// Only use the authenticated local asset URL already supplied by the inventory.
const ModIcon: React.FC<{ mod?: Pick<Mod, 'icon_url'>; large?: boolean }> = ({ mod, large = false }) => {
  const src = mod?.icon_url && /^\/api\/instances\/[A-Za-z0-9_-]+\/mod-assets\/[A-Za-z0-9._-]+$/.test(mod.icon_url) ? mod.icon_url : undefined;
  return <span aria-hidden="true" className={`relative flex shrink-0 items-center justify-center overflow-hidden border-2 border-black bg-[#151813] text-[#718465] ${large ? 'h-16 w-16 sm:h-24 sm:w-24' : 'h-10 w-10'}`}>
    <Package size={large ? 32 : 22} />
    {src && <img key={src} src={src} alt="" className="absolute inset-0 h-full w-full object-contain" onError={event => { event.currentTarget.style.display = 'none'; }} />}
  </span>;
};
const platformLabel = (provider: string) => provider === 'modrinth' ? 'Modrinth' : provider === 'curseforge' ? 'CurseForge' : provider;
const ModHeading: React.FC<{ mod: Mod; provider?: string }> = ({ mod, provider }) => <div className="flex items-start gap-4 sm:gap-6">
  <ModIcon mod={mod} large />
  <div className="min-w-0 flex-1">
    <div className="flex flex-wrap items-center gap-2">
      <span className="font-mono-code text-[10px] uppercase tracking-wider text-[#8e9988]">{provider ? platformLabel(provider) : mod.platforms.map(item => platformLabel(item.provider)).join(' / ') || '本地模组'}</span>
      {mod.archive_kind === 'loader_library' && (
        <span
          className="border border-[#35535c] bg-[#19262b] px-1.5 py-0.5 font-mono-code text-[10px] text-[#93d2df] cursor-help"
          title="由归档内 FMLModType 声明识别，不是普通 mods.toml 模组"
        >
          加载器运行库
        </span>
      )}
    </div>
    <h3 className="mt-2 break-words font-pixel text-base leading-relaxed text-[#e5c158] sm:text-xl">{mod.name || mod.file}</h3>
    <p className="mt-3 max-w-3xl whitespace-pre-wrap break-words text-sm leading-6 text-[#bdc7b7]">{mod.description || '该模组暂未提供摘要。'}</p>
    <div className="mt-4 flex flex-wrap gap-x-4 gap-y-1 font-mono-code text-xs text-[#96a58c]"><span>版本 {mod.version || '未声明'}</span><span>{environment(mod.environment)}</span>{servicePolicy(mod) && <span>{servicePolicy(mod)}</span>}<span>{mod.enabled ? '已启用' : '已停用'}</span></div>
  </div>
</div>;

export const ModsPanel: React.FC<Props> = ({ terrainTrip, onBackToWorld, instanceId, serverState, recoveryNeeded = false, externalPendingLocks, onExternalPendingLocksChange, onKeepMountedChange }) => {
  const base = `/api/instances/${encodeURIComponent(instanceId)}/mods`;
  const mutations = useModMutationOperations(instanceId);
  const upgrade = useUpgrade(instanceId);
  const [upgradeSource, setUpgradeSource] = useState<Mod | null>(null);
  const [seenUpgrade, setSeenUpgrade] = useState<string | null>(null);
  const [awaitingCreate, setAwaitingCreate] = useState(false);
  const [data, setData] = useState<Information | null>(null);
  const [tasks, setTasks] = useState<Tasks>({});
  const [additionsTasks, setAdditionsTasks] = useState<AdditionTask[]>([]);
  const [error, setError] = useState('');
  const [readError, setReadError] = useState('');
  const [working, setWorking] = useState(false);
  const [metadataOpen, setMetadataOpen] = useState(false);
  const [metadataError, setMetadataError] = useState('');
  const metadataSubmitting = useRef(false);

  // Single mod enable modal
  const [modAction, setModAction] = useState<{ mod: Mod; kind: 'enable'; forceReason?: string } | null>(null);
  const [modActionError, setModActionError] = useState('');
  const modSubmitting = useRef(false);

  // Cascade impact dialog for disable / delete
  const [impactAction, setImpactAction] = useState<{ file: string; modName?: string; iconUrl?: string; action: 'disable' | 'delete' } | null>(null);

  // Additions dialog state (Community download & custom upload)
  const [additionsOpen, setAdditionsOpen] = useState(false);
  const additionsOpenRef = useRef(additionsOpen);
  additionsOpenRef.current = additionsOpen;
  const [additionsMinimized, setAdditionsMinimized] = useState(false);
  const additionsMinimizedRef = useRef(additionsMinimized);
  additionsMinimizedRef.current = additionsMinimized;
  useEffect(() => {
    onKeepMountedChange?.(additionsOpen || upgrade.posting);
    return () => onKeepMountedChange?.(false);
  }, [additionsOpen, upgrade.posting, onKeepMountedChange]);
  const [initialRelease, setInitialRelease] = useState<TerrainTarget>();
  const handledTerrain = useRef<TerrainTrip | null>(null);
  const [terrainNotice, setTerrainNotice] = useState('');
  const [additionsInitialTaskId, setAdditionsInitialTaskId] = useState<string | undefined>(undefined);
  const [additionsInitialMode, setAdditionsInitialMode] = useState<'menu' | 'catalog' | 'upload' | undefined>(undefined);
  const [additionsInitialBatchId, setAdditionsInitialBatchId] = useState<string | undefined>(undefined);
  const [batchViews, setBatchViews] = useState<Record<string, { phase: string; revision: number; expires_at_ms: number }>>({});
  const batchViewsRef = useRef<Record<string, { phase: string; revision: number; expires_at_ms: number }>>({});
  const batchQueryInFlightRef = useRef(false);
  const batchCursorRef = useRef(0);
  // Pending locks indexed by instanceId to strictly prevent cross-instance lock leakage
  const [pendingLocksByInstance, setPendingLocksByInstance] = useState<Record<string, InstancePendingRequests>>({});
  const instancePendingLocks = useMemo(
    () => externalPendingLocks || pendingLocksByInstance[instanceId] || {},
    [externalPendingLocks, pendingLocksByInstance, instanceId]
  );
  const handlePendingLocksChange = useCallback(
    (locks: InstancePendingRequests) => {
      const scoped = {
        ...locks,
        instanceId,
      };
      if (onExternalPendingLocksChange) {
        onExternalPendingLocksChange(scoped);
      } else {
        setPendingLocksByInstance(prev => ({
          ...prev,
          [instanceId]: scoped,
        }));
      }
    },
    [instanceId, onExternalPendingLocksChange]
  );
  const batchQueryTicketRef = useRef(0);
  const batchUnknownCursorRef = useRef(0);
  const batchActiveCursorRef = useRef(0);
  const batchOtherCursorRef = useRef(0);

  // Disable clients batch preview
  const [previewOpen, setPreviewOpen] = useState(false);
  const [preview, setPreview] = useState<DisablePreview | null>(null);
  const [previewLoading, setPreviewLoading] = useState(false);
  const [previewError, setPreviewError] = useState('');
  const previewController = useRef<AbortController | null>(null);
  const batchSubmitting = useRef(false);

  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState('all');
  const [page, setPage] = useState(0);
  const [selected, setSelected] = useState<string | null>(null);
  const [log, setLog] = useState<string | null>(null);
  const [logMinimized, setLogMinimized] = useState(true);
  const [statusReady, setStatusReady] = useState(false);
  const [statusError, setStatusError] = useState('');
  const requestSubmitting = useRef(false);
  const pollSequence = useRef(0);
  const openLog = (task: { id: string; log_id?: string | null }) => {
    mutations.minimize();
    autoLog.current = false;
    setLog(task.log_id || task.id);
    setLogMinimized(false);
  };
  const [nowMs, setNowMs] = useState(() => Date.now());
  const epoch = useRef(0);
  const loadSequence = useRef(0);
  const autoLog = useRef(true);
  const autoLogTarget = useRef<string | null>(null);
  const wasActiveRef = useRef(false);
  const writable = ['STOPPED', 'CRASHED'].includes(serverState || '') && !recoveryNeeded;

  const allTasks = useMemo(() => {
    const list: Array<{ id: string; kind: string; status: string; phase: string; total: number; completed: number; current_file?: string | null; error?: string | null; cancel_requested?: boolean; depends_on?: string | null; log_id?: string | null; changed_files?: string[] | null; refresh_error?: string | null; plan_expires_at_ms?: number | null; community_failure?: CommunityFailure | null; batch_id?: string | null }> = [];
    if (tasks.sync) list.push(tasks.sync);
    if (tasks.diagnosis) list.push(tasks.diagnosis);
    for (const t of additionsTasks) {
      if (!list.some(item => item.id === t.id)) {
        list.push({
          id: t.id,
          kind: t.kind,
          status: t.status,
          phase: t.phase,
          total: t.total,
          completed: t.completed,
          current_file: t.current_file,
          error: t.error,
          cancel_requested: t.cancel_requested,
          log_id: t.log_id,
          changed_files: t.changed_files,
          refresh_error: t.refresh_error,
          plan_expires_at_ms: t.plan?.expires_at_ms ?? t.plan_expires_at_ms ?? null,
          community_failure: t.community_failure,
          batch_id: t.batch_id,
        });
      }
    }
    return list;
  }, [tasks, additionsTasks]);

  useEffect(() => {
    const now = Date.now();
    const futureExpiries = allTasks
      .filter(t => t.status === 'succeeded' && t.phase === 'plan_ready' && t.plan_expires_at_ms != null)
      .map(t => t.plan_expires_at_ms!)
      .filter(ms => ms > now);
    if (futureExpiries.length === 0) return;
    const earliest = Math.min(...futureExpiries);
    const timer = setTimeout(() => {
      setNowMs(Date.now());
    }, Math.max(0, earliest - Date.now() + 25));
    return () => clearTimeout(timer);
  }, [allTasks]);

  const activeTasks = useMemo(() => allTasks.filter(t => ['queued', 'running'].includes(t.status)), [allTasks]);
  const busy = upgrade.locked || !statusReady || Boolean(statusError) || activeTasks.length > 0 || !mutations.checked || Boolean(mutations.error) || mutations.operations.length > 0;
  // Load the full inventory & diagnosis report on demand
  const loadInformation = useCallback(async (signal?: AbortSignal) => {
    const current = epoch.current;
    const sequence = ++loadSequence.current;
    try {
      const information = await request<Information>(base, 'GET', undefined, signal);
      if (current !== epoch.current || signal?.aborted || sequence !== loadSequence.current) return;
      setData(information);
      setReadError('');
    } catch (err) {
      if (current === epoch.current && !signal?.aborted && sequence === loadSequence.current) {
        setReadError(err instanceof Error ? err.message : '读取模组信息失败');
      }
    }
  }, [base]);

  useEffect(() => {
    if (mutations.revision > 0) void loadInformation();
  }, [mutations.revision, loadInformation]);

  useEffect(() => {
    if (upgrade.inventoryRevision) void loadInformation();
  }, [upgrade.inventoryRevision, loadInformation]);

  // Lightweight status polling for task progress & external watcher discovery
  const pollStatus = useCallback(async (signal?: AbortSignal) => {
    const current = epoch.current;
    const sequence = ++pollSequence.current;
    try {
      const [operations, additionsResult] = await Promise.all([
        request<Tasks>(`${base}/sync`, 'GET', undefined, signal),
        request<{ tasks: AdditionTask[] }>(`${base}/additions/tasks`, 'GET', undefined, signal),
      ]);
      if (current !== epoch.current || signal?.aborted || sequence !== pollSequence.current) return;
      setStatusReady(true);
      setStatusError('');
      const now = Date.now();
      setNowMs(now);
      setTasks(operations);
      setAdditionsTasks(additionsResult?.tasks || []);

      // Controlled, bounded, starvation-free batch inquiry
      if (!batchQueryInFlightRef.current) {
        const currentRecentBatchIds = new Set(
          (additionsResult?.tasks || []).map(t => t.batch_id).filter((id): id is string => Boolean(id))
        );

        // Cache hygiene: evict batch IDs no longer in recent tasks list
        for (const cachedId of Object.keys(batchViewsRef.current)) {
          if (!currentRecentBatchIds.has(cachedId)) {
            delete batchViewsRef.current[cachedId];
          }
        }

        const allCandidateBatchIds = Array.from(currentRecentBatchIds);

        if (allCandidateBatchIds.length > 0) {
          const unknownIds = allCandidateBatchIds.filter(id => !batchViewsRef.current[id]);
          const activeIds = allCandidateBatchIds.filter(id => {
            const cached = batchViewsRef.current[id];
            return (
              cached &&
              ['resolving_metadata', 'selection_ready', 'acquiring', 'awaiting_files', 'inspecting', 'final_review'].includes(
                cached.phase
              )
            );
          });
          const otherIds = allCandidateBatchIds.filter(id => !unknownIds.includes(id) && !activeIds.includes(id));

          // Fair round-robin across categories to prevent starvation from persistent 404s
          const queryTargets: string[] = [];

          if (unknownIds.length > 0) {
            const start = batchUnknownCursorRef.current % unknownIds.length;
            const count = Math.min(2, unknownIds.length);
            for (let i = 0; i < count; i++) {
              queryTargets.push(unknownIds[(start + i) % unknownIds.length]);
            }
            batchUnknownCursorRef.current = (start + count) % unknownIds.length;
          }

          if (activeIds.length > 0) {
            const remainingQuota = 4 - queryTargets.length;
            const count = Math.min(Math.min(2, activeIds.length), remainingQuota);
            const start = batchActiveCursorRef.current % activeIds.length;
            for (let i = 0; i < count; i++) {
              queryTargets.push(activeIds[(start + i) % activeIds.length]);
            }
            batchActiveCursorRef.current = (start + count) % activeIds.length;
          }

          if (queryTargets.length < 4 && otherIds.length > 0) {
            const needed = 4 - queryTargets.length;
            const start = batchOtherCursorRef.current % otherIds.length;
            for (let i = 0; i < Math.min(needed, otherIds.length); i++) {
              queryTargets.push(otherIds[(start + i) % otherIds.length]);
            }
            batchOtherCursorRef.current = (start + needed) % otherIds.length;
          }

          if (queryTargets.length > 0) {
            batchQueryInFlightRef.current = true;
            const thisTicket = ++batchQueryTicketRef.current;
            const bqTimeoutController = new AbortController();
            const bqTimer = setTimeout(() => bqTimeoutController.abort(), 9000);
            const { signal: mergedBqSignal, cleanup: cleanupBqSignal } = createMergedSignal([signal, bqTimeoutController.signal]);

            try {
              const results = await Promise.all(
                queryTargets.map(async bId => {
                  try {
                    const b = await request<{ batch_id: string; phase: string; revision: number; expires_at_ms: number }>(
                      `${base}/additions/batches/${encodeURIComponent(bId)}`,
                      'GET',
                      undefined,
                      mergedBqSignal
                    );
                    return b;
                  } catch {
                    return null;
                  }
                })
              );

              if (current === epoch.current && !signal?.aborted && batchQueryTicketRef.current === thisTicket) {
                setBatchViews(prev => {
                  const next = { ...prev };
                  for (const b of results) {
                    if (!b) continue;
                    const existing = next[b.batch_id];
                    // Monotonic revision check: reject older responses
                    if (existing && b.revision < existing.revision) continue;
                    next[b.batch_id] = {
                      phase: b.phase,
                      revision: b.revision,
                      expires_at_ms: b.expires_at_ms,
                    };
                  }
                  batchViewsRef.current = next;
                  return next;
                });
              }
            } finally {
              clearTimeout(bqTimer);
              cleanupBqSignal();
              if (batchQueryTicketRef.current === thisTicket) {
                batchQueryInFlightRef.current = false;
              }
            }
          }
        }
      }

      if (current !== epoch.current || signal?.aborted || sequence !== pollSequence.current) return;
      if (autoLog.current) {
        const mergedList = [
          operations.sync,
          operations.diagnosis,
          ...(additionsResult?.tasks || []).map(t => ({
            id: t.id,
            kind: t.kind,
            status: t.status,
            phase: t.phase,
            total: t.total,
            completed: t.completed,
            hashed: 0,
            failed: 0,
            current_file: t.current_file,
            cancel_requested: t.cancel_requested ?? false,
            error: t.error,
            log_id: t.log_id,
            depends_on: null as string | null,
            plan_expires_at_ms: t.plan?.expires_at_ms ?? t.plan_expires_at_ms ?? null,
          })),
        ].filter(Boolean);

        let preferred = mergedList.find(task => task && (task.id === autoLogTarget.current || task.log_id === autoLogTarget.current));
        if (autoLogTarget.current && operations.diagnosis?.depends_on === autoLogTarget.current) {
          preferred = operations.diagnosis;
        } else if (!preferred && autoLogTarget.current === null) {
          preferred = mergedList.find(task => task && ['queued', 'running'].includes(task.status));
        }


        if (preferred) {
          const targetId = preferred.log_id || preferred.id;
          autoLogTarget.current = targetId;
          setLog(targetId);
        }
      }

      // Check if any active task just completed in the background
      const anyActive = (operations.sync && active(operations.sync)) ||
                        (operations.diagnosis && active(operations.diagnosis)) ||
                        (additionsResult?.tasks || []).some(t => ['queued', 'running'].includes(t.status));
      if (wasActiveRef.current && !anyActive) {
        // Task completed! Refresh the full inventory report now
        void loadInformation();
      }
      wasActiveRef.current = Boolean(anyActive);
    } catch (error) {
      if (current === epoch.current && !signal?.aborted && sequence === pollSequence.current) {
        setStatusError(error instanceof Error ? `任务状态读取失败：${error.message}` : '任务状态读取失败，请稍后重试');
      }
      throw error;
    }
  }, [base, loadInformation]);

  const load = useCallback(async (signal?: AbortSignal) => {
    await Promise.all([loadInformation(signal), pollStatus(signal)]);
  }, [loadInformation, pollStatus]);

  useEffect(() => {
    epoch.current += 1;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    let consecutiveErrors = 0;
    wasActiveRef.current = false;
    setLogMinimized(true); setAdditionsMinimized(false); setStatusReady(false); setStatusError(''); requestSubmitting.current = false;
    setMetadataOpen(false); setMetadataError(''); metadataSubmitting.current = false;
    setModAction(null); setModActionError(''); modSubmitting.current = false;
    setImpactAction(null);
    setAdditionsOpen(false); setAdditionsInitialTaskId(undefined); setAdditionsInitialMode(undefined); setAdditionsInitialBatchId(undefined);
    batchViewsRef.current = {}; batchCursorRef.current = 0; batchQueryInFlightRef.current = false; setBatchViews({});
    previewController.current?.abort(); setPreviewOpen(false); setPreview(null); setPreviewLoading(false); setPreviewError(''); batchSubmitting.current = false;
    setReadError(''); autoLog.current = true; autoLogTarget.current = null; setData(null); setTasks({}); setAdditionsTasks([]); setError(''); setSelected(null); setLog(null); setQuery(''); setFilter('all'); setPage(0); setWorking(false);

    // Initial full inventory load
    void loadInformation(controller.signal);

    const poll = async () => {
      try {
        await pollStatus(controller.signal);
        consecutiveErrors = 0;
      } catch (error) {
        consecutiveErrors++;
        if (!controller.signal.aborted && consecutiveErrors > 2) {
          setReadError(error instanceof Error ? error.message : '状态轮询异常');
        }
      }
      if (!controller.signal.aborted) {
        const interval = document.hidden ? 10000 : (consecutiveErrors > 2 ? 6000 : 2500);
        timer = setTimeout(poll, interval);
      }
    };
    void poll();
    return () => { epoch.current += 1; controller.abort(); previewController.current?.abort(); clearTimeout(timer); };
  }, [loadInformation, pollStatus]);

  const act = async (path: string, method = 'POST', body: unknown = {}, after?: (result: any) => void) => {
    if (requestSubmitting.current || working || !statusReady || statusError || upgrade.locked) return;
    requestSubmitting.current = true;
    const current = epoch.current;
    setWorking(true); setError('');
    try {
      const result = await request<any>(`${base}${path}`, method, method === 'DELETE' ? undefined : body);
      if (current !== epoch.current) return;
      after?.(result);
      if ((result?.id || result?.log_id) && !path.endsWith('/cancel')) {
        autoLog.current = true; setLogMinimized(false);
        autoLogTarget.current = result.log_id || result.id;
        setLog(autoLogTarget.current);
      }
      await load();
    } catch (error) { if (current === epoch.current) { setError(error instanceof Error ? error.message : '操作失败'); void load().catch(() => {}); } }
    finally { if (current === epoch.current) { requestSubmitting.current = false; setWorking(false); } }
  };

  const closePreview = () => {
    if (batchSubmitting.current) return;
    previewController.current?.abort(); setPreviewOpen(false); setPreview(null); setPreviewLoading(false);
  };

  const fetchPreview = async () => {
    if (batchSubmitting.current || working || busy || !writable || !data?.diagnostic?.operation_id || !data.diagnostic.candidates.length) return;
    const current = epoch.current;
    previewController.current?.abort();
    const controller = new AbortController(); previewController.current = controller;
    setPreviewOpen(true); setPreview(null); setPreviewError(''); setPreviewLoading(true);
    try {
      const plan = await request<DisablePreview>(`${base}/disable-clients/preview`, 'GET', undefined, controller.signal);
      if (controller.signal.aborted || current !== epoch.current) return;
      if (!plan.confirmation_token || !plan.report_id || !Array.isArray(plan.files) || plan.files.length !== plan.total_count || plan.candidate_count + plan.cascade_count !== plan.total_count || plan.files.some(item => !item.file || !['client_candidate', 'mandatory_dependency'].includes(item.reason) || !Array.isArray(item.causes))) throw new Error('服务器返回的停用清单不完整，请重新获取');
      setPreview(plan);
    } catch (error) {
      if (controller.signal.aborted || current !== epoch.current) return;
      setPreview(null); setPreviewError(`${error instanceof Error ? error.message : '读取停用清单失败'}${error instanceof ApiFailure && error.status === 409 ? '。依赖分析或文件状态已变化；如报告不支持预览，请关闭并重新分析模组依赖。' : ''}`);
    } finally {
      if (!controller.signal.aborted && current === epoch.current) setPreviewLoading(false);
    }
  };

  const submitPreview = async () => {
    if (!preview || !preview.confirmation_token || !preview.total_count || batchSubmitting.current || previewLoading || working || busy || !writable || !data?.diagnostic?.operation_id || !data.diagnostic.candidates.length) return;
    const current = epoch.current;
    batchSubmitting.current = true; setWorking(true); setPreviewError('');
    try {
      const result = await request<{ log_id?: string; id?: string; unified_operation_id?: string }>(`${base}/disable-clients`, 'POST', { confirmation_token: preview.confirmation_token });
      if (current !== epoch.current) return;
      setPreviewOpen(false); setPreview(null);
      showMutationResult(result);
      await load().catch(error => { if (current === epoch.current) setReadError(error instanceof Error ? error.message : '刷新失败'); });
    } catch (error) {
      if (current !== epoch.current) return;
      setPreview(null);
      setPreviewError(`${error instanceof Error ? error.message : '停用失败'}。${error instanceof ApiFailure && error.status === 409 ? '计划已过期或依赖分析不可用，请重新获取清单；必要时先重新分析模组依赖。' : '请重新获取实际清单，再次确认后才能提交。'}`);
      void load().catch(() => {});
    } finally {
      if (current === epoch.current) { batchSubmitting.current = false; setWorking(false); }
    }
  };

  const openModAction = (mod: Mod, kind: 'enable' | 'disable' | 'delete') => {
    if (kind === 'disable' || kind === 'delete') {
      setImpactAction({
        file: mod.file,
        modName: mod.name,
        iconUrl: mod.icon_url,
        action: kind,
      });
      return;
    }
    setModActionError('');
    setModAction({ mod, kind });
  };

  const openAdditionsWithTask = (taskId: string) => {
    if (upgrade.locked) return;
    setLogMinimized(true);
    mutations.minimize();
    if (additionsOpen) { setAdditionsMinimized(false); return; }
    setAdditionsMinimized(false);
    setAdditionsInitialBatchId(undefined);
    setAdditionsInitialTaskId(taskId);
    setAdditionsInitialMode(undefined);
    setAdditionsOpen(true);
  };

  const openAdditionsWithBatch = (batchId: string) => {
    if (upgrade.locked) return;
    setLogMinimized(true);
    mutations.minimize();
    if (additionsOpen) { setAdditionsMinimized(false); return; }
    setAdditionsMinimized(false);
    setAdditionsInitialTaskId(undefined);
    setAdditionsInitialMode(undefined);
    setAdditionsInitialBatchId(batchId);
    setAdditionsOpen(true);
  };

  const actionMod = data?.mods.find(mod => mod.file === modAction?.mod.file);
  const actionStale = !!modAction && (!actionMod || actionMod.enabled !== modAction.mod.enabled || actionMod.hashes.sha1 !== modAction.mod.hashes.sha1 || actionMod.hashes.sha512 !== modAction.mod.hashes.sha512);

  const submitModAction = async () => {
    if (!modAction || modSubmitting.current || working || busy || !writable || actionStale || !actionMod || !actionMod.toggleable) return;
    const current = epoch.current;
    const { mod, kind, forceReason } = modAction;
    modSubmitting.current = true; setWorking(true); setModActionError('');
    try {
      const result = await request<{ file?: string; log_id?: string; unified_operation_id?: string }>(`${base}/${encodeURIComponent(mod.file)}/enable`, 'POST', forceReason ? { force: true } : {});
      if (current !== epoch.current) return;
      setModAction(null);
      if (selected === mod.file) setSelected(result?.file || null);
      showMutationResult(result);
      await load().catch(error => { if (current === epoch.current) setReadError(error instanceof Error ? error.message : '刷新失败'); });
    } catch (error) {
      if (current !== epoch.current) return;
      if (error instanceof ApiFailure && error.code === 'force_required') {
        setModAction({ mod, kind, forceReason: error.message });
      } else if (error instanceof ApiFailure && (error.status === 409 || error.status === 410)) {
        setModAction(null);
        setError('模组文件或依赖状态已变化，本次操作已失效，请重新核对模组状态。');
      } else {
        setModActionError(`${error instanceof Error ? error.message : '操作失败'}。如文件或状态已变化，请关闭对话框并刷新列表后重新确认。`);
        if (forceReason) setModAction({ mod, kind });
      }
      void load().catch(() => {});
    } finally {
      if (current === epoch.current) { modSubmitting.current = false; setWorking(false); }
    }
  };

  const clearMetadata = async () => {
    if (metadataSubmitting.current || working || busy) return;
    const current = epoch.current;
    metadataSubmitting.current = true; setWorking(true); setMetadataError('');
    try {
      const result = await request<{ log_id?: string; unified_operation_id?: string }>(`${base}/metadata`, 'DELETE');
      if (current !== epoch.current) return;
      setMetadataOpen(false); setSelected(null); setLog(null); setData(null);
      showMutationResult(result);
      await load();
    } catch (error) {
      if (current === epoch.current) setMetadataError(error instanceof Error ? error.message : '清理失败，请重试');
    } finally {
      if (current === epoch.current) { metadataSubmitting.current = false; setWorking(false); }
    }
  };

  const duplicateByFile = useMemo(() => indexDuplicateGroups(data?.diagnostic?.duplicate_groups), [data?.diagnostic]);
  const rows = useMemo(() => (data?.mods || []).filter(mod => {
    const text = `${mod.name || ''} ${mod.file} ${mod.mod_id || ''}`.toLowerCase();
    return text.includes(query.toLowerCase()) && (filter === 'all' || filter === 'enabled' && mod.enabled || filter === 'disabled' && !mod.enabled || filter === 'problems' && (duplicateByFile.get(mod.file)?.some(g => g.enabled_count > 1) || mod.diagnosis && (diagnosisIssues(mod).length > 0 || mod.diagnosis.metadata_assessment?.auto_disable || mod.diagnosis.metadata_assessment?.filter_deferred)));
  }).sort((a, b) => (a.name || a.file).localeCompare(b.name || b.file)), [data, query, filter, duplicateByFile]);

  useEffect(() => { setPage(0); }, [query, filter]);
  const pages = Math.max(1, Math.ceil(rows.length / 50));
  const visible = rows.slice(Math.min(page, pages - 1) * 50, (Math.min(page, pages - 1) + 1) * 50);
  const detail = data?.mods.find(mod => mod.file === selected);
  const candidates = data?.diagnostic?.candidates || [];
  const hasDiagnostic = !!data?.diagnostic?.operation_id;
  const disableClientsReason = !hasDiagnostic ? '请先完成依赖分析，再预览停用清单' : working || busy ? '请等待当前任务完成' : !writable ? recoveryNeeded ? '请先解决实例恢复状态' : '请先停止实例' : !candidates.length ? '依赖分析未发现可停用的客户端模组' : '';
  const selectedTask = allTasks.find(task => task.id === log || task.log_id === log);
  // Only real in-flight work or server-backed user decisions replace actions.
  // Failed/interrupted history and refresh warnings must not trap "添加模组".
  const needsAttention = (task: typeof allTasks[number]) =>
    active(task)
    || isTaskPlanReady(task, nowMs)
    || Boolean(task.batch_id && ['resolving_metadata', 'selection_ready', 'acquiring', 'awaiting_files', 'inspecting', 'final_review'].includes(batchViews[task.batch_id]?.phase ?? task.phase))
    || Boolean(task.batch_id && (instancePendingLocks.postBatchId === task.batch_id || instancePendingLocks.cancelBatchId === task.batch_id))
    || (recoveryNeeded && task.phase === 'recovery_required');
  const actionableTasks = allTasks.filter(needsAttention).sort((a, b) => Number(active(b)) - Number(active(a))).filter((task, index, items) =>
    !task.batch_id || items.findIndex(item => item.batch_id === task.batch_id) === index
  );
  const visibleTasks = selectedTask ? [selectedTask] : [];
  const diagnosisTask = tasks.diagnosis && active(tasks.diagnosis) ? tasks.diagnosis : undefined;
  const syncTask = tasks.sync && active(tasks.sync) ? tasks.sync : undefined;
  const additionTask = actionableTasks.find(task => ['community_prepare', 'upload_inspect', 'community_batch', 'install'].includes(task.kind) && task.phase !== 'recovery_required');
  const pendingAddition = Boolean(instancePendingLocks.postRequestId || instancePendingLocks.cancelRequestId);
  const pendingAdditionBatch = instancePendingLocks.postBatchId || instancePendingLocks.cancelBatchId;
  const otherActionableTasks = actionableTasks.filter(task => task.id !== diagnosisTask?.id && task.id !== syncTask?.id && task.id !== additionTask?.id);
  const logHasActionEntry = Boolean(selectedTask && actionableTasks.some(task => task.id === selectedTask.id))
    || mutations.operations.some(operation => operation.logs.some(reference => reference.kind === 'scan' && reference.id === log))
    || Boolean(mutations.selected?.operation.logs.some(reference => reference.kind === 'scan' && reference.id === log));
  const openMutation = (id: string) => {
    if (mutations.details[id]?.operation.logs.some(reference => reference.kind === 'scan' && reference.id === log)) {
      autoLog.current = false; setLog(null);
    }
    setLogMinimized(true);
    mutations.open(id);
  };
  const showMutationResult = (result?: { unified_operation_id?: string; log_id?: string; id?: string }) => {
    if (result?.unified_operation_id) {
      autoLog.current = false; setLog(null);
      openMutation(result.unified_operation_id);
    } else if (result?.log_id || result?.id) {
      openLog({ id: result.log_id || result.id! });
    }
    mutations.reload();
  };
  const mutationForFile = (file: string, kinds: string[]) => mutations.operations.find(operation =>
    kinds.includes(operation.kind) && mutationFiles(mutations.details[operation.id]).includes(file)
  );
  const unboundMutations = mutations.operations.filter(operation => {
    if (operation.kind === 'mod_metadata_clear') return false;
    const files = mutationFiles(mutations.details[operation.id]);
    return !visible.some(mod => files.includes(mod.file));
  });
  const metadataMutation = mutations.operations.find(operation => operation.kind === 'mod_metadata_clear');
  const mutationDialogVisible = Boolean(mutations.selectedId && !mutations.minimized && (!additionsOpen || additionsMinimized));

  const mcVersion = data?.mc_version || '';
  const loader = data?.loader || '';
  const rawLoader = loader.toLowerCase().trim();
  const isSupportedLoader = ['fabric', 'forge', 'neoforge'].includes(rawLoader);
  const unsupportedLoaderReason = !rawLoader
    ? '当前实例未配置或未读取到模组加载器，无法安装模组'
    : rawLoader === 'vanilla'
    ? '当前实例为原生 Minecraft（无模组加载器），不支持安装模组；请先切换为 Fabric、NeoForge 等模组加载器'
    : `当前实例加载器「${loader}」不受模组管理支持（仅支持 Fabric、Forge、NeoForge）`;

  const addDisabled = working || busy || !writable || !isSupportedLoader;
  const upgradeDisabled = addDisabled || !!additionTask || pendingAddition || additionsOpen;
  const liveUpgrade = isLive(upgrade.view);
  useEffect(() => { if (upgrade.view && (upgrade.open || liveUpgrade)) setSeenUpgrade(upgrade.view.id); }, [upgrade.view?.id, upgrade.open, liveUpgrade]);
  const addTitle = liveUpgrade ? '请先结束模组升级' : !writable
    ? (recoveryNeeded ? '需先解决实例恢复状态' : '需先停止实例')
    : !isSupportedLoader
    ? unsupportedLoaderReason
    : undefined;

  // The world tab hands a selection to this owner, never to a second wizard.
  useEffect(() => {
    if (!terrainTrip || handledTerrain.current === terrainTrip || !upgrade.checked) return;
    if (liveUpgrade) { handledTerrain.current = terrainTrip; setTerrainNotice('请先结束模组升级'); return; }
    if (!additionsOpen && !pendingAddition && (!statusReady || !mutations.checked || !data)) return;
    handledTerrain.current = terrainTrip;
    setTerrainNotice('');
    if (additionsOpen) { setAdditionsMinimized(false); return; }
    if (additionTask) { openLog(additionTask); return; }
    if (!pendingAddition && (addDisabled || !terrainTrip.target)) {
      setTerrainNotice(addTitle || '当前无法添加模组'); return;
    }
    setInitialRelease(pendingAddition ? undefined : terrainTrip.target);
    setAdditionsInitialTaskId(undefined); setAdditionsInitialMode(undefined);
    setAdditionsInitialBatchId(pendingAddition ? pendingAdditionBatch || undefined : undefined);
    setAdditionsMinimized(false); setAdditionsOpen(true);
  }, [terrainTrip, additionsOpen, pendingAddition, statusReady, mutations.checked, data, additionTask, addDisabled, addTitle, pendingAdditionBatch, liveUpgrade, upgrade.checked]);
  const openAdditionsWithUpload = () => {
    if (upgrade.locked) return;
    if (additionsOpen) { setAdditionsMinimized(false); return; }
    if (addDisabled) return;
    setAdditionsMinimized(false);
    setAdditionsInitialBatchId(undefined);
    setAdditionsInitialTaskId(undefined);
    setAdditionsInitialMode('upload');
    setAdditionsOpen(true);
  };

  return <section className="mc-panel space-y-4 p-4 sm:p-5">
    <header className="ui-page-header -mx-4 -mt-4 sm:-mx-5 sm:-mt-5">
      <div className="min-w-0">
        <h2 className="ui-panel-title"><Package size={20} aria-hidden="true" />模组管理</h2>
      </div>
      <div className="flex flex-wrap items-center gap-2">
        {terrainTrip && <>{terrainNotice && <small role="status">{terrainNotice}</small>}<button className="ui-btn" onClick={onBackToWorld}>返回地形地图</button></>}
        {upgrade.creating && <button className={button} onClick={() => upgrade.setOpen(true)}><Loader2 size={16} className="animate-spin" />正在创建升级</button>}
        {!upgrade.creating && upgrade.view && (liveUpgrade || seenUpgrade === upgrade.view.id || upgrade.open) && <button type="button" className={button} onClick={() => { setSeenUpgrade(upgrade.view!.id); upgrade.setOpen(true); setLogMinimized(true); mutations.minimize(); }}><Download size={16} aria-hidden="true" />{liveUpgrade ? '继续升级' : '升级结果'} · {data?.mods.find(m => m.file === upgrade.view!.file)?.name || upgrade.view.file} · {upgradePhases[upgrade.view.phase]}</button>}
        {/* Single "新增模组" button */}
        <button
          type="button"
          className="mc-btn ui-btn mc-btn-green"
          disabled={upgrade.locked || (!additionsOpen && !additionTask && !pendingAddition && addDisabled)}
          title={upgrade.statusError || (liveUpgrade ? '请先结束模组升级' : undefined) || (additionsOpen || additionTask || pendingAddition ? '重新打开模组任务' : addTitle)}
          onClick={() => {
            if (additionsOpen) { setAdditionsMinimized(false); return; }
            if (additionTask) { openLog(additionTask); return; }
            if (pendingAddition) {
              setAdditionsMinimized(false);
              setAdditionsInitialTaskId(undefined);
              setAdditionsInitialMode(undefined);
              setAdditionsInitialBatchId(pendingAdditionBatch || undefined);
              setAdditionsOpen(true);
              return;
            }
            if (addDisabled) return;
            setAdditionsMinimized(false);
            setAdditionsInitialBatchId(undefined);
            setAdditionsInitialTaskId(undefined);
            setAdditionsInitialMode(undefined);
            setAdditionsOpen(true);
          }}
        >
          <Plus size={16} aria-hidden="true" />
          添加模组{additionsOpen ? ' · 继续' : additionTask ? (active(additionTask) ? ' · 进行中' : ' · 待处理') : pendingAddition ? ' · 待核实' : ''}
        </button>

        <button type="button" className={button} disabled={!diagnosisTask && (working || busy)} title={diagnosisTask ? '重新打开检查日志' : '自动补齐必要信息并检查依赖，不改动模组文件'} onClick={() => diagnosisTask ? openLog(diagnosisTask) : void act('/diagnostics')}><FileSearch size={16} aria-hidden="true" />检查模组{diagnosisTask ? ' · 进行中' : ''}</button>
        <button type="button" className={button} disabled={!syncTask && (working || busy)} title={syncTask ? '重新打开同步日志' : '仅更新模组信息，不改动模组文件'} onClick={() => syncTask ? openLog(syncTask) : void act('/sync')}><RefreshCw size={16} aria-hidden="true" />更新模组信息{syncTask ? ' · 进行中' : ''}</button>
        {otherActionableTasks.map(task => <button key={task.id} type="button" className={button} onClick={() => openLog(task)}>{taskKindLabel(task.kind)} · 待处理</button>)}
        {log && logMinimized && !logHasActionEntry && <button type="button" className={button} onClick={() => setLogMinimized(false)}>查看模组操作日志</button>}
        <button type="button" className={button} disabled={!metadataMutation && (working || busy)} title={metadataMutation ? '查看正在执行的缓存清理' : '清除识别缓存，不删除模组文件；通常无需手动清理'} onClick={() => { if (metadataMutation) { openMutation(metadataMutation.id); return; } setMetadataError(''); setMetadataOpen(true); }}><Broom size={16} aria-hidden="true" />清除缓存{metadataMutation ? ` · ${operationStatusMeta(metadataMutation.status).label}` : ''}</button>
        {unboundMutations.map(operation => <button key={operation.id} type="button" className={button} onClick={() => openMutation(operation.id)}>{operationKindLabel(operation.kind)} · {operationStatusMeta(operation.status).label}</button>)}
        {mutations.selectedId && mutations.minimized && !mutations.operations.some(operation => operation.id === mutations.selectedId) && <button type="button" className={button} onClick={() => openMutation(mutations.selectedId!)}>查看模组写操作结果</button>}
      </div>
    </header>

    {!hasDiagnostic && <p className="text-xs text-[#8e9988]">尚无依赖检查结果。点击“检查模组”即可自动完成必要检查。</p>}
    {candidates.length > 0 && <div className="flex flex-wrap items-center justify-between gap-2 border border-[#46543b] bg-[#1a2017] p-3 text-xs">
      <span className="text-[#bdc7b7]">发现 {candidates.length} 个建议停用的客户端模组，操作前会核对受影响的依赖。</span>
      <button type="button" className={button} disabled={!!disableClientsReason} title={disableClientsReason || undefined} onClick={() => void fetchPreview()}>查看建议</button>
    </div>}
    {!writable && <div className="text-xs text-[#86947d]">{recoveryNeeded ? '需先解决实例恢复状态' : '实例运行中，文件修改已锁定'}</div>}
    {(error || readError) && <div role="alert" className="flex items-start gap-2 border-2 border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a]"><AlertCircle size={15} className="shrink-0" />{error || readError}</div>}
    {statusError && <p role="alert" className="text-xs text-[#edb49a]">{statusError}。已保留上次任务状态，状态核实前不会提交新任务。</p>}
    {upgrade.statusError && <p role="alert" className="flex flex-wrap items-center gap-2 text-xs text-[#edb49a]">{upgrade.statusError}<button className="ui-btn ui-btn-sm" onClick={() => void upgrade.refresh()}>重新核对</button></p>}
    {mutations.error && <p role="alert" className="text-xs text-[#edb49a]">模组写操作状态读取失败：{mutations.error}。状态核实前不会提交新操作。</p>}

    {mutations.selectedId && <WorkspaceDialog
      title="模组写操作详情与日志"
      wide
      hidden={!mutationDialogVisible}
      onMinimize={mutations.minimize}
      onClose={mutations.close}
    >
      {mutationDialogVisible && <OperationDetailView
        instanceId={instanceId}
        serverState={serverState || ''}
        detail={mutations.selected}
        loading={!mutations.selected && !mutations.error}
        error={mutations.error}
        onRefresh={mutations.reload}
        onDeleted={mutations.close}
      />}
    </WorkspaceDialog>}

    {log && (
      <WorkspaceDialog
        title="模组任务日志"
        wide
        hidden={logMinimized || mutationDialogVisible || (additionsOpen && !additionsMinimized)}
        onMinimize={() => setLogMinimized(true)}
        onClose={() => {
          setLogMinimized(true);
          autoLog.current = false; setLog(null);
        }}
      >
      <div className="space-y-3">
        {statusError && <p role="alert" className="text-xs text-[#edb49a]">{statusError}。任务状态暂未核实。</p>}
        {error && <p role="alert" className="text-xs text-[#edb49a]">{error}</p>}
        {visibleTasks.map(task => {
          const isActiveTask = ['queued', 'running'].includes(task.status);
          const isPlanReady = isTaskPlanReady(task, nowMs);
          const isStalePlan = task.status === 'succeeded' && (task.phase === 'plan_expired' || task.phase === 'plan_unavailable' || task.phase === 'plan_cancelled' || (task.phase === 'plan_ready' && !isPlanReady));
          const isPhaseWaitingOrVerifying = ['waiting_sync', 'waiting_mod_scan', 'draining_mod_scan', 'verifying_inventory'].includes(task.phase);
          const currentFile = isActiveTask && !isPhaseWaitingOrVerifying && task.current_file ? task.current_file : '';
          const detailText = !isActiveTask
            ? ''
            : task.phase === 'waiting_sync'
            ? '等待前置同步结束'
            : task.phase === 'draining_mod_scan' || (task.cancel_requested && task.phase === 'waiting_mod_scan')
            ? '正在结束准备，等待扫描完成'
            : task.phase === 'waiting_mod_scan'
            ? '等待前置模组扫描与分析完成'
            : task.phase === 'verifying_inventory'
            ? '正在重新核对本地模组文件清单'
            : currentFile;

          return (
          <div key={task.id} className="min-w-64 flex-1 mc-panel-sub p-3">
            <div className="flex items-center justify-between gap-3 text-xs">
              <div className="flex min-w-0 items-center gap-2 text-[#b6caaa]">
                {isActiveTask ? (
                  <Loader2 size={14} className="animate-spin text-[#87cf69]" />
                ) : task.status === 'succeeded' && !isStalePlan ? (
                  <CheckCircle2 size={14} className="text-[#87cf69]" />
                ) : (
                  <AlertCircle size={14} className="text-[#edb49a]" />
                )}
                <span className="truncate font-medium">
                  {taskKindLabel(task.kind)} · {taskPhaseSummary(task, nowMs)}
                </span>
              </div>
              <div className="flex items-center gap-2 shrink-0">
                {task.batch_id && (
                  (() => {
                    const bp = batchViews[task.batch_id]?.phase;
                    if (bp === 'selection_ready') {
                      return (
                        <button
                          type="button"
                          className="mc-btn mc-btn-green !px-2 !py-0.5 !text-[10px] font-bold"
                          onClick={() => openAdditionsWithBatch(task.batch_id!)}
                        >
                          选择前置模组
                        </button>
                      );
                    }
                    if (bp === 'awaiting_files') {
                      return (
                        <button
                          type="button"
                          className="mc-btn mc-btn-green !px-2 !py-0.5 !text-[10px] font-bold"
                          onClick={() => openAdditionsWithBatch(task.batch_id!)}
                        >
                          补齐文件
                        </button>
                      );
                    }
                    if (bp === 'final_review') {
                      return (
                        <button
                          type="button"
                          className="mc-btn mc-btn-green !px-2 !py-0.5 !text-[10px] font-bold"
                          onClick={() => openAdditionsWithBatch(task.batch_id!)}
                        >
                          确认安装
                        </button>
                      );
                    }
                    if (bp === 'submitted' || bp === 'completed' || bp === 'cancelled') {
                      return null;
                    }
                    return (
                      <button
                        type="button"
                        className="mc-btn mc-btn-gray !px-2 !py-0.5 !text-[10px] text-[#b6caaa]"
                        onClick={() => openAdditionsWithBatch(task.batch_id!)}
                      >
                        查看进度
                      </button>
                    );
                  })()
                )}
                {!task.batch_id && isPlanReady && (
                  <button
                    type="button"
                    className="mc-btn mc-btn-green !px-2 !py-0.5 !text-[10px] font-bold"
                    onClick={() => openAdditionsWithTask(task.id)}
                  >
                    确认安装
                  </button>
                )}
                {isActiveTask && (
                  <button
                    type="button"
                    disabled={working || !statusReady || Boolean(statusError) || task.cancel_requested || ['publishing', 'saving', 'draining_mod_scan'].includes(task.phase)}
                    className={button}
                    onClick={() => {
                      if (task.kind === 'sync' || task.kind === 'diagnosis') {
                        void act(`/operations/${encodeURIComponent(task.id)}/cancel`);
                      } else {
                        void act(`/additions/tasks/${encodeURIComponent(task.id)}/cancel`);
                      }
                    }}
                  >
                    取消
                  </button>
                )}
              </div>
            </div>
            {isActiveTask && (
              <>
                <div className="mt-2 h-1 overflow-hidden rounded bg-[#293225]">
                  <div
                    className="h-full bg-[#80bf62] transition-all"
                    style={{
                      width: `${task.total ? Math.min(100, Math.round((task.completed / task.total) * 100)) : 0}%`,
                    }}
                  />
                </div>
                <div className="mt-2 flex gap-3 text-[11px] text-[#8c9c83]">
                  <span>{task.completed} / {task.total}</span>
                  <span className="truncate" title={currentFile || undefined}>
                    {detailText}
                  </span>
                </div>
              </>
            )}
            {task.kind === 'community_prepare' && task.status === 'failed' && task.community_failure && (() => {
              const cf = task.community_failure;
              if (!isCommunityManualDownloadEligible(cf)) {
                return null;
              }
              const trustedProjectUrl = cf.manual_download?.project_url
                ? isTrustedOfficialWebUrl(cf.provider, cf.manual_download.project_url)
                : null;
              return (
                <div className="mt-2 space-y-1.5 border border-[#593d31] bg-[#211713] p-2.5 text-xs">
                  <div className="flex flex-wrap items-center justify-between gap-1.5">
                    <span className="font-bold text-[#e5aa95]">
                      {getCommunityFailureLabel(cf.code)}
                    </span>
                    <div className="flex items-center gap-2">
                      {trustedProjectUrl ? (
                        <a
                          href={trustedProjectUrl}
                          target="_blank"
                          rel="noopener noreferrer"
                          className="inline-flex items-center gap-1 text-[11px] text-[#87cf69] hover:underline"
                        >
                          <ExternalLink size={11} />
                          <span>官方项目页</span>
                        </a>
                      ) : (
                        <span className="text-[10px] text-[#8e9988]">暂无直达链接</span>
                      )}
                      <button
                        type="button"
                        disabled={addDisabled || additionsOpen}
                        title={addDisabled ? addTitle : additionsOpen ? '添加模组窗口已打开' : undefined}
                        onClick={openAdditionsWithUpload}
                        className="mc-btn mc-btn-green !px-2 !py-0.5 !text-[10px] font-bold disabled:opacity-50 disabled:cursor-not-allowed"
                      >
                        上传文件
                      </button>
                    </div>
                  </div>
                  <div className="space-y-0.5 font-mono-code text-[10px] text-[#bda79e]">
                    {cf.file_name && <div>文件：{cf.file_name}</div>}
                    <div>版本：{cf.version_id}</div>
                    {(mcVersion || loader) && <div>环境：MC {mcVersion || '未知'} · {loader || '通用'}</div>}
                  </div>
                </div>
              );
            })()}
            {task.error && <div className="mt-2 text-xs text-[#deae95]">{task.error}</div>}
            {task.changed_files && task.changed_files.length > 0 && (
              <div className="mt-2 text-xs text-[#d6b893]">
                已实际改动文件：{task.changed_files.join('、')}
              </div>
            )}
            {task.refresh_error && (
              <div className="mt-2 text-xs text-[#e5c158]">
                ⚠️ 模组变动已写入，但后续依赖分析异常：{task.refresh_error}（可稍后点击“检查模组”，不要重复安装）
              </div>
            )}
          </div>
          );
        })}
        {!logMinimized && !mutationDialogVisible && (!additionsOpen || additionsMinimized) && <OperationLog instanceId={instanceId} logId={selectedTask?.phase === 'waiting_sync' && selectedTask.depends_on ? selectedTask.depends_on : log} live={active(selectedTask)} />}
      </div>
      </WorkspaceDialog>
    )}

        <div className="mt-1 text-xs text-[#8e9988]">
          模组文件 {data?.counts.total ?? '—'}
          {(data?.counts.pending || 0) > 0 && <span className="ml-3 text-[#c3ba84]">信息待完善 {data!.counts.pending}</span>}
          {mcVersion && <span className="ml-3 font-mono-code text-[#96a58c]">MC {mcVersion} · {loader}</span>}
        </div>
    <div className="flex flex-wrap items-center gap-3"><label className="flex flex-1 items-center gap-2 border-2 border-[#46543b] bg-[#12170f] px-3 py-2 text-[#87997b]"><Search size={14} /><input aria-label="搜索模组" value={query} onChange={event => setQuery(event.target.value)} placeholder="搜索名称、文件或 ID" className="w-full bg-transparent text-xs text-[#c4d2bd] outline-none" /></label><select aria-label="筛选模组" value={filter} onChange={event => setFilter(event.target.value)} className="border-2 border-[#46543b] bg-[#12170f] px-3 py-2 text-xs text-[#b4c5aa]"><option value="all">全部</option><option value="enabled">已启用</option><option value="disabled">已停用</option><option value="problems">依赖分析问题</option></select></div>
    {!data ? <div className="p-10 text-center text-sm text-[#86947b]">正在读取…</div> : !rows.length ? <div className="border-2 border-dashed border-[#46543b] p-10 text-center text-sm text-[#86947b]">{data.counts.pending ? '等待同步模组信息' : data.counts.total ? '没有匹配的模组' : '暂无模组文件'}</div> : (
      <div className="overflow-x-auto border-2 border-black">
        <table className="w-full text-left text-xs">
          <thead className="bg-[#1a1e18] text-[#8ea083]"><tr><th className="p-3">模组</th><th className="p-3">状态</th><th className="p-3">环境</th><th className="p-3">依赖分析</th><th className="p-3 text-right">操作</th></tr></thead>
          <tbody>{visible.map(mod => {
            const lockedReason = working || busy ? '请等待当前任务完成' : !writable ? recoveryNeeded ? '需先解决实例恢复状态' : '需先停止实例' : '';
            const toggleMutation = mutationForFile(mod.file, ['mod_enable', 'mod_disable', 'mod_impact_disable', 'mod_disable_clients']);
            const deleteMutation = mutationForFile(mod.file, ['mod_delete', 'mod_impact_delete']);
            const toggleLabel = mod.enabled ? '停用' : '启用';
            return <tr key={mod.file} className="border-t border-black hover:bg-[#1a1e18]/70">
              <td className="max-w-sm p-3">
                <button type="button" className="group flex w-full items-center gap-3 text-left focus-visible:outline-2 focus-visible:outline-[#87cf69]" aria-label={`查看 ${mod.name || mod.file} 的详细介绍与依赖分析`} title="点击查看详细介绍与依赖分析" onClick={() => setSelected(mod.file)}>
                  <ModIcon mod={mod} />
                  <span className="min-w-0">
                    <span className="block truncate font-medium text-[#cad8c2] group-hover:text-[#d9edcf]">{mod.name || mod.file}{mod.is_bridge && <span className="ml-2 text-[10px] text-[#84b66d]">托管 Bridge</span>}{mod.archive_kind === 'loader_library' && <span className="ml-2 border border-[#35535c] bg-[#19262b] px-1.5 py-0.2 font-mono-code text-[10px] text-[#93d2df] cursor-help" title="由归档内 FMLModType 声明识别，不是普通 mods.toml 模组">加载器运行库</span>}</span>
                    <span className="mt-1 block truncate text-[10px] text-[#7b8a72]" title={mod.file}>{mod.file}{mod.version ? ` · ${mod.version}` : ''}</span>
                  </span>
                </button>
              </td>
              <td className="p-3"><span className={mod.enabled ? 'text-[#94c77c]' : 'text-[#87917e]'}>{mod.enabled ? '已启用' : '已停用'}</span></td>
              <td className="p-3 text-[#9cae91]">{environment(mod.environment)}{servicePolicy(mod) && <span className="mt-1 block text-[11px] text-[#d9bd87]">{servicePolicy(mod)}</span>}</td>
              <td className="p-3 text-[#b5bc96]">{diagnosticLabel(mod)}{duplicateByFile.get(mod.file)?.map(group => <span key={`${group.kind}:${group.key}`} className="mt-1 block break-all text-[11px] text-[#d9bd87]">{group.kind === 'sha512' ? '相同文件' : `顶层 ID 重复：${group.key}`} · {group.enabled_count}/{group.files.length} 份启用</span>)}</td>
              <td className="p-3"><div className="flex justify-end gap-2">
                <button type="button" className="ui-btn ui-btn-sm" title="详细介绍与依赖分析" aria-label={`查看 ${mod.name || mod.file} 的详情`} onClick={() => setSelected(mod.file)}><BookOpen size={14} aria-hidden="true" />详情</button>
                <button type="button" className="ui-btn ui-btn-sm" title={toggleMutation ? '查看正在执行的模组写操作' : lockedReason || (!mod.toggleable ? '此模组不支持切换启用状态' : `${toggleLabel} ${mod.name || mod.file}`)} disabled={!toggleMutation && (working || busy || !writable || !mod.toggleable)} onClick={() => toggleMutation ? openMutation(toggleMutation.id) : openModAction(mod, mod.enabled ? 'disable' : 'enable')}>{mod.enabled ? <PowerOff size={14} aria-hidden="true" /> : <Play size={14} aria-hidden="true" />}{toggleMutation ? `${operationKindLabel(toggleMutation.kind)} · ${operationStatusMeta(toggleMutation.status).label}` : toggleLabel}</button>
                <button type="button" className="ui-btn ui-btn-sm ui-btn-icon ui-btn-danger" aria-label={deleteMutation ? `查看 ${mod.name || mod.file} 的删除操作` : `删除 ${mod.name || mod.file}`} title={deleteMutation ? '查看正在执行的删除操作' : lockedReason || (!mod.deletable ? '此模组不允许删除' : `删除 ${mod.name || mod.file}`)} disabled={!deleteMutation && (working || busy || !writable || !mod.deletable)} onClick={() => deleteMutation ? openMutation(deleteMutation.id) : openModAction(mod, 'delete')}><Trash2 size={14} aria-hidden="true" />{deleteMutation && operationStatusMeta(deleteMutation.status).label}</button>
              </div></td>
            </tr>;
          })}</tbody>
        </table>
      </div>
    )}
    {pages > 1 && <div className="flex items-center justify-end gap-3 text-xs text-[#8ea181]"><button className={button} disabled={page === 0} onClick={() => setPage(value => value - 1)}>上一页</button><span>{Math.min(page + 1, pages)} / {pages}</span><button className={button} disabled={page >= pages - 1} onClick={() => setPage(value => value + 1)}>下一页</button></div>}

    {previewOpen && (
      <WorkspaceDialog
        title="确认停用客户端模组"
        wide
        onClose={closePreview}
        footer={
          <div className="flex w-full flex-wrap items-center justify-between gap-3">
            <div className="text-xs text-[#8e9988]">
              {preview ? `合计将停用 ${preview.total_count} 个模组（含级联 ${preview.cascade_count} 个）` : '正在计算实际停用清单…'}
            </div>
            <div className="flex items-center gap-2">
              <button type="button" className="ui-btn mc-btn mc-btn-gray" disabled={batchSubmitting.current} onClick={closePreview}>
                取消
              </button>
              <button type="button" className="ui-btn mc-btn mc-btn-gray" disabled={previewLoading || !!disableClientsReason} onClick={() => void fetchPreview()}>
                <RefreshCw size={14} />重新获取清单
              </button>
              <button
                className="ui-btn mc-btn mc-btn-red gap-2"
                disabled={!preview?.confirmation_token || !preview.total_count || previewLoading || !!disableClientsReason}
                onClick={() => void submitPreview()}
              >
                {batchSubmitting.current ? <><Loader2 size={14} className="animate-spin" />正在停用…</> : <><PowerOff size={14} />确认停用 {preview?.total_count ?? 0} 个模组</>}
              </button>
            </div>
          </div>
        }
      >
        <p className="text-sm leading-7 text-[#bdc7b7]">以下为待停用的客户端模组及受影响的关联模组。停用后保留文件，下次启动不再加载。</p>
        {previewLoading && <div role="status" className="mt-4 flex items-center gap-2 text-xs text-[#9cae91]"><Loader2 size={16} className="animate-spin" />正在获取实际停用清单…</div>}
        {previewError && <p role="alert" className="mt-4 border border-[#684333] bg-[#2b211a] p-3 text-xs leading-6 text-[#edb49a]">{previewError}</p>}
        {preview && <>
          <div className="mt-4 flex flex-wrap gap-3 font-pixel text-xs text-[#e5c158]"><span>初始目标 {preview.candidate_count}</span><span>级联停用 {preview.cascade_count}</span><span>合计 {preview.total_count}</span></div>
          {(['client_candidate', 'mandatory_dependency'] as const).map(reason => <section key={reason} className="mt-5"><h3 className="font-pixel text-xs text-[#c6d6bb]">{reason === 'client_candidate' ? '初始目标 · 客户端模组' : '级联停用 · 必需依赖被停用'}</h3><div className="mt-3 overflow-x-auto border-2 border-black"><table className="w-full min-w-[480px] text-left text-xs"><thead className="bg-[#1a1e18] text-[#8ea083]"><tr><th className="p-3">模组 / 文件</th><th className="p-3">停用原因</th><th className="p-3">关联目标与依赖</th></tr></thead><tbody>{preview.files.filter(item => item.reason === reason).length ? preview.files.filter(item => item.reason === reason).map(item => <tr key={item.file} className="border-t border-black text-[#9cae91]"><td className="p-3"><div className="flex items-start gap-3"><ModIcon mod={data?.mods.find(mod => mod.file === item.file)} /><div className="min-w-0"><div className="break-words text-[#cad8c2]">{data?.mods.find(mod => mod.file === item.file)?.name || item.file}</div><div className="mt-1 break-all font-mono-code text-[10px] text-[#829577]">{item.file}</div></div></div></td><td className="p-3">{item.reason === 'client_candidate' ? '客户端模组' : '必需依赖被停用'}</td><td className="p-3">{item.causes.length ? item.causes.map((cause, index) => {
            const dependencyMod = data?.mods.find(mod => mod.file === cause.file);
            return <div key={`${cause.file}:${cause.dependency}:${index}`} className="flex items-start gap-3 py-2 first:pt-0 last:pb-0">
              <ModIcon mod={dependencyMod} />
              <div className="min-w-0 leading-6"><p className="break-words text-[#cad8c2]">因必需依赖「{dependencyMod?.name || cause.file}」将被停用，需要一并停用</p><details className="mt-1 text-[10px] text-[#829577]"><summary className="cursor-pointer">技术详情</summary><p className="break-all font-mono-code">文件：{cause.file}</p><p className="break-all font-mono-code">依赖标识：{cause.dependency}</p></details></div>
            </div>;
          }) : reason === 'client_candidate' ? '依赖分析中的初始目标' : '服务器未提供具体依赖原因'}</td></tr>) : <tr><td colSpan={3} className="p-3 text-[#819374]">无</td></tr>}</tbody></table></div></section>)}
        </>}
        {disableClientsReason && <p className="mt-4 text-xs text-[#86947d]">{disableClientsReason}</p>}
      </WorkspaceDialog>
    )}

    {/* Enable single mod dialog (force negotiation) */}
    {modAction && (
      <WorkspaceDialog
        title={modAction.forceReason ? '强制启用确认' : '启用模组'}
        compact
        danger={!!modAction.forceReason}
        onClose={() => { if (!modSubmitting.current) setModAction(null); }}
        footer={
          <div className="flex w-full justify-end gap-3">
            <button className="ui-btn mc-btn mc-btn-gray" disabled={modSubmitting.current} onClick={() => { if (!modSubmitting.current) setModAction(null); }}>
              取消
            </button>
            <button
              className={`ui-btn ${modAction.forceReason ? 'mc-btn mc-btn-red' : 'mc-btn mc-btn-green'}`}
              disabled={working || busy || !writable || actionStale || !actionMod || !actionMod.toggleable}
              onClick={() => void submitModAction()}
            >
              {modSubmitting.current ? <><Loader2 size={14} className="animate-spin" />提交中…</> : modAction.forceReason ? '确认强制启用' : '确认启用'}
            </button>
          </div>
        }
      >
        <div className="flex items-start gap-4 border-2 border-black bg-[#1d231b] p-4"><ModIcon mod={modAction.mod} /><div className="min-w-0"><h3 className="break-words font-pixel text-sm leading-7 text-[#e5c158]">{modAction.mod.name || modAction.mod.file}</h3><p className="mt-2 break-all font-mono-code text-xs text-[#8e9988]">{modAction.mod.file}</p></div></div>
        <p className="mt-4 text-sm leading-7 text-[#bdc7b7]">启用后将在下次启动实例时加载此模组。</p>
        {modAction.forceReason && <div role="alert" className="mt-3 border border-[#684333] bg-[#2b211a] p-3 text-xs leading-6 text-[#edb49a]"><p>{modAction.forceReason}</p><p>强制启用可能导致启动失败或模组不兼容。只有再次确认才会提交强制启用请求。</p></div>}
        {actionStale && <p role="alert" className="mt-3 text-xs text-[#edb49a]">模组文件或状态已变化，本次确认已过期。请关闭对话框并刷新列表后重新选择。</p>}
        {modActionError && <p role="alert" className="mt-3 text-xs text-[#edb49a]">{modActionError}</p>}
        {(!writable || busy) && <p className="mt-3 text-xs text-[#86947d]">请先停止实例、解决恢复状态并等待活动任务完成。</p>}
      </WorkspaceDialog>
    )}

    {/* Server-verified Cascade Impact Dialog for Disable / Delete */}
    {impactAction && !upgrade.locked && (
      <ModImpactDialog
        instanceId={instanceId}
        file={impactAction.file}
        modName={impactAction.modName}
        iconUrl={impactAction.iconUrl}
        action={impactAction.action}
        onClose={() => setImpactAction(null)}
        onSuccess={(changed, logId) => {
          setImpactAction(null);
          if (selected && changed.includes(selected)) {
            if (impactAction.action === 'delete') setSelected(null);
          }
          if (logId) {
            autoLog.current = true; setLogMinimized(false);
            autoLogTarget.current = logId;
            setLog(logId);
          }
          void load().catch(() => {});
        }}
      />
    )}

    {/* New Mod Additions Dialog (Community download & custom upload with server plan / commit) */}
    {additionsOpen && (
      <ModAdditionsDialog
        instanceId={instanceId}
        mcVersion={mcVersion}
        loader={loader}
        initialMode={additionsInitialMode}
        initialRelease={initialRelease}
        initialTaskId={additionsInitialTaskId}
        initialBatchId={additionsInitialBatchId}
        initialPendingLocks={instancePendingLocks}
        onPendingLocksChange={handlePendingLocksChange}
        minimized={additionsMinimized || upgrade.locked}
        onMinimize={() => { setAdditionsMinimized(true); setLogMinimized(true); mutations.minimize(); }}
        onClose={() => {
          setAdditionsOpen(false);
          setInitialRelease(undefined);
          if (terrainTrip) onBackToWorld?.();
          setAdditionsInitialTaskId(undefined);
          setAdditionsInitialMode(undefined);
          setAdditionsInitialBatchId(undefined);
        }}
        onTaskStarted={(task) => {
          if (!additionsOpenRef.current) return;
          setAdditionsTasks(previous => [task, ...previous.filter(item => item.id !== task.id)]);
          // Preserve uploads, batch state and idempotency locks while minimized.
          // An async completion must never reopen a dialog the user has minimized.
          if ((task.kind === 'install' || task.kind === 'recovery_accept') && !additionsMinimizedRef.current) {
            setAdditionsMinimized(true);
            setLogMinimized(false);
          }
          if (task.log_id || task.id) {
            autoLog.current = true;
            autoLogTarget.current = task.log_id || task.id;
            setLog(autoLogTarget.current);
          }
          void pollStatus().catch(() => {});
        }}
      />
    )}

    {metadataOpen && (
      <WorkspaceDialog
        title="清除识别缓存"
        compact
        danger
        onClose={() => { if (!metadataSubmitting.current) setMetadataOpen(false); }}
        footer={
          <div className="flex w-full justify-end gap-3">
            <button className="ui-btn mc-btn mc-btn-gray" disabled={metadataSubmitting.current} onClick={() => setMetadataOpen(false)}>
              取消
            </button>
            <button
              className="ui-btn mc-btn mc-btn-red gap-2"
              disabled={working || busy}
              onClick={() => void clearMetadata()}
            >
              {metadataSubmitting.current ? <><Loader2 size={14} className="animate-spin" />正在清理…</> : '确认清理'}
            </button>
          </div>
        }
      >
        <p className="text-sm leading-7 text-[#bdc7b7]">这会清除已识别的模组信息与依赖检查结果，通常只用于排查异常。清除后可点击“检查模组”重新生成。</p>
        <p className="mt-3 border-2 border-[#46543b] bg-[#12170f] p-3 text-xs leading-6 text-[#a8bd99]">不会删除 JAR 文件，也不会删除历史事件日志。</p>
        {metadataError && <p role="alert" className="mt-3 text-xs text-[#edb49a]">{metadataError}</p>}
      </WorkspaceDialog>
    )}

    {detail && !awaitingCreate && (
      <ModDetails
        key={`${instanceId}:${detail.file}`}
        mod={detail}
        allMods={data?.mods || []}
        onSelectMod={setSelected}
        onRescan={working || busy ? undefined : () => { setSelected(null); void act('/diagnostics'); }}
        groups={duplicateByFile.get(detail.file) || []}
        fact={data?.diagnostic?.local_facts?.find(item => item.file === detail.file)}
        onUpgrade={() => { if (!upgradeDisabled) { upgrade.clearError(); setUpgradeSource(detail); } }}
        upgradeBlocked={upgradeDisabled ? (addTitle || '请先结束当前任务') : detail.is_bridge ? '托管 Bridge 不能在此升级' : !detail.hashes.sha512 ? '请先更新模组信息' : undefined}
        base={base}
        onClose={() => setSelected(null)}
      />
    )}
    {upgradeSource && !awaitingCreate && <UpgradeVersionChooser key={upgradeSource.file} mod={upgradeSource} instanceId={instanceId} mcVersion={mcVersion} loader={loader} disabled={upgradeDisabled}
      error={upgrade.error || upgrade.statusError || (liveUpgrade ? '已有升级任务' : '')} onClose={() => { if (!upgrade.posting) setUpgradeSource(null); }}
      onSelect={async release => {
        if (upgradeDisabled) return;
        setAwaitingCreate(true);
        try {
          if (await upgrade.submit({ file: upgradeSource.file, sha512: upgradeSource.hashes.sha512, ...pin(release) })) { setUpgradeSource(null); setSelected(null); }
          else upgrade.setOpen(false);
        } finally { setAwaitingCreate(false); }
      }} />}
    {upgrade.creating && <WorkspaceDialog title="模组升级" compact hidden={!upgrade.open} onClose={() => upgrade.setOpen(false)} onMinimize={() => upgrade.setOpen(false)} footer={<button className="ui-btn" onClick={() => upgrade.setOpen(false)}>稍后查看</button>}><p role="status" className="flex items-center gap-2 text-sm"><Loader2 size={15} className="animate-spin" />正在创建升级</p><p className="mt-2 break-all text-xs">{upgradeSource?.file}</p></WorkspaceDialog>}
    {!upgrade.creating && upgrade.view && (upgrade.open || seenUpgrade === upgrade.view.id) && <UpgradeWorkspace key={upgrade.view.id} view={upgrade.view} mods={data?.mods || []}
      mcVersion={mcVersion} loader={loader} writable={writable} canRecover={['STOPPED', 'CRASHED'].includes(serverState || '')}
      pending={upgrade.posting || !upgrade.checked || !!upgrade.statusError} hidden={!upgrade.open} error={upgrade.error || upgrade.statusError}
      submit={upgrade.submit} onHide={() => { setSeenUpgrade(upgrade.view!.id); upgrade.setOpen(false); }}
      onLog={upgrade.view.unified_operation_id ? () => { setSeenUpgrade(upgrade.view!.id); upgrade.setOpen(false); openMutation(upgrade.view!.unified_operation_id!); } : undefined} />}
  </section>;
};

const ModDetails: React.FC<{
  mod: Mod;
  base: string;
  onClose: () => void;
  allMods?: Mod[];
  onSelectMod?: (file: string) => void;
  groups: DuplicateGroup[];
  fact?: ArchiveFact;
  onUpgrade: () => void;
  onRescan?: () => void;
  upgradeBlocked?: string;
}> = ({ mod, base, onClose, allMods = [], onSelectMod, onUpgrade, onRescan, upgradeBlocked, groups, fact }) => {
  const [detailTab, setDetailTab] = useState<'description' | 'dependencies'>('description');
  const handleSelectMod = (file: string) => {
    setProvider('');
    setExternal(null);
    onSelectMod?.(file);
  };
  const [description, setDescription] = useState<{ body: string; format: string } | null>(null);
  const [provider, setProvider] = useState('');
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState('');
  const [retry, setRetry] = useState(0);
  const [external, setExternal] = useState<string | null>(null);
  const providers = Array.from(new Set(mod.platforms.map(item => item.provider).filter(source => ['modrinth', 'curseforge'].includes(source))));
  const website = useMemo(() => {
    const association = mod.platforms.find(item => item.provider === provider);
    try {
      const url = new URL(association?.url || '');
      const hosts = provider === 'curseforge' ? ['curseforge.com', 'www.curseforge.com'] : provider === 'modrinth' ? ['modrinth.com', 'www.modrinth.com'] : [];
      return url.protocol === 'https:' && !url.username && !url.password && !url.port && hosts.includes(url.hostname) ? url.href : undefined;
    } catch { return undefined; }
  }, [mod.platforms, provider]);
  const openLink = (raw: string) => {
    const url = safeLink(raw);
    if (!url) { setExternal('该链接不受支持，仅允许 HTTP / HTTPS 地址。'); return; }
    const association = mod.platforms.find(item => safeLink(item.url) === url && providers.includes(item.provider));
    if (association) { setProvider(association.provider); setRetry(value => value + 1); }
    else setExternal(url);
  };
  useEffect(() => {
    if (!provider) return;
    const controller = new AbortController(); setLoading(true); setError(''); setDescription(null);
    void request<{ body: string; format: string }>(`${base}/${encodeURIComponent(mod.file)}/description?provider=${encodeURIComponent(provider)}`, 'GET', undefined, controller.signal).then(value => { if (!['html', 'markdown'].includes(value.format) || typeof value.body !== 'string') throw new Error('平台介绍格式无法识别'); if (!controller.signal.aborted) setDescription(value); }).catch(error => { if (!controller.signal.aborted) setError(error instanceof Error ? error.message : '读取介绍失败'); }).finally(() => { if (!controller.signal.aborted) setLoading(false); });
    return () => controller.abort();
  }, [provider, base, mod.file, retry]);
  const html = useMemo(() => description ? description.format === 'html' ? sanitizeHtmlLinks(description.body) : renderMarkdownToHtml(description.body) : '', [description]);
  return <>
    <WorkspaceDialog
      title="模组详情"
      width="90rem"
      onClose={onClose}
      footer={
        <div className="flex w-full items-center justify-between">
          <span className="font-mono-code text-xs text-[#8e9988] truncate max-w-sm">
            {mod.file} {mod.version ? `(v${mod.version})` : ''}
          </span>
          <button type="button" onClick={onClose} className="ui-btn mc-btn mc-btn-gray">
            返回模组列表
          </button>
        </div>
      }
    >
    <section className="border-2 border-black bg-[#1d231b] p-4 sm:p-5"><ModHeading mod={mod} /></section>
    <section className="mt-5 border-2 border-black bg-[#1a2017] p-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h4 className="font-pixel text-xs text-[#e5c158]">本地模组信息</h4>
        {mod.archive_kind === 'loader_library' && (
          <span
            className="border border-[#35535c] bg-[#19262b] px-2 py-0.5 font-mono-code text-[10px] text-[#93d2df] cursor-help"
            title="由归档内 FMLModType 声明识别，不是普通 mods.toml 模组"
          >
            加载器运行库
          </span>
        )}
      </div>
      <dl className="mt-4 grid gap-4 text-xs sm:grid-cols-2 xl:grid-cols-[2fr_1fr_1fr_auto]">{[['文件', mod.file], ['模组 ID', mod.mod_id || '未声明'], ['作者', mod.authors?.join('、') || '未提供'], ['大小', `${(mod.size / 1024 / 1024).toFixed(2)} MiB`]].map(([label, value]) => <div key={label} className="min-w-0"><dt className="text-[#8e9988]">{label}</dt><dd className="mt-1 break-all leading-6 text-[#c8d6bf]">{value}</dd></div>)}</dl>
    </section>
    <ArchiveIdentities fact={fact} />
    {groups.length > 0 && <section className="mt-4 space-y-3 border border-[#665638] bg-[#231f18] p-4 text-xs"><h4 className="font-bold text-[#e5c158]">重复安装的文件或顶层模组</h4>
      {groups.map(group => <details key={`${group.kind}:${group.key}`}><summary className="cursor-pointer break-all">{group.kind === 'sha512' ? '文件内容相同（SHA-512）' : `顶层模组 ID 相同 · ${group.key}`} · {group.files.length} 份（{group.enabled_count} 份已启用）</summary>
        <ul className="mt-2 space-y-1">{group.files.map(file => { const member = allMods.find(m => m.file === file); return <li key={file}><button className="break-all text-left text-[#bdc7b7] underline disabled:no-underline" disabled={!member || file === mod.file} onClick={() => handleSelectMod(file)}>{file}{member && ` · ${member.version || '版本未知'} · ${member.enabled ? '已启用' : '已停用'}`}</button></li>; })}</ul>
      </details>)}
    </section>}
    <div className="mt-5 flex flex-wrap gap-2">
      <button className={button} disabled={!providers.length} title={!providers.length ? '尚未关联平台介绍，请先同步模组信息' : undefined} onClick={() => { setProvider(providers.includes('modrinth') ? 'modrinth' : providers[0]); setRetry(value => value + 1); }}>
        <BookOpen size={16} />模组详细介绍
      </button>
      <button type="button" className={button} disabled={!!upgradeBlocked || (!providers.length && !mod.mod_id && !mod.upgrade_projects?.length)} title={upgradeBlocked || (!providers.length ? (mod.mod_id ? '手动选择对应项目' : '无法核实模组标识') : undefined)} onClick={onUpgrade}><Download size={16} />版本升级</button>
    </div>
    <section className="mt-5 border-2 border-black bg-[#1a2017] p-4">
      <div className="flex flex-wrap items-center justify-between gap-3 mb-3">
        <h4 className="font-pixel text-xs text-[#c6d6bb]">兼容性与模组依赖分析</h4>
        <span className="border border-[#46543b] bg-[#1a1e18] px-2 py-1 text-[10px] text-[#b5bc96]">{diagnosticLabel(mod)}</span>
      </div>
      {mod.diagnosis?.incompatible_reason && <p className="mb-3 text-xs text-[#c4aa8b]">{mod.diagnosis.incompatible_reason}</p>}
      <ModDependenciesView onRescan={onRescan} mod={mod} allMods={allMods} onSelectMod={handleSelectMod} />
    </section>
    <details className="mt-5 border-t border-[#2b3b23] pt-3 text-xs text-[#829577]"><summary className="cursor-pointer">文件校验信息</summary><div className="mt-2 break-all font-mono-code">SHA-1: {mod.hashes.sha1}</div><div className="mt-2 break-all font-mono-code">SHA-512: {mod.hashes.sha512}</div>{mod.synced_ms && <div className="mt-2">同步时间：{new Date(mod.synced_ms).toLocaleString()}</div>}{mod.parse_error && <div className="mt-2 text-[#c5ad88]">{mod.parse_error}</div>}</details>
    </WorkspaceDialog>
    {provider && <WorkspaceDialog title="模组详细介绍" layout="detail" onClose={() => setProvider('')} footer={<button type="button" onClick={() => setProvider('')} className="ui-btn mc-btn mc-btn-gray">返回模组信息</button>}>
      <section className="border-b-2 border-black bg-[#1d231b] px-5 py-6 sm:px-8 sm:py-8"><ModHeading mod={mod} provider={provider} /></section>
      <div className="grid items-start gap-6 p-4 sm:p-8 lg:grid-cols-[minmax(0,1fr)_300px] lg:gap-8">
        <aside className="order-last min-w-0 border-2 border-black bg-[#1a2017] p-4 sm:p-5 lg:sticky lg:top-6">
          <h4 className="font-pixel text-xs text-[#e5c158]">介绍来源与本地版本</h4>
          <div role="group" aria-label="介绍平台" className="mt-5 flex flex-wrap gap-2">{providers.map(source => <button key={source} aria-pressed={provider === source} className={`${button} ${provider === source ? '!border-[#87cf69] !text-[#c8edb6]' : ''}`} onClick={() => setProvider(source)}>{platformLabel(source)}</button>)}</div>
          {website ? <a className={`${button} mt-3 w-full`} href={website} target="_blank" rel="noopener noreferrer" title="在新标签页打开对应模组页面"><ExternalLink size={14} />访问 {platformLabel(provider)} 网页</a> : <button className={`${button} mt-3 w-full`} disabled title="平台尚未提供有效的对应模组网页链接"><ExternalLink size={14} />访问 {platformLabel(provider)} 网页</button>}
          <dl className="mt-5 space-y-3 text-xs">{[['本地版本', mod.version || '未声明'], ['环境', environment(mod.environment)], ['作者', mod.authors?.join('、') || '未提供'], ['文件', mod.file]].map(([label, value]) => <div key={label} className="flex justify-between gap-4"><dt className="shrink-0 text-[#8e9988]">{label}</dt><dd className="min-w-0 break-all text-right">{value}</dd></div>)}</dl>
          <button className={`${button} mt-6 w-full`} disabled={loading} onClick={() => setRetry(value => value + 1)}>重新获取介绍</button>
          <button onClick={() => setDetailTab(t => t === 'description' ? 'dependencies' : 'description')} className={`${button} mt-3 w-full`}>{detailTab === 'description' ? '查看模组双向依赖' : '返回详细介绍与玩法'}</button>
        </aside>
        <main className="min-w-0">
          <div className="mb-6 flex flex-wrap items-center justify-between gap-3 border-b-2 border-black">
            <div className="flex gap-2">
              <button
                type="button"
                aria-pressed={detailTab === 'description'}
                onClick={() => setDetailTab('description')}
                className={`px-3 py-3 text-xs sm:px-5 sm:text-sm font-medium border-b-2 transition-colors ${
                  detailTab === 'description'
                    ? 'border-[#87cf69] bg-[#2a3524] text-[#c8edb6]'
                    : 'border-transparent text-[#8e9988] hover:text-[#cad8c2]'
                }`}
              >
                介绍与玩法
              </button>
              <button
                type="button"
                aria-pressed={detailTab === 'dependencies'}
                onClick={() => setDetailTab('dependencies')}
                className={`px-3 py-3 text-xs sm:px-5 sm:text-sm font-medium border-b-2 transition-colors ${
                  detailTab === 'dependencies'
                    ? 'border-[#87cf69] bg-[#2a3524] text-[#c8edb6]'
                    : 'border-transparent text-[#8e9988] hover:text-[#cad8c2]'
                }`}
              >
                模组双向依赖
              </button>
            </div>
          </div>
          {detailTab === 'dependencies' ? (
            <div className="border-2 border-black bg-[#1a2017] p-4">
              <ModDependenciesView onRescan={onRescan} mod={mod} allMods={allMods} onSelectMod={handleSelectMod} />
            </div>
          ) : (
            loading ? <div role="status" className="flex items-center gap-2 py-12 text-sm text-[#8e9988]"><Loader2 size={18} className="animate-spin" />正在读取平台详细介绍…</div> : error ? <div role="alert" className="border border-[#684333] bg-[#2b211a] p-4 text-sm text-[#edb49a]"><p>{error}</p><button className={`${button} mt-3`} onClick={() => setRetry(value => value + 1)}>重试</button></div> : description && (description.body.trim() ? <div className="break-words text-sm leading-7 text-[#bdc7b7] [&_h1]:my-5 [&_h1]:text-xl [&_h1]:text-white [&_h2]:my-4 [&_h2]:text-lg [&_h2]:text-[#e5c158] [&_h3]:my-3 [&_h3]:text-base [&_p]:my-3 [&_ul]:list-disc [&_ul]:pl-5 [&_ol]:list-decimal [&_ol]:pl-5 [&_a]:text-[#87cf69] [&_a]:underline [&_img]:max-w-full [&_img]:h-auto [&_pre]:overflow-x-auto [&_pre]:bg-[#141812] [&_pre]:p-3 [&_code]:font-mono-code [&_table]:block [&_table]:overflow-x-auto [&_td]:border [&_td]:border-[#35402e] [&_td]:p-2 [&_th]:border [&_th]:border-[#35402e] [&_th]:p-2" onClick={event => { const anchor = (event.target as Element).closest('a'); if (anchor) { event.preventDefault(); openLink(anchor.getAttribute('href') || ''); } }} onAuxClick={event => { if ((event.target as Element).closest('a')) event.preventDefault(); }} dangerouslySetInnerHTML={{ __html: html }} /> : <p className="py-12 text-sm text-[#8e9988]">该模组在平台上暂未提供详细介绍。</p>)
          )}
        </main>
      </div>
    </WorkspaceDialog>}
    {external && <WorkspaceDialog title="外部链接" compact onClose={() => setExternal(null)} footer={<button type="button" className="ui-btn mc-btn mc-btn-gray" onClick={() => setExternal(null)}>返回介绍</button>}>
      <p className="text-sm leading-7 text-[#bdc7b7]">此链接不会自动打开。可复制地址后自行访问，或返回阅读已关联平台的详细介绍。</p>
      <label className="mt-4 block text-xs text-[#8e9988]">链接地址<input aria-label="外部链接地址" readOnly value={external} onFocus={event => event.currentTarget.select()} className="mt-2 w-full border-2 border-[#46543b] bg-[#12170f] p-3 font-mono-code text-xs text-[#e8ece1]" /></label>
    </WorkspaceDialog>}
  </>;
};
