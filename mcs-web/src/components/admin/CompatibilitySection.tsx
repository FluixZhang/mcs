import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  CheckCircle2,
  FolderTree,
  HardDrive,
  Loader2,
  Play,
  RefreshCw,
  ShieldCheck,
  Sparkles,
  Wrench,
} from 'lucide-react';
import { BridgeFilesSection, type ArtifactCompatSummary } from '../workspace/BridgeFilesPanel';
import { WorkspaceDialog } from '../workspace/WorkspaceDialog';
import { AutoMatchConfigDialog, type AutoMatchPreset } from './AutoMatchConfigDialog';
import { AutoMatchPanel, MatchJobProgress } from './AutoMatchPanel';
import { BridgeLabSettingsPanel } from './BridgeLabSettingsPanel';
import { BridgeRunPanel, RunDetail } from './BridgeRunPanel';
import { BridgeValidationDialog } from './BridgeValidationDialog';
import { BridgeValidationTree, type TreeSelection } from './BridgeValidationTree';
import { useBridgeCancel } from './useBridgeCancel';
import {
  LOADER_IDS,
  active,
  formatBytes,
  loaderName,
  maintainedMcVersion,
  needsCatalog,
  newestMc,
  readActivity,
  readCatalog,
  readMcVersions,
  submit,
  validationLabel,
  type AutoMatchRequest,
  type Catalog,
  type SyncRequest,
  type Target,
} from './bridgeValidation';

type MainTab = 'catalog' | 'artifacts' | 'lab';
type InspectorTab = 'target' | 'runs' | 'jobs';

