import React, { useEffect, useRef, useState } from 'react';
import { AlertCircle, AlertTriangle, CheckCircle2, ChevronRight, Download, FileUp, Loader2, Package, RefreshCw, ShieldAlert, Upload, X } from 'lucide-react';
import { WorkspaceDialog } from './WorkspaceDialog';
import { ModCatalogDialog } from '../catalog/ModCatalogDialog';
import type { CatalogProvider } from '../catalog/catalog-api';
import type { AdditionPlan, AdditionTask, PlanDependency } from './modAdditionsTypes';

interface Props {
  instanceId: string;
  mcVersion: string;
  loader: string;
  onClose: () => void;
  onTaskStarted: (task: AdditionTask) => void;
  initialMode?: 'menu' | 'catalog' | 'upload';
  initialProject?: { provider: CatalogProvider; project_id: string };
  initialTaskId?: string;
}

class ApiError extends Error {
  constructor(message: string, public status?: number) {
    super(message);
  }
}

async function requestJson<T>(url: string, method = 'GET', body?: unknown, signal?: AbortSignal): Promise<T> {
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
    throw new ApiError(value?.message || (response.status === 401 ? '请重新登录' : '请求失败'), response.status);
  }
  return value;
}

const safeIconSrc = (url?: string | null) => {
  if (!url) return undefined;
  if (/^\/api\/instances\/[A-Za-z0-9_-]+\/mod-assets\/[A-Za-z0-9._-]+$/.test(url)) return url;
  try {
    const parsed = new URL(url);
    if (['https:', 'http:'].includes(parsed.protocol)) return parsed.href;
  } catch {
    // invalid url
  }
  return undefined;
};

const ModIconSmall: React.FC<{ url?: string | null }> = ({ url }) => {
  const src = safeIconSrc(url);
  return (
    <span aria-hidden="true" className="relative flex h-8 w-8 shrink-0 items-center justify-center overflow-hidden border border-black bg-[#151813] text-[#718465]">
      <Package size={16} />
      {src && <img key={src} src={src} alt="" className="absolute inset-0 h-full w-full object-contain" onError={e => { e.currentTarget.style.display = 'none'; }} />}
    </span>
  );
};

export const ModAdditionsDialog: React.FC<Props> = ({
  instanceId,
  mcVersion,
  loader,
  onClose,
  onTaskStarted,
  initialMode = 'menu',
  initialProject,
  initialTaskId,
}) => {
  const base = `/api/instances/${encodeURIComponent(instanceId)}/mods/additions`;
  const [view, setView] = useState<'menu' | 'catalog' | 'upload' | 'preparing' | 'plan'>(
    initialTaskId ? 'preparing' : initialProject ? 'catalog' : initialMode
  );

  // Synchronous guards & cancellation refs
  const busyRef = useRef(false);
  const epoch = useRef(0);
  const mountedRef = useRef(true);
  const abortRef = useRef<AbortController | null>(null);
  const xhrRef = useRef<XMLHttpRequest | null>(null);
  const pollTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  // Community catalog context
  const [catalogOpen, setCatalogOpen] = useState(initialMode === 'catalog' || Boolean(initialProject));

  // Prepare & Task polling state
  const [activeTask, setActiveTask] = useState<AdditionTask | null>(null);
  const [prepareError, setPrepareError] = useState('');

  // Plan & Confirmation state
  const [plan, setPlan] = useState<AdditionPlan | null>(null);
  const [togglingDeps, setTogglingDeps] = useState(false);
  const [acknowledgedRisks, setAcknowledgedRisks] = useState<Set<string>>(new Set());
  const [commitError, setCommitError] = useState('');
  const [committing, setCommitting] = useState(false);
  const [commitLocked, setCommitLocked] = useState(false);

  // Upload state
  const [selectedFile, setSelectedFile] = useState<File | null>(null);
  const [uploadProgress, setUploadProgress] = useState(0);
  const [uploading, setUploading] = useState(false);
  const [uploadError, setUploadError] = useState('');
  const fileInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    epoch.current += 1;
    const currentEpoch = epoch.current;
    mountedRef.current = true;

    if (initialTaskId) {
      setView('preparing');
      void pollTask(initialTaskId, currentEpoch);
    }

    return () => {
      mountedRef.current = false;
      epoch.current += 1;
      abortRef.current?.abort();
      if (xhrRef.current) {
        xhrRef.current.abort();
        xhrRef.current = null;
      }
      if (pollTimer.current) {
        clearTimeout(pollTimer.current);
        pollTimer.current = null;
      }
      busyRef.current = false;
    };
  }, [initialTaskId, instanceId]);

  // Poll task until plan_ready or terminal
  const pollTask = async (taskId: string, expectedEpoch: number) => {
    if (!mountedRef.current || epoch.current !== expectedEpoch) return;

    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;

    try {
      const task = await requestJson<AdditionTask>(`${base}/tasks/${encodeURIComponent(taskId)}`, 'GET', undefined, controller.signal);
      if (!mountedRef.current || epoch.current !== expectedEpoch) return;
      setActiveTask(task);

      if (task.status === 'failed' || task.status === 'cancelled' || task.status === 'interrupted') {
        setPrepareError(task.error || '任务处理失败，请查看任务日志');
        return;
      }

      if (task.status === 'succeeded' && task.phase === 'plan_ready') {
        if (task.plan) {
          setPlan(task.plan);
          setAcknowledgedRisks(new Set());
          setCommitError('');
          setView('plan');
        } else {
          setPrepareError('任务阶段已就绪，但服务端未返回可用计划对象，请重新获取');
        }
        return;
      }

      if (task.status === 'succeeded' && !task.plan) {
        if (task.kind === 'install' || task.kind === 'recovery_accept') {
          onTaskStarted(task);
          onClose();
          return;
        }
        setPrepareError('准备任务已成功结束，但未携带安装计划，请重新发起');
        return;
      }

      if (task.status === 'running' || task.status === 'queued') {
        pollTimer.current = setTimeout(() => void pollTask(taskId, expectedEpoch), 1500);
      }
    } catch (err) {
      if (!mountedRef.current || epoch.current !== expectedEpoch || controller.signal.aborted) return;
      setPrepareError(err instanceof Error ? err.message : '无法获取任务状态');
    }
  };

  // 1. Community version selected from catalog
  const handleSelectVersion = async (target: { provider: CatalogProvider; project_id: string; version_id: string }) => {
    if (busyRef.current) return;
    busyRef.current = true;
    const currentEpoch = epoch.current;

    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;

    setCatalogOpen(false);
    setView('preparing');
    setPrepareError('');
    setActiveTask(null);
    setPlan(null);

    try {
      const task = await requestJson<AdditionTask>(`${base}/prepare`, 'POST', {
        provider: target.provider,
        project_id: target.project_id,
        version_id: target.version_id,
        include_dependencies: true,
      }, controller.signal);

      if (!mountedRef.current || epoch.current !== currentEpoch) return;

      // Notify parent immediately when task is returned!
      onTaskStarted(task);
      setActiveTask(task);
      void pollTask(task.id, currentEpoch);
    } catch (err) {
      if (!mountedRef.current || epoch.current !== currentEpoch || controller.signal.aborted) return;
      setPrepareError(err instanceof Error ? err.message : '发起准备任务失败');
    } finally {
      if (mountedRef.current && epoch.current === currentEpoch) {
        busyRef.current = false;
      }
    }
  };

  // 2. Upload file selected
  const handleUploadSubmit = () => {
    if (!selectedFile || busyRef.current || uploading) return;
    busyRef.current = true;
    const currentEpoch = epoch.current;

    setUploading(true);
    setUploadError('');
    setUploadProgress(0);

    if (xhrRef.current) {
      xhrRef.current.abort();
    }
    const xhr = new XMLHttpRequest();
    xhrRef.current = xhr;
    xhr.open('POST', `${base}/upload`);
    xhr.withCredentials = true;
    xhr.setRequestHeader('X-MCS-Request', '1');

    xhr.upload.onprogress = event => {
      if (event.lengthComputable && mountedRef.current && epoch.current === currentEpoch) {
        setUploadProgress(Math.round((event.loaded / event.total) * 100));
      }
    };

    xhr.onload = () => {
      if (!mountedRef.current || epoch.current !== currentEpoch) return;
      busyRef.current = false;
      setUploading(false);

      if (xhr.status < 200 || xhr.status >= 300) {
        let msg = '上传检验未确认';
        try {
          const body = JSON.parse(xhr.responseText);
          if (body?.message) msg = body.message;
        } catch { /* unknown outcome */ }
        setUploadError(`${msg}（服务端可能已接收并启动任务，请检查任务状态，切勿盲目重复上传）`);
        return;
      }

      try {
        const task: AdditionTask = JSON.parse(xhr.responseText);
        onTaskStarted(task);
        setActiveTask(task);
        setView('preparing');
        void pollTask(task.id, currentEpoch);
      } catch {
        setUploadError('响应解析失败，但后台可能已接收并启动检查任务，请查看任务状态，切勿重复上传');
      }
    };

    xhr.onerror = () => {
      if (!mountedRef.current || epoch.current !== currentEpoch) return;
      busyRef.current = false;
      setUploading(false);
      setUploadError('网络连接中断，操作结果待核实（服务端可能已收完并启动检验任务，请检查任务状态，切勿盲目重复提交）');
    };

    xhr.onabort = () => {
      if (!mountedRef.current || epoch.current !== currentEpoch) return;
      busyRef.current = false;
      setUploading(false);
    };

    const formData = new FormData();
    formData.append('file', selectedFile);
    xhr.send(formData);
  };

  // 3. Toggle include_dependencies in plan
  const handleToggleIncludeDeps = async (nextInclude: boolean) => {
    if (!plan || busyRef.current || togglingDeps || committing) return;
    busyRef.current = true;
    const currentEpoch = epoch.current;

    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;

    setTogglingDeps(true);
    setCommitError('');
    try {
      const updatedPlan = await requestJson<AdditionPlan>(`${base}/plans/${encodeURIComponent(plan.plan_id)}/select`, 'POST', {
        include_dependencies: nextInclude,
      }, controller.signal);

      if (!mountedRef.current || epoch.current !== currentEpoch) return;
      setPlan(updatedPlan);
      setAcknowledgedRisks(new Set());
    } catch (err) {
      if (!mountedRef.current || epoch.current !== currentEpoch || controller.signal.aborted) return;
      if (err instanceof ApiError && (err.status === 409 || err.status === 410)) {
        setPlan(null);
        setCommitError('安装计划已过期或环境已变化，已清除失效计划，请关闭后重新发起。');
      } else {
        setCommitError(err instanceof Error ? err.message : '更新依赖选择失败');
      }
    } finally {
      if (mountedRef.current && epoch.current === currentEpoch) {
        busyRef.current = false;
        setTogglingDeps(false);
      }
    }
  };

  // 4. Commit plan
  const handleCommit = async () => {
    if (!plan || busyRef.current || committing || commitLocked || plan.blockers.length > 0) return;

    // Check local plan expiry
    if (plan.expires_at_ms && Date.now() >= plan.expires_at_ms) {
      setPlan(null);
      setCommitError('安装计划已过期，已清除当前失效计划，请关闭后重新发起。');
      return;
    }

    // Check all risks acknowledged
    if (plan.risks.some(r => !acknowledgedRisks.has(r.code))) {
      setCommitError('请先勾选确认全部风险事项');
      return;
    }

    busyRef.current = true;
    const currentEpoch = epoch.current;

    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;

    setCommitting(true);
    setCommitError('');

    try {
      const task = await requestJson<AdditionTask>(`${base}/commit`, 'POST', {
        plan_id: plan.plan_id,
        confirmation_token: plan.confirmation_token,
        acknowledge_risks: Array.from(acknowledgedRisks),
      }, controller.signal);

      if (!mountedRef.current || epoch.current !== currentEpoch) return;
      onTaskStarted(task);
      onClose();
    } catch (err) {
      if (!mountedRef.current || epoch.current !== currentEpoch) return;

      if (err instanceof ApiError && (err.status === 409 || err.status === 410)) {
        // Plan expired or invalidated: clean up plan and allow re-starting
        setPlan(null);
        busyRef.current = false;
        setCommitting(false);
        setCommitError('安装计划已过期或环境已变化，已清除失效计划，请关闭后重新发起。');
      } else {
        // Unknown outcome (network error, 5xx, or parse failure):
        // Lock duplicate submit to avoid blindly re-submitting!
        setPlan(null);
        setCommitting(false);
        setCommitLocked(true);
        setCommitError(`提交结果待核实（${err instanceof Error ? err.message : '网络或服务异常'}）。为防重复操作已锁定提交，请前往任务日志查看实际处理状态。`);
      }
    }
  };

  // Catalog view (reuses ModCatalogDialog)
  if (view === 'catalog' || catalogOpen) {
    return (
      <ModCatalogDialog
        key={`${instanceId}:${mcVersion}:${loader}:${initialProject ? `${initialProject.provider}:${initialProject.project_id}` : 'browse'}`}
        onClose={() => {
          setCatalogOpen(false);
          if (initialProject) onClose();
          else setView('menu');
        }}
        installContext={{
          instanceId,
          mcVersion,
          loader,
          onSelectVersion: handleSelectVersion,
          initialProject,
        }}
      />
    );
  }

  // Preparing view (task polling progress)
  if (view === 'preparing') {
    const additionPhaseText = (task?: AdditionTask | null) => {
      if (!task) return '正在检查模组与依赖…';
      if (task.status === 'failed') return '准备失败';
      if (task.status === 'cancelled') return '已取消';
      if (task.status === 'interrupted') return '已中断';
      if (task.status === 'succeeded') {
        return task.phase === 'plan_ready' ? '安装计划已就绪' : '已完成';
      }
      if (task.phase === 'draining_mod_scan' || (task.cancel_requested && task.phase === 'waiting_mod_scan')) {
        return '正在结束准备，等待扫描完成…';
      }
      if (task.cancel_requested) {
        return '正在结束当前准备任务…';
      }
      switch (task.phase) {
        case 'waiting_mod_scan': return '正在等待前置模组扫描与分析完成…';
        case 'draining_mod_scan': return '正在结束准备，等待扫描完成…';
        case 'verifying_inventory': return '正在重新核对本地模组文件清单…';
        case 'staging_candidates': return '正在下载候选文件并校验…';
        case 'inspecting': return '正在读取模组信息与校验文件…';
        case 'diagnosing': return '正在检查环境兼容性与依赖关系…';
        case 'plan_ready': return '安装计划已就绪';
        case 'finalizing': return '正在完成安装并更新配置…';
        case 'recovering': return '正在确认恢复状态…';
        case 'queued': return '正在排队等待处理…';
        case 'running': return '正在处理中，请稍候…';
        default: return '正在检查兼容性，请稍候…';
      }
    };

    return (
      <WorkspaceDialog
        title={activeTask?.kind === 'recovery_accept' ? '确认模组恢复' : '准备安装计划'}
        compact
        onClose={onClose}
        footer={
          prepareError ? (
            <div className="flex w-full items-center justify-between gap-3">
              <button
                type="button"
                onClick={() => {
                  setPrepareError('');
                  if (initialProject) {
                    setCatalogOpen(true);
                    setView('catalog');
                  } else {
                    setView('menu');
                  }
                }}
                className="mc-btn mc-btn-gray !px-3 !py-1.5 text-xs"
              >
                返回重选
              </button>
              <button type="button" onClick={onClose} className="mc-btn mc-btn-gray !px-3 !py-1.5 text-xs">
                关闭
              </button>
            </div>
          ) : (
            <div className="flex w-full items-center justify-between text-xs text-[#8e9988]">
              <span>关闭窗口不会取消后台正在执行的检查任务</span>
              <button type="button" onClick={onClose} className="mc-btn mc-btn-gray !px-3 !py-1 text-xs">
                在后台运行
              </button>
            </div>
          )
        }
      >
        <div className="space-y-4">
          <div className="flex items-center gap-3">
            {prepareError ? (
              <AlertCircle size={24} className="shrink-0 text-[#edb49a]" />
            ) : (
              <Loader2 size={24} className="shrink-0 animate-spin text-[#87cf69]" />
            )}
            <div>
              <h4 className="font-pixel text-sm text-[#e5c158]">
                {prepareError
                  ? '准备安装计划未完成'
                  : activeTask && ['queued', 'running'].includes(activeTask.status) && (activeTask.phase === 'draining_mod_scan' || (activeTask.cancel_requested && activeTask.phase === 'waiting_mod_scan'))
                  ? '正在结束准备，等待扫描完成…'
                  : activeTask?.kind === 'upload_inspect'
                  ? '正在检查上传模组…'
                  : activeTask?.kind === 'recovery_accept'
                  ? '正在确认恢复状态…'
                  : '正在检查模组与依赖…'}
              </h4>
              {!prepareError && (
                <p className="mt-1 text-xs text-[#8e9988]">
                  {additionPhaseText(activeTask)}
                </p>
              )}
              {activeTask?.id && (
                <p className="mt-1 font-mono-code text-[10px] text-[#718465]">
                  任务 #{activeTask.id.slice(0, 8)}
                </p>
              )}
            </div>
          </div>

          {prepareError && (
            <div role="alert" className="border border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a]">
              <p>{prepareError}</p>
            </div>
          )}
        </div>
      </WorkspaceDialog>
    );
  }

  // Plan confirmation view (also handles invalidated/expired plan or unknown-outcome lock when plan becomes null)
  if (view === 'plan') {
    const hasBlockers = plan ? plan.blockers.length > 0 : false;
    const allRisksChecked = plan ? plan.risks.every(r => acknowledgedRisks.has(r.code)) : false;
    const isRequiredDep = (d: PlanDependency) => d.required ?? (d.relation === 'required');
    const isMissingDep = (d: PlanDependency) => {
      const s = d.state || d.status;
      return s === 'missing' || s === 'unknown';
    };
    const isDownloadableCandidate = (d: PlanDependency) => {
      const hasProvider = Boolean(d.provider && d.provider.trim());
      const hasTarget = Boolean((d.project_id && d.project_id.trim()) || (d.version_id && d.version_id.trim()));
      const hasFile = Boolean(d.file && d.file.trim());
      return (hasProvider && hasTarget && hasFile) || d.will_install;
    };

    const downloadableMissingDeps = plan
      ? plan.dependencies.filter(d => isRequiredDep(d) && isMissingDep(d) && isDownloadableCandidate(d))
      : [];
    const unresolvableMissingDeps = plan
      ? plan.dependencies.filter(d => isRequiredDep(d) && isMissingDep(d) && !isDownloadableCandidate(d))
      : [];
    const optionalDeps = plan
      ? plan.dependencies.filter(d => !isRequiredDep(d) && d.relation === 'optional')
      : [];
    const isPlanExpired = Boolean(plan?.expires_at_ms && Date.now() >= plan.expires_at_ms);

    return (
      <WorkspaceDialog
        title="确认安装模组计划"
        wide
        onClose={onClose}
        footer={
          <div className="flex w-full flex-wrap items-center justify-between gap-3">
            <div className="text-xs text-[#8e9988]">
              {commitLocked ? (
                <span className="text-[#e07a5f]">⚠️ 提交结果待核实，已锁定重复提交</span>
              ) : !plan || isPlanExpired ? (
                <span className="text-[#e07a5f]">⚠️ 计划已失效，请重新选择</span>
              ) : hasBlockers ? (
                <span className="font-medium text-[#f09c9c]">⚠️ 存在阻塞项，无法安装</span>
              ) : !allRisksChecked ? (
                <span className="text-[#e5aa95]">⚠️ 尚有未勾选确认的风险事项</span>
              ) : (
                <span className="text-[#9bd983]">✓ 检查完成，确认后开始安装</span>
              )}
            </div>
            <div className="flex flex-wrap items-center gap-2">
              {!commitLocked && (
                <button
                  type="button"
                  disabled={committing || togglingDeps}
                  onClick={() => {
                    setPlan(null);
                    setCommitError('');
                    if (initialProject) {
                      setCatalogOpen(true);
                      setView('catalog');
                    } else {
                      setView('menu');
                    }
                  }}
                  className="mc-btn mc-btn-gray !px-3.5 !py-2 text-xs"
                >
                  重新选择
                </button>
              )}
              <button
                type="button"
                disabled={committing}
                onClick={onClose}
                className="mc-btn mc-btn-gray !px-4 !py-2 text-xs"
              >
                关闭
              </button>
              <button
                type="button"
                disabled={!plan || hasBlockers || !allRisksChecked || committing || togglingDeps || commitLocked || isPlanExpired}
                onClick={() => void handleCommit()}
                className="mc-btn mc-btn-green gap-2 !px-4 !py-2 text-xs font-bold"
              >
                {committing ? (
                  <>
                    <Loader2 size={14} className="animate-spin" />
                    提交安装中…
                  </>
                ) : commitLocked ? (
                  '提交已锁定'
                ) : !plan || isPlanExpired ? (
                  '计划已过期'
                ) : (
                  <>
                    <CheckCircle2 size={14} />
                    确认并开始安装
                  </>
                )}
              </button>
            </div>
          </div>
        }
      >
        <div className="space-y-4">
          {plan && (
            <>
              {/* Target mod card */}
              <div className="border-2 border-black bg-[#1d231b] p-4 flex items-start gap-4">
                <ModIconSmall url={plan.target_mod.icon_url} />
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <h3 className="font-pixel text-sm text-[#e5c158] break-words">
                      {plan.target_mod.name || plan.target_mod.file_name || '目标模组'}
                    </h3>
                    {plan.target_mod.version && (
                      <span className="font-mono-code text-[11px] text-[#96a58c]">
                        v{plan.target_mod.version}
                      </span>
                    )}
                  </div>
                  <p className="mt-1 font-mono-code text-xs text-[#8e9988] break-all">
                    {plan.target_mod.file_name || '待写入模组文件'}
                    {(plan.target_mod.size_bytes ?? plan.target_mod.size) ? ` · ${(((plan.target_mod.size_bytes ?? plan.target_mod.size)!) / 1024 / 1024).toFixed(2)} MiB` : ''}
                  </p>
                </div>
              </div>

              {/* Blockers Alert */}
              {hasBlockers && (
                <div role="alert" className="border-2 border-[#802f2f] bg-[#291414] p-3 text-xs text-[#f09c9c] space-y-2">
                  <div className="flex items-center gap-2 font-bold text-[#f7adad]">
                    <ShieldAlert size={16} className="shrink-0" />
                    <span>无法继续安装：存在阻塞性冲突</span>
                  </div>
                  <ul className="list-disc pl-5 space-y-1">
                    {plan.blockers.map((blocker, idx) => (
                      <li key={idx}>{blocker}</li>
                    ))}
                  </ul>
                </div>
              )}

              {/* Warnings */}
              {plan.warnings.length > 0 && (
                <div role="status" className="border border-[#685333] bg-[#2b251a] p-3 text-xs text-[#ebd29a] space-y-1.5">
                  <div className="flex items-center gap-2 font-medium text-[#f2bf79]">
                    <AlertTriangle size={15} className="shrink-0" />
                    <span>安装注意事项</span>
                  </div>
                  <ul className="list-disc pl-5 space-y-0.5 text-[11px] text-[#dec38c]">
                    {plan.warnings.map((w, idx) => (
                      <li key={idx}>{w}</li>
                    ))}
                  </ul>
                </div>
              )}

              {/* Dependencies Section */}
              <div className="border-2 border-black bg-[#1a2017] p-4 space-y-3">
                <div className="flex flex-wrap items-center justify-between gap-3 border-b border-[#2b3b23] pb-2">
                  <h4 className="font-pixel text-xs text-[#c6d6bb]">
                    关联依赖分析（共 {plan.dependencies.length} 项）
                  </h4>
                  {downloadableMissingDeps.length > 0 && (
                    <label className="flex items-center gap-2 text-xs text-[#cad8c2] cursor-pointer">
                      <input
                        type="checkbox"
                        checked={plan.include_dependencies}
                        disabled={togglingDeps || committing || commitLocked}
                        onChange={e => void handleToggleIncludeDeps(e.target.checked)}
                        className="accent-[#87cf69]"
                      />
                      <span>同时补齐可下载的必需依赖（{downloadableMissingDeps.length} 项）</span>
                    </label>
                  )}
                </div>

                {plan.dependencies.length === 0 ? (
                  <p className="text-xs text-[#8e9988] py-2">此模组未声明依赖或已完全就绪。</p>
                ) : (
                  <div className="overflow-x-auto">
                    <table className="w-full text-left text-xs">
                      <thead className="bg-[#12170f] text-[#8e9988]">
                        <tr>
                          <th className="p-2">依赖名称 / 文件</th>
                          <th className="p-2">关系类型</th>
                          <th className="p-2">当前环境状态</th>
                          <th className="p-2">计划动作</th>
                        </tr>
                      </thead>
                      <tbody>
                        {plan.dependencies.map((dep, idx) => {
                          const depName = dep.name || dep.id || dep.key || '未知依赖';
                          const depState = dep.state || dep.status || 'unknown';
                          const isRequired = isRequiredDep(dep);
                          const isSatisfied = depState === 'satisfied';
                          const stateLabel = isSatisfied
                            ? '已安装满足'
                            : depState === 'missing'
                            ? '尚未安装'
                            : depState === 'disabled'
                            ? '已停用'
                            : depState === 'conflict'
                            ? '版本冲突'
                            : depState === 'unknown'
                            ? '未知状态'
                            : depState;
                          const canAuto = isDownloadableCandidate(dep);

                          return (
                            <tr key={dep.id || dep.key || `${idx}`} className="border-t border-[#263121] text-[#9cae91]">
                              <td className="p-2">
                                <div className="flex items-center gap-2">
                                  <ModIconSmall url={dep.icon_url} />
                                  <div className="min-w-0">
                                    <span className="font-medium text-[#cad8c2] break-words">{depName}</span>
                                    {dep.file && <div className="font-mono-code text-[10px] text-[#7b8a72]">{dep.file}</div>}
                                  </div>
                                </div>
                              </td>
                              <td className="p-2 whitespace-nowrap">
                                <span className={`inline-block px-1.5 py-0.2 border text-[10px] ${isRequired ? 'border-[#446b33] bg-[#1e2e17] text-[#9bd983]' : 'border-[#33566b] bg-[#162732] text-[#86c5e8]'}`}>
                                  {isRequired ? '必需依赖' : '可选推荐'}
                                </span>
                              </td>
                              <td className="p-2 whitespace-nowrap">
                                <span className={`font-mono-code ${isSatisfied ? 'text-[#94c77c]' : depState === 'missing' ? 'text-[#e07a5f]' : 'text-[#e5c158]'}`}>
                                  {stateLabel}
                                </span>
                              </td>
                              <td className="p-2 whitespace-nowrap">
                                {dep.will_install ? (
                                  <span className="text-[#87cf69] font-medium">确认后安装</span>
                                ) : isSatisfied ? (
                                  <span className="text-[#8e9988]">无需重复安装</span>
                                ) : isRequired ? (
                                  canAuto ? (
                                    <span className="text-[#dec38c]">未勾选确认安装</span>
                                  ) : (
                                    <span className="text-[#e07a5f]">缺少可信下载来源，需要手动补齐</span>
                                  )
                                ) : (
                                  <span className="text-[#8e9988]">可选（不下载）</span>
                                )}
                              </td>
                            </tr>
                          );
                        })}
                      </tbody>
                    </table>
                  </div>
                )}

                {unresolvableMissingDeps.length > 0 && (
                  <p className="text-[11px] text-[#dec38c] border-t border-[#263121] pt-2">
                    ⚠️ 提示：其中 {unresolvableMissingDeps.length} 项必需依赖缺少可信下载来源，需要手动上传对应模组文件补齐。
                  </p>
                )}
                {optionalDeps.length > 0 && (
                  <p className="text-[11px] text-[#8e9988] border-t border-[#263121] pt-2">
                    💡 提示：可选依赖本轮不自动安装，仅列出说明；请根据玩法需要自行决定是否单独安装。
                  </p>
                )}
              </div>

              {/* Risks acknowledgment */}
              {plan.risks.length > 0 && (
                <div className="border border-[#7a4833] bg-[#291b16] p-4 text-xs space-y-3">
                  <div className="flex items-center gap-2 font-bold text-[#e5aa95]">
                    <AlertCircle size={16} className="shrink-0" />
                    <span>风险事项确认（请逐一核对并勾选）：</span>
                  </div>
                  <div className="space-y-2">
                    {plan.risks.map(risk => (
                      <label key={risk.code} className="flex items-start gap-2.5 cursor-pointer text-[#e8c3b5]">
                        <input
                          type="checkbox"
                          checked={acknowledgedRisks.has(risk.code)}
                          onChange={e => {
                            const next = new Set(acknowledgedRisks);
                            if (e.target.checked) next.add(risk.code);
                            else next.delete(risk.code);
                            setAcknowledgedRisks(next);
                          }}
                          className="mt-0.5 accent-[#e5aa95]"
                        />
                        <span className="leading-5">{risk.message}</span>
                      </label>
                    ))}
                  </div>
                </div>
              )}
            </>
          )}

          {commitError && (
            <p role="alert" className="border border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a]">
              {commitError}
            </p>
          )}
        </div>
      </WorkspaceDialog>
    );
  }

  // Upload view
  if (view === 'upload') {
    const handleFileSelect = (file?: File | null) => {
      if (!file) return;
      if (!file.name.toLowerCase().endsWith('.jar')) {
        setUploadError('仅允许上传 .jar 模组文件');
        setSelectedFile(null);
        return;
      }
      if (file.size > 256 * 1024 * 1024) {
        setUploadError('文件大小超出 256 MiB 限制');
        setSelectedFile(null);
        return;
      }
      setSelectedFile(file);
      setUploadError('');
    };

    return (
      <WorkspaceDialog
        title="自定义上传模组"
        compact
        onClose={onClose}
        footer={
          <div className="flex w-full flex-wrap items-center justify-between gap-3">
            <button type="button" onClick={() => setView('menu')} disabled={uploading} className="mc-btn mc-btn-gray !px-3 !py-1.5 text-xs">
              返回新增方式
            </button>
            <div className="flex items-center gap-2">
              <button type="button" onClick={onClose} disabled={uploading} className="mc-btn mc-btn-gray !px-3 !py-1.5 text-xs">
                取消
              </button>
              <button
                type="button"
                disabled={!selectedFile || uploading}
                onClick={handleUploadSubmit}
                className="mc-btn mc-btn-green gap-2 !px-4 !py-1.5 text-xs font-bold"
              >
                {uploading ? <Loader2 size={14} className="animate-spin" /> : <Upload size={14} />}
                上传并检查
              </button>
            </div>
          </div>
        }
      >
        <div className="space-y-4">
          <p className="text-xs text-[#bdc7b7] leading-6">
            请选择本地 .jar 模组文件（不超过 256 MiB），检查兼容性与依赖后确认安装。
          </p>

          {/* File picker & drop zone */}
          <div
            role="button"
            tabIndex={0}
            aria-label="选择或拖拽 .jar 模组文件"
            onClick={() => fileInputRef.current?.click()}
            onKeyDown={e => {
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                fileInputRef.current?.click();
              }
            }}
            onDragOver={e => {
              e.preventDefault();
              e.stopPropagation();
            }}
            onDrop={e => {
              e.preventDefault();
              e.stopPropagation();
              handleFileSelect(e.dataTransfer.files?.[0]);
            }}
            className="border-2 border-dashed border-[#46543b] hover:border-[#87cf69] focus-visible:outline focus-visible:outline-2 focus-visible:outline-[#87cf69] bg-[#12170f] p-6 text-center cursor-pointer transition-colors"
          >
            <FileUp size={32} className="mx-auto text-[#8e9988] mb-2" />
            <p className="text-xs text-[#cad8c2] font-medium break-all">
              {selectedFile ? selectedFile.name : '点击选择或拖拽 .jar 模组文件到此处'}
            </p>
            {selectedFile && (
              <p className="text-[11px] text-[#8e9988] mt-1 font-mono-code">
                大小：{(selectedFile.size / 1024 / 1024).toFixed(2)} MiB
              </p>
            )}
            <input
              ref={fileInputRef}
              type="file"
              accept=".jar"
              className="hidden"
              onChange={e => handleFileSelect(e.target.files?.[0])}
            />
          </div>

          {uploading && (
            <div className="space-y-1.5">
              <div className="flex justify-between text-xs text-[#8e9988]">
                <span>正在上传文件…</span>
                <span>{uploadProgress}%</span>
              </div>
              <div className="h-1.5 overflow-hidden rounded bg-[#293225]">
                <div className="h-full bg-[#80bf62] transition-all" style={{ width: `${uploadProgress}%` }} />
              </div>
            </div>
          )}

          {uploadError && (
            <p role="alert" className="text-xs text-[#edb49a]">
              ⚠️ {uploadError}
            </p>
          )}
        </div>
      </WorkspaceDialog>
    );
  }

  // Initial Menu Choice Dialog
  return (
    <WorkspaceDialog
      title="新增模组"
      compact
      onClose={onClose}
      footer={
        <div className="flex w-full justify-end">
          <button type="button" onClick={onClose} className="mc-btn mc-btn-gray !px-3 !py-1.5 text-xs">
            取消
          </button>
        </div>
      }
    >
      <div className="space-y-4">
        <p className="text-xs text-[#bdc7b7] leading-6">
          当前环境：<span className="font-mono-code text-[#a2de87]">Minecraft {mcVersion} · {loader}</span>
          <br />选择版本或上传文件后，将先检查兼容性与依赖，检查完成后确认安装。
        </p>

        <div className="grid gap-3 sm:grid-cols-2">
          {/* Card 1: Community Download */}
          <button
            type="button"
            onClick={() => setView('catalog')}
            className="group flex flex-col items-start border-2 border-black bg-[#1a2017] hover:bg-[#252f20] hover:border-[#87cf69] p-4 text-left transition-colors"
          >
            <div className="flex items-center gap-2 text-[#87cf69]">
              <Download size={18} />
              <span className="font-pixel text-xs text-[#e5c158] group-hover:text-[#f2d87e]">社区模组下载</span>
            </div>
            <p className="text-[11px] text-[#8e9988] mt-2 leading-relaxed">
              从 CurseForge 或 Modrinth 搜索适配当前环境的模组并选择版本。
            </p>
          </button>

          {/* Card 2: Custom Upload */}
          <button
            type="button"
            onClick={() => setView('upload')}
            className="group flex flex-col items-start border-2 border-black bg-[#1a2017] hover:bg-[#252f20] hover:border-[#87cf69] p-4 text-left transition-colors"
          >
            <div className="flex items-center gap-2 text-[#87cf69]">
              <Upload size={18} />
              <span className="font-pixel text-xs text-[#e5c158] group-hover:text-[#f2d87e]">自定义上传</span>
            </div>
            <p className="text-[11px] text-[#8e9988] mt-2 leading-relaxed">
              上传本地已有的 .jar 模组文件（不超过 256 MiB）。
            </p>
          </button>
        </div>
      </div>
    </WorkspaceDialog>
  );
};