export function CompatibilitySection({
  onOpenCache,
}: {
  onOpenCache?: () => void;
  onOpenMetadata?: () => void;
}) {
  const [mainTab, setMainTab] = useState<MainTab>('catalog');
  const [inspectorTab, setInspectorTab] = useState<InspectorTab>('target');
  const [catalog, setCatalog] = useState<Catalog | null>(null);
  const [official, setOfficial] = useState<string[]>([]);
  const [versionsError, setVersionsError] = useState(false);

  const [selection, setSelection] = useState<TreeSelection | null>(null);
  const [verifyTarget, setVerifyTarget] = useState<Target | null>(null);
  const [matchPreset, setMatchPreset] = useState<AutoMatchPreset | null>(null);
  const [manualTrialOpen, setManualTrialOpen] = useState(false);
  const [trialMc, setTrialMc] = useState('');
  const [trialLoader, setTrialLoader] = useState('fabric');
  const [trialVersion, setTrialVersion] = useState('');

  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [activityError, setActivityError] = useState('');
  const [notice, setNotice] = useState('');

  const readRef = useRef<AbortController | null>(null);
  const mountedRef = useRef(false);
  const lockRef = useRef(false);
  const cancelSync = useBridgeCancel('sync');

  const refresh = useCallback(async () => {
    readRef.current?.abort();
    const controller = new AbortController();
    readRef.current = controller;
    setLoading(true);
    setError('');
    try {
      const result = await readCatalog(controller.signal);
      if (!controller.signal.aborted) setCatalog(result);
    } catch (e) {
      if (!controller.signal.aborted) setError(`读取验证目录失败：${(e as Error).message}`);
    } finally {
      if (!controller.signal.aborted) setLoading(false);
    }
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    void refresh();
    const versions = new AbortController();
    void readMcVersions(versions.signal)
      .then(ids => {
        if (!versions.signal.aborted) setOfficial(ids);
      })
      .catch(() => {
        if (!versions.signal.aborted) setVersionsError(true);
      });
    return () => {
      mountedRef.current = false;
      readRef.current?.abort();
      versions.abort();
    };
  }, [refresh]);

  useEffect(() => {
    if (busy || loading || !catalog) return;
    const controller = new AbortController();
    const hasLive =
      catalog.auto_match_jobs?.some(j => active(j.status)) ||
      catalog.runs.some(r => active(r.status)) ||
      catalog.sync_jobs.some(j => active(j.status));
    const delay = hasLive ? 2000 : 10000;
    let timer: number;
    let reading = false;
    const schedule = () => {
      window.clearTimeout(timer);
      if (!controller.signal.aborted && !document.hidden) timer = window.setTimeout(poll, delay);
    };
    async function poll() {
      if (reading || document.hidden) return;
      reading = true;
      try {
        const activity = await readActivity(controller.signal);
        if (controller.signal.aborted) return;
        setActivityError('');
        if (needsCatalog(catalog!, activity)) {
          await refresh();
          return;
        }
        const { run, sync_jobs, auto_match_jobs } = activity;
        setCatalog(prev =>
          prev && {
            ...prev,
            sync_jobs,
            auto_match_jobs: auto_match_jobs ?? prev.auto_match_jobs,
            runs: run ? prev.runs.map(r => (r.id === run.id ? run : r)) : prev.runs,
          },
        );
      } catch (e) {
        if (!controller.signal.aborted) setActivityError(`读取活动状态失败：${(e as Error).message}`);
      } finally {
        reading = false;
        schedule();
      }
    }
    const visibility = () => {
      window.clearTimeout(timer);
      if (!document.hidden) void poll();
    };
    document.addEventListener('visibilitychange', visibility);
    schedule();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
      document.removeEventListener('visibilitychange', visibility);
    };
  }, [busy, loading, catalog, refresh]);

  const mutate = async (
    action: 'sync' | 'verify' | 'auto-match',
    body: SyncRequest | AutoMatchRequest | (Target & { artifact_id: string }),
  ) => {
    if (lockRef.current) return;
    lockRef.current = true;
    setBusy(true);
    setError('');
    setNotice('');
    try {
      await submit(action, body);
      if (!mountedRef.current) return;
      setVerifyTarget(null);
      setMatchPreset(null);
      setNotice(
        action === 'sync'
          ? '已提交目录同步任务。'
          : action === 'auto-match'
            ? '已提交自动匹配任务。'
            : '已提交实测验证。',
      );
      if (action === 'verify') setInspectorTab('runs');
      if (action === 'auto-match') setInspectorTab('jobs');
      await refresh();
    } catch (e) {
      if (mountedRef.current) setError(`操作失败：${(e as Error).message}`);
    } finally {
      lockRef.current = false;
      if (mountedRef.current) setBusy(false);
    }
  };

  const blocked = busy || loading;

  // Unified supported MC list (>= 1.20.2 & 26.x+ strictly; NO historical unlock)
  const mcVersions = useMemo(() => {
    const declaredVersions = versionsError
      ? catalog?.artifacts.flatMap(a => a.mc_versions.filter(v => /^\d+(?:\.\d+)+$/.test(v))) ?? []
      : [];
    const combined = [
      ...official,
      ...declaredVersions,
      ...(catalog?.targets ?? []).map(t => t.mc_version),
      ...(catalog?.runs ?? []).map(r => r.mc_version),
      ...(catalog?.sync_jobs ?? []).map(j => j.mc_version),
    ];
    return [...new Set(combined)].filter(maintainedMcVersion).sort(newestMc);
  }, [official, versionsError, catalog]);

  const effectiveSelection = useMemo<TreeSelection | null>(() => {
    if (selection && mcVersions.includes(selection.mc_version)) return selection;
    return mcVersions[0] ? { kind: 'mc', mc_version: mcVersions[0] } : null;
  }, [selection, mcVersions]);

  const runs = catalog?.runs ?? [];
  const targets = catalog?.targets ?? [];
  const autoJobs = catalog?.auto_match_jobs ?? [];
  const syncJobs = catalog?.sync_jobs ?? [];

  const activeSync = syncJobs.find(j => active(j.status));
  const activeMatch = autoJobs.find(j => active(j.status));
  const activeRun = runs.find(r => active(r.status));
  const hasAnyLive = Boolean(activeSync || activeMatch || activeRun);

  const artifactTargetStats = useMemo(() => {
    const map = new Map<string, ArtifactCompatSummary>();
    for (const t of targets) {
      for (const id of t.verified_artifact_ids ?? []) {
        const entry = map.get(id) ?? { direct: 0, optimistic: 0 };
        entry.direct += 1;
        map.set(id, entry);
      }
      for (const id of t.optimistic_artifact_ids ?? []) {
        const entry = map.get(id) ?? { direct: 0, optimistic: 0 };
        entry.optimistic += 1;
        map.set(id, entry);
      }
    }
    return map;
  }, [targets]);

  const selectedBuildTarget = useMemo(() => {
    if (effectiveSelection?.kind !== 'build') return null;
    return (
      targets.find(
        t =>
          t.mc_version === effectiveSelection.mc_version &&
          t.loader === effectiveSelection.loader &&
          t.loader_version === effectiveSelection.loader_version,
      ) ?? null
    );
  }, [effectiveSelection, targets]);

  const selectedTargetRuns = useMemo(() => {
    if (!effectiveSelection) return [];
    if (effectiveSelection.kind === 'build') {
      return runs.filter(
        r =>
          r.mc_version === effectiveSelection.mc_version &&
          r.loader === effectiveSelection.loader &&
          r.loader_version === effectiveSelection.loader_version,
      );
    }
    if (effectiveSelection.kind === 'line') {
      return runs.filter(
        r => r.mc_version === effectiveSelection.mc_version && r.loader === effectiveSelection.loader,
      );
    }
    return runs.filter(r => r.mc_version === effectiveSelection.mc_version);
  }, [effectiveSelection, runs]);

  const storageBytes = catalog?.storage_summary?.total_lab_unique_bytes;

  return (
    <section
      className="flex flex-col bg-[#242823] text-[#e8ece1] min-h-full text-[13px]"
      aria-labelledby="compatibility-title"
    >
      {/* Unified Header */}
      <header className="mc-section-header px-4 py-3 flex-wrap gap-3">
        <div className="flex items-center gap-2.5 min-w-0">
          <ShieldCheck size={18} className="shrink-0 text-[#e5c158]" />
          <h2 id="compatibility-title" className="ui-panel-title">
            Bridge 文件与兼容性验证
          </h2>
          {hasAnyLive && (
            <span className="mc-pill mc-pill-running">
              <span className="w-1.5 h-1.5 bg-[#5fd4f0] animate-pulse" />
              {activeMatch
                ? activeMatch.status === 'waiting_for_sync'
                  ? '等待目录同步'
                  : activeMatch.status === 'waiting_for_prerequisite'
                    ? '等待前置任务'
                    : '自动匹配运行中'
                : activeRun
                  ? '验证运行中'
                  : '同步目录中'}
            </span>
          )}
        </div>

        <div className="flex flex-wrap items-center gap-2 ml-auto">
          <button
            type="button"
            className="mc-btn mc-btn-cyan ui-btn ui-btn-sm"
            disabled={blocked || !catalog || Boolean(activeMatch) || Boolean(activeRun) || !mcVersions.length}
            title={
              blocked
                ? '正在加载或提交操作，请稍候'
                : activeMatch
                  ? '已有自动匹配任务正在运行'
                  : activeRun
                    ? '已有实测验证任务正在运行'
                    : !mcVersions.length
                      ? '暂无受支持的 MC 版本'
                      : '启动全量自动匹配'
            }
            onClick={() => {
              setError('');
              setMatchPreset({ scope: 'all' });
            }}
          >
            <Play size={12} />
            <span>全量自动匹配</span>
          </button>
          <button
            type="button"
            className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
            disabled={blocked || !catalog || Boolean(activeSync)}
            title={
              blocked
                ? '正在加载或提交操作，请稍候'
                : activeSync
                  ? '目录同步正在进行中'
                  : '同步全部受支持 MC 版本的加载器目录'
            }
            onClick={() => void mutate('sync', { scope: 'all' })}
          >
            {activeSync ? <Loader2 size={12} className="animate-spin text-[#5fd4f0]" /> : <RefreshCw size={12} />}
            <span>
              {activeSync
                ? activeSync.status === 'cancelling'
                  ? '取消同步中…'
                  : `同步中${activeSync.current_mc_version ? ` MC ${activeSync.current_mc_version}` : activeSync.mc_version ? ` MC ${activeSync.mc_version}` : ''}…`
                : '同步全部目录'}
            </span>
          </button>
          <button
            type="button"
            className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
            disabled={blocked}
            title={blocked ? '正在加载或提交操作，请稍候' : '重新加载验证目录'}
            onClick={() => void refresh()}
          >
            <RefreshCw size={12} className={loading ? 'animate-spin' : ''} />
            <span>刷新目录</span>
          </button>
        </div>
      </header>

      {/* 3-Tab Sub-Navigation */}
      <nav
        role="tablist"
        aria-label="Bridge 管理视图"
        className="flex items-center gap-1 border-b-2 border-black bg-[#171a15] px-4 overflow-x-auto mc-scrollbar"
      >
        {([
          {
            id: 'catalog' as const,
            label: '兼容性目录',
            icon: FolderTree,
            badge: `${mcVersions.length} MC`,
          },
          {
            id: 'artifacts' as const,
            label: 'Bridge 文件',
            icon: Wrench,
            badge: catalog ? `${catalog.artifacts.length}` : undefined,
          },
          {
            id: 'lab' as const,
            label: '验证环境',
            icon: HardDrive,
            badge: storageBytes != null ? formatBytes(storageBytes) : undefined,
          },
        ]).map(tab => {
          const Icon = tab.icon;
          const isActive = mainTab === tab.id;
          return (
            <button
              key={tab.id}
              type="button"
              role="tab"
              aria-selected={isActive}
              onClick={() => setMainTab(tab.id)}
              className={`flex shrink-0 items-center gap-2 border-b-2 px-3.5 py-2.5 text-xs font-semibold transition-colors ${
                isActive
                  ? 'border-[#e5c158] bg-[#242823] text-[#f1f3ec]'
                  : 'border-transparent text-[#a4ad9f] hover:text-white hover:bg-[#1d221b]'
              }`}
            >
              <Icon size={14} />
              <span>{tab.label}</span>
              {tab.badge && (
                <span className="border border-[#2f372a] bg-[#121510] px-1.5 py-0.2 font-mono-code text-[10px] text-[#9aa694]">
                  {tab.badge}
                </span>
              )}
            </button>
          );
        })}
      </nav>

      {/* TAB 1: Unified Compatibility Catalog Workbench */}
      {mainTab === 'catalog' && (
        <div className="p-4 space-y-3">
          {/* Compact Feedback Banners */}
          {versionsError && (
            <div className="border border-[#5a4a1e] bg-[#241f10] px-3 py-1.5 text-xs font-mono-code text-[#e5c158]">
              官方 MC 列表不可用，当前仅展示本地受支持目录（≥ 1.20）。
            </div>
          )}
          {(busy || loading || notice) && (
            <p role="status" className="border border-[#245c73] bg-[#0f232b] px-3 py-1.5 text-xs font-mono-code text-[#5fd4f0]">
              {busy ? '正在提交操作…' : loading ? '正在读取验证目录…' : notice}
            </p>
          )}
          {activityError && (
            <p role="status" className="border border-[#5a4a1e] bg-[#241f10] px-3 py-1.5 text-xs font-mono-code text-[#e5c158]">
              {activityError}
            </p>
          )}
          {error && !matchPreset && !verifyTarget && (
            <p role="alert" className="border-2 border-[#6b2b2b] bg-[#2a1717] px-3 py-1.5 text-xs font-mono-code text-[#ffa99c]">
              {error}
            </p>
          )}

          {/* Slim Live Sync / Match Activity Banner */}
          {(activeSync || activeMatch) && (
            <div className="border-2 border-[#245c73] bg-[#0f232b] p-3 space-y-2 font-mono-code text-xs">
              {activeSync && (
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="min-w-0 flex-1 space-y-1">
                    <div className="flex flex-wrap items-center gap-2 text-[#5fd4f0] font-semibold">
                      <Loader2 size={13} className="animate-spin" />
                      <span>
                        同步任务 {activeSync.id} · {validationLabel(activeSync.status)}
                        {activeSync.scope === 'all' && activeSync.mc_versions_total
                          ? ` (${activeSync.mc_versions_completed ?? 0}/${activeSync.mc_versions_total})`
                          : activeSync.mc_version
                            ? ` · MC ${activeSync.mc_version}`
                            : ''}
                      </span>
                    </div>
                    <div className="flex flex-wrap gap-2 text-[11px] text-[#a4ad9f]">
                      {activeSync.lines.map(line => (
                        <span key={line.loader}>
                          {loaderName(line.loader)} · {validationLabel(line.status)}
                          {line.count != null ? ` (${line.count})` : ''}
                          {line.error ? `：${line.error}` : ''}
                        </span>
                      ))}
                    </div>
                  </div>
                  {activeSync.status === 'running' && cancelSync.renderButton(activeSync.id)}
                </div>
              )}

              {activeMatch && (
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <MatchJobProgress job={activeMatch} syncJobs={syncJobs} />
                  <button
                    type="button"
                    className="mc-btn mc-btn-gray ui-btn ui-btn-sm shrink-0"
                    onClick={() => setInspectorTab(activeRun ? 'runs' : 'jobs')}
                  >
                    查看实时日志
                  </button>
                </div>
              )}
            </div>
          )}

          {/* Master-Detail Workbench */}
          {catalog && (
            <div className="grid gap-4 lg:grid-cols-[280px_minmax(0,1fr)] xl:grid-cols-[300px_minmax(0,1fr)] items-start">
              {/* Left Pane: Unified All-MC Tree */}
              <BridgeValidationTree
                mcVersions={mcVersions}
                targets={targets}
                runs={runs}
                selected={effectiveSelection}
                busy={blocked}
                matching={Boolean(activeMatch)}
                verifying={Boolean(activeRun)}
                syncing={Boolean(activeSync)}
                onSelect={next => {
                  setSelection(next);
                  setInspectorTab('target');
                }}
                onSyncMc={mcVersion => void mutate('sync', { scope: 'single', mc_version: mcVersion })}
                onVerify={t => {
                  setError('');
                  setVerifyTarget(t);
                }}
                onAutoMatch={preset => {
                  setError('');
                  setMatchPreset(preset);
                }}
                onOpenManualTrial={() => {
                  setError('');
                  setTrialMc(effectiveSelection?.mc_version ?? mcVersions[0] ?? '');
                  setTrialVersion('');
                  setManualTrialOpen(true);
                }}
              />

              {/* Right Pane: Contextual Inspector */}
              <div className="min-w-0 space-y-3">
                {/* Inspector Mode Switcher */}
                <div
                  role="tablist"
                  aria-label="详情视图切换"
                  className="flex items-center gap-1 border-2 border-black bg-[#171a15] p-1 font-mono-code text-xs"
                >
                  {([
                    { id: 'target' as const, label: '目标详情' },
                    {
                      id: 'runs' as const,
                      label: `运行与日志 (${runs.length})`,
                      pulse: Boolean(activeRun),
                    },
                    {
                      id: 'jobs' as const,
                      label: `自动匹配 (${autoJobs.length})`,
                      pulse: Boolean(activeMatch),
                    },
                  ]).map(item => (
                    <button
                      key={item.id}
                      type="button"
                      role="tab"
                      aria-selected={inspectorTab === item.id}
                      onClick={() => setInspectorTab(item.id)}
                      className={`flex-1 flex items-center justify-center gap-1.5 border px-2.5 py-1.5 transition-colors ${
                        inspectorTab === item.id
                          ? 'border-[#5fd4f0] bg-[#0f232b] text-[#5fd4f0] font-semibold'
                          : 'border-transparent text-[#a4ad9f] hover:text-white hover:bg-[#1e231c]'
                      }`}
                    >
                      {item.pulse && <span className="w-1.5 h-1.5 bg-[#5fd4f0] animate-pulse" />}
                      <span>{item.label}</span>
                    </button>
                  ))}
                </div>

                {/* Inspector Mode 1: Selected Target Detail */}
                {inspectorTab === 'target' && (
                  <section aria-label="目标详情" className="border-2 border-black bg-[#1b1f19]">
                    {!effectiveSelection ? (
                      <div className="mc-empty-state py-12">在左侧选择 MC 版本或加载器目标</div>
                    ) : (
                      <>
                        <div className="bg-[#171a15] px-3 py-2.5 border-b-2 border-black flex flex-wrap items-center justify-between gap-2">
                          <div className="flex flex-wrap items-center gap-2 font-mono-code text-xs">
                            <span className="border border-[#356329] bg-[#1a2b16] px-1.5 py-0.5 text-[#8fdf76] font-semibold">
                              MC {effectiveSelection.mc_version}
                            </span>
                            {effectiveSelection.kind !== 'mc' && (
                              <span className="font-semibold text-[#e8ece1]">
                                {loaderName(effectiveSelection.loader)}
                              </span>
                            )}
                            {effectiveSelection.kind === 'build' && (
                              <span className="font-bold text-[#e5c158]">
                                {effectiveSelection.loader_version}
                              </span>
                            )}
                          </div>

                          <div className="flex flex-wrap items-center gap-1.5">
                            {effectiveSelection.kind === 'mc' && (
                              <>
                                <button
                                  type="button"
                                  className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                                  disabled={blocked || Boolean(activeSync)}
                                  title={activeSync ? '目录同步正在进行中' : blocked ? '正在执行操作，请稍候' : `同步 MC ${effectiveSelection.mc_version} 加载器目录`}
                                  onClick={() =>
                                    void mutate('sync', {
                                      scope: 'single',
                                      mc_version: effectiveSelection.mc_version,
                                    })
                                  }
                                >
                                  同步此 MC
                                </button>
                                <button
                                  type="button"
                                  className="mc-btn mc-btn-cyan ui-btn ui-btn-sm"
                                  disabled={blocked || Boolean(activeMatch) || Boolean(activeRun)}
                                  title={activeMatch ? '已有自动匹配任务运行中' : activeRun ? '已有实测验证运行中' : blocked ? '正在执行操作，请稍候' : `对 MC ${effectiveSelection.mc_version} 执行自动匹配`}
                                  onClick={() =>
                                    setMatchPreset({
                                      scope: 'mc',
                                      mc_version: effectiveSelection.mc_version,
                                    })
                                  }
                                >
                                  <Play size={11} /> 自动匹配此 MC
                                </button>
                              </>
                            )}
                            {effectiveSelection.kind === 'line' && (
                              <button
                                type="button"
                                className="mc-btn mc-btn-cyan ui-btn ui-btn-sm"
                                disabled={blocked || Boolean(activeMatch) || Boolean(activeRun)}
                                title={activeMatch ? '已有自动匹配任务运行中' : activeRun ? '已有实测验证运行中' : blocked ? '正在执行操作，请稍候' : '对此加载器线路执行自动匹配'}
                                onClick={() =>
                                  setMatchPreset({
                                    scope: 'line',
                                    mc_version: effectiveSelection.mc_version,
                                    loader: effectiveSelection.loader,
                                  })
                                }
                              >
                                <Play size={11} /> 自动匹配此线路
                              </button>
                            )}
                            {effectiveSelection.kind === 'build' && selectedBuildTarget?.available && (
                              <>
                                <button
                                  type="button"
                                  className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                                  disabled={blocked || Boolean(activeMatch) || Boolean(activeRun)}
                                  title={activeMatch ? '已有自动匹配任务运行中' : activeRun ? '已有实测验证运行中' : blocked ? '正在执行操作，请稍候' : '对此构建版本执行自动匹配'}
                                  onClick={() =>
                                    setMatchPreset({
                                      scope: 'build',
                                      mc_version: effectiveSelection.mc_version,
                                      loader: effectiveSelection.loader,
                                      loader_version: effectiveSelection.loader_version,
                                    })
                                  }
                                >
                                  自动匹配
                                </button>
                                <button
                                  type="button"
                                  className="mc-btn mc-btn-cyan ui-btn ui-btn-sm"
                                  disabled={blocked || Boolean(activeRun) || Boolean(activeMatch)}
                                  title={activeRun ? '已有实测验证运行中' : activeMatch ? '已有自动匹配任务运行中' : blocked ? '正在执行操作，请稍候' : '选择 Bridge 文件执行实测验证'}
                                  onClick={() =>
                                    setVerifyTarget({
                                      mc_version: effectiveSelection.mc_version,
                                      loader: effectiveSelection.loader,
                                      loader_version: effectiveSelection.loader_version,
                                    })
                                  }
                                >
                                  <ShieldCheck size={12} /> 验证 Bridge 文件
                                </button>
                              </>
                            )}
                          </div>
                        </div>

                        <div className="p-3 space-y-3 font-mono-code text-xs">
                          {/* Direct vs Optimistic Compatibility Cards for selected build */}
                          {effectiveSelection.kind === 'build' && selectedBuildTarget && (
                            <div className="space-y-2">
                              {(selectedBuildTarget.verified_artifact_ids?.length ?? 0) > 0 && (
                                <div className="border-2 border-[#2d5a2b] bg-[#142614] p-2.5 space-y-1.5">
                                  <div className="flex items-center gap-1.5 text-[#7be068] font-semibold">
                                    <CheckCircle2 size={13} />
                                    <span>直接实测兼容（{selectedBuildTarget.verified_artifact_ids!.length}）</span>
                                  </div>
                                  <ul className="space-y-1">
                                    {selectedBuildTarget.verified_artifact_ids!.map(id => (
                                      <li key={id} className="text-[#dce8d2] break-all">
                                        {id}
                                      </li>
                                    ))}
                                  </ul>
                                </div>
                              )}

                              {((selectedBuildTarget.optimistic_evidence?.length ?? 0) > 0 ||
                                (selectedBuildTarget.optimistic_artifact_ids?.length ?? 0) > 0) && (
                                <div className="border-2 border-dashed border-[#245c73] bg-[#0f232b] p-2.5 space-y-1.5">
                                  <div className="flex flex-wrap items-center justify-between gap-2">
                                    <span className="flex items-center gap-1.5 text-[#5fd4f0] font-semibold">
                                      <Sparkles size={13} />
                                      <span>乐观推断兼容</span>
                                    </span>
                                    {selectedBuildTarget.available && (
                                      <button
                                        type="button"
                                        disabled={blocked || Boolean(activeRun) || Boolean(activeMatch)}
                                        title={activeRun ? '已有实测验证运行中' : activeMatch ? '已有自动匹配任务运行中' : blocked ? '正在执行操作，请稍候' : '执行实测验证以确认此乐观推断'}
                                        className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                                        onClick={() =>
                                          setVerifyTarget({
                                            mc_version: selectedBuildTarget.mc_version,
                                            loader: selectedBuildTarget.loader,
                                            loader_version: selectedBuildTarget.loader_version,
                                          })
                                        }
                                      >
                                        直接实测确认
                                      </button>
                                    )}
                                  </div>
                                  <ul className="space-y-1">
                                    {(selectedBuildTarget.optimistic_evidence?.length
                                      ? selectedBuildTarget.optimistic_evidence
                                      : (selectedBuildTarget.optimistic_artifact_ids ?? []).map(artifact_id => ({
                                          artifact_id,
                                          low: '',
                                          high: '',
                                        }))
                                    ).map(ev => (
                                      <li
                                        key={ev.artifact_id}
                                        className="flex flex-wrap items-center justify-between gap-2 text-[#c8eaf5]"
                                      >
                                        <span className="break-all">{ev.artifact_id}</span>
                                        {ev.low && ev.high && (
                                          <span className="text-[11px] text-[#7fbcd0]">
                                            边界 {ev.low} ↔ {ev.high}
                                          </span>
                                        )}
                                      </li>
                                    ))}
                                  </ul>
                                </div>
                              )}

                              {!(selectedBuildTarget.verified_artifact_ids?.length) &&
                                !(selectedBuildTarget.optimistic_artifact_ids?.length) &&
                                !(selectedBuildTarget.optimistic_evidence?.length) && (
                                  <div className="border border-[#2e352a] bg-[#151813] px-3 py-2 text-[#8e9988]">
                                    尚未建立兼容关系。
                                  </div>
                                )}
                            </div>
                          )}

                          {/* Summary stats for MC or Loader selection */}
                          {effectiveSelection.kind !== 'build' && (() => {
                            const scopedTargets = targets.filter(
                              t =>
                                t.mc_version === effectiveSelection.mc_version &&
                                (effectiveSelection.kind === 'mc' || t.loader === effectiveSelection.loader),
                            );
                            const direct = scopedTargets.filter(t => (t.verified_artifact_ids?.length ?? 0) > 0).length;
                            const optimistic = scopedTargets.filter(
                              t =>
                                !(t.verified_artifact_ids?.length) &&
                                ((t.optimistic_artifact_ids?.length ?? 0) > 0 ||
                                  (t.optimistic_evidence?.length ?? 0) > 0),
                            ).length;
                            return (
                              <div className="grid grid-cols-3 gap-2">
                                <div className="border border-black bg-[#151813] p-2.5">
                                  <div className="text-[10px] text-[#8e9988]">目录版本</div>
                                  <div className="mt-0.5 text-base font-bold text-[#e8ece1] tabular-nums">
                                    {scopedTargets.length}
                                  </div>
                                </div>
                                <div className="border border-black bg-[#151813] p-2.5">
                                  <div className="text-[10px] text-[#8e9988]">直接实测</div>
                                  <div className="mt-0.5 text-base font-bold text-[#7be068] tabular-nums">
                                    {direct}
                                  </div>
                                </div>
                                <div className="border border-black bg-[#151813] p-2.5">
                                  <div className="text-[10px] text-[#8e9988]">乐观兼容</div>
                                  <div className="mt-0.5 text-base font-bold text-[#5fd4f0] tabular-nums">
                                    {optimistic}
                                  </div>
                                </div>
                              </div>
                            );
                          })()}

                          {/* Recent Sync jobs for selected MC */}
                          {effectiveSelection.kind === 'mc' &&
                            syncJobs
                              .filter(j => j.mc_version === effectiveSelection.mc_version)
                              .map(job => (
                                <div
                                  key={job.id}
                                  className="border border-[#2e352a] bg-[#151813] p-2.5 space-y-1"
                                >
                                  <div className="font-semibold text-[#e8ece1]">
                                    同步任务 {job.id} ·{' '}
                                    <span className="text-[#8fdf76]">{validationLabel(job.status)}</span>
                                  </div>
                                  <div className="flex flex-wrap gap-x-3 gap-y-0.5 text-[11px] text-[#a4ad9f]">
                                    {job.lines.map(line => (
                                      <span key={line.loader}>
                                        {loaderName(line.loader)} · {validationLabel(line.status)}
                                        {line.count != null ? ` (${line.count})` : ''}
                                        {line.error ? `：${line.error}` : ''}
                                      </span>
                                    ))}
                                  </div>
                                </div>
                              ))}

                          {/* Target-scoped Runs */}
                          <div className="space-y-2 pt-1">
                            <div className="flex items-center justify-between text-[11px] text-[#8e9988]">
                              <span>相关验证记录（{selectedTargetRuns.length}）</span>
                            </div>
                            {selectedTargetRuns.length > 0 ? (
                              <RunDetail
                                key={selectedTargetRuns[0].id}
                                run={selectedTargetRuns[0]}
                                capabilities={catalog.capabilities}
                              />
                            ) : (
                              <p className="py-4 text-center text-[#717d6b]">暂无验证运行记录。</p>
                            )}
                          </div>
                        </div>
                      </>
                    )}
                  </section>
                )}

                {/* Inspector Mode 2: Active & All Runs */}
                {inspectorTab === 'runs' && (
                  <BridgeRunPanel
                    autoRunIds={autoJobs.flatMap(j => (j.current_run_id ? [j.current_run_id] : []))}
                    parentJobByRunId={
                      new Map(
                        autoJobs.flatMap(j => (j.current_run_id ? [[j.current_run_id, j.id] as const] : [])),
                      )
                    }
                    runs={runs}
                    capabilities={catalog.capabilities}
                  />
                )}

                {/* Inspector Mode 3: Auto-Match Jobs */}
                {inspectorTab === 'jobs' && (
                  <AutoMatchPanel jobs={autoJobs} syncJobs={syncJobs} capabilities={catalog.capabilities} />
                )}
              </div>
            </div>
          )}
        </div>
      )}

      {/* TAB 2: Bridge Files Inventory */}
      {mainTab === 'artifacts' && (
        <BridgeFilesSection embedded onRemoved={refresh} targetStats={artifactTargetStats} />
      )}

      {/* TAB 3: Validation Lab Settings & Test Instances Storage */}
      {mainTab === 'lab' && (
        <BridgeLabSettingsPanel onChanged={refresh} onOpenCache={onOpenCache} hasLiveJob={hasAnyLive} />
      )}

      {/* Auto-Match Launch Dialog */}
      {matchPreset && (
        <AutoMatchConfigDialog
          preset={matchPreset}
          mcVersions={mcVersions}
          targets={targets}
          labConfig={catalog?.lab_config}
          busy={busy}
          error={error}
          onClose={() => {
            setMatchPreset(null);
            setError('');
          }}
          onSubmit={req => void mutate('auto-match', req)}
        />
      )}

      {/* Manual Verify Artifact Dialog */}
      {verifyTarget && catalog && (
        <BridgeValidationDialog
          target={verifyTarget}
          artifacts={catalog.artifacts}
          busy={busy}
          error={error}
          onClose={() => {
            if (!busy) {
              setVerifyTarget(null);
              setError('');
            }
          }}
          verify={artifact_id => void mutate('verify', { ...verifyTarget, artifact_id })}
        />
      )}

      {/* Manual Unlisted Loader Version Dialog */}
      {manualTrialOpen && (
        <WorkspaceDialog
          compact
          title="验证未列出的加载器版本"
          onClose={() => setManualTrialOpen(false)}
          footer={
            <>
              <button
                type="button"
                className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                onClick={() => setManualTrialOpen(false)}
              >
                取消
              </button>
              <button
                type="button"
                className="mc-btn mc-btn-green ui-btn ui-btn-sm"
                disabled={blocked || !trialMc || !/^\d[0-9A-Za-z._+-]*$/.test(trialVersion.trim())}
                onClick={() => {
                  const loader_version = trialVersion.trim();
                  setManualTrialOpen(false);
                  setError('');
                  setVerifyTarget({ mc_version: trialMc, loader: trialLoader, loader_version });
                }}
              >
                选择文件验证
              </button>
            </>
          }
        >
          <div className="space-y-3 font-mono-code text-xs">
            <label className="flex flex-col gap-1 text-[#a4ad9f]">
              <span>MC 版本 (≥ 1.20)</span>
              <select
                aria-label="手动目标 MC 版本"
                className="mc-select !py-1"
                value={trialMc}
                onChange={e => setTrialMc(e.target.value)}
              >
                {mcVersions.map(v => (
                  <option key={v} value={v}>MC {v}</option>
                ))}
              </select>
            </label>
            <label className="flex flex-col gap-1 text-[#a4ad9f]">
              <span>加载器</span>
              <select
                aria-label="手动目标加载器"
                className="mc-select !py-1"
                value={trialLoader}
                onChange={e => setTrialLoader(e.target.value)}
              >
                {LOADER_IDS.map(l => (
                  <option key={l} value={l}>{loaderName(l)}</option>
                ))}
              </select>
            </label>
            <label className="flex flex-col gap-1 text-[#a4ad9f]">
              <span>准确的版本号</span>
              <input
                required
                maxLength={100}
                className="mc-input !py-1 w-full"
                placeholder="例如 0.16.10"
                value={trialVersion}
                onChange={e => setTrialVersion(e.target.value)}
              />
            </label>
          </div>
        </WorkspaceDialog>
      )}

      {cancelSync.dialog}
    </section>
  );
}
