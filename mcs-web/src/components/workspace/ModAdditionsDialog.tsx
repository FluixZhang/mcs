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

      if (task.phase === 'plan_ready') {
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
        if (task.kind === 'install') {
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
        setUploadError('响应解析失败，但服务端可能已启动暂存检验，请查看任务状态');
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
        setCommitLocked(true);
        setCommitError(`提交结果未知（${err instanceof Error ? err.message : '网络或服务异常'}）。为避免重复提交，操作已锁定，请关闭弹窗并查看任务日志核实实际状态。`);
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
    return (
      <WorkspaceDialog title={activeTask?.kind === 'recovery_accept' ? "确认模组恢复" : "准备安装计划"} compact onClose={onClose}>
        <div className="p-4 space-y-4">
          <div className="flex items-center gap-3">
            <Loader2 size={24} className="animate-spin text-[#87cf69]" />
            <div>
              <h4 className="font-pixel text-sm text-[#e5c158]">
                {activeTask?.kind === 'upload_inspect'
                  ? '正在检验上传模组…'
                  : activeTask?.kind === 'recovery_accept'
                  ? '正在确认恢复现状…'
                  : '正在分析模组与依赖…'}
              </h4>
              <p className="text-xs text-[#8e9988] mt-1">
                {activeTask?.phase === 'staging_candidates'
                  ? '正在下载候选文件到临时隔离区用于校验…'
                  : activeTask?.phase === 'finalizing'
                  ? '正在收尾持久化状态…'
                  : activeTask?.phase === 'recovering'
                  ? '正在确认恢复目录现状…'
                  : activeTask?.phase || '正在服务端安全暂存并运行兼容性分析，请稍候…'}
              </p>
            </div>
          </div>
          <div className="border border-[#384831] bg-[#141a12] p-2.5 text-xs text-[#a2b596] leading-relaxed">
            ℹ️ <span className="font-medium text-[#c8d6bf]">安全流程说明</span>：预检可能先下载候选文件到临时目录用于校验；只有确认后才写入 mods，暂存不代表已安装。
          </div>

          {prepareError && (
            <div role="alert" className="border border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a]">
              <p>{prepareError}</p>
              <div className="mt-3 flex gap-2">
                <button type="button" onClick={() => setView('menu')} className="mc-btn mc-btn-gray !px-3 !py-1 text-xs">
                  返回
                </button>
              </div>
            </div>
          )}

          <div className="border-t border-[#263121] pt-3 flex justify-between items-center text-xs text-[#8e9988]">
            <span>关闭此窗口不会中断后台分析任务。</span>
            <button type="button" onClick={onClose} className="mc-btn mc-btn-gray !px-3 !py-1 text-xs">
              在后台运行
            </button>
          </div>
        </div>
      </WorkspaceDialog>
    );
  }

  // Plan confirmation view
  if (view === 'plan' && plan) {
    const hasBlockers = plan.blockers.length > 0;
    const allRisksChecked = plan.risks.every(r => acknowledgedRisks.has(r.code));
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

    const downloadableMissingDeps = plan.dependencies.filter(
      d => isRequiredDep(d) && isMissingDep(d) && isDownloadableCandidate(d)
    );
    const unresolvableMissingDeps = plan.dependencies.filter(
      d => isRequiredDep(d) && isMissingDep(d) && !isDownloadableCandidate(d)
    );
    const optionalDeps = plan.dependencies.filter(d => !isRequiredDep(d) && d.relation === 'optional');
    const isPlanExpired = Boolean(plan.expires_at_ms && Date.now() >= plan.expires_at_ms);

    return (
      <WorkspaceDialog title="确认安装模组计划" wide onClose={onClose}>
        <div className="p-4 sm:p-5 space-y-5">
          {/* Security workflow notice */}
          <div className="border border-[#384831] bg-[#141a12] p-3 text-xs text-[#a2b596] leading-relaxed">
            ℹ️ <span className="font-medium text-[#c8d6bf]">流程说明</span>：预检可能先下载候选文件到临时目录用于校验；只有确认后才写入 mods，暂存不代表已安装。
          </div>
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

          {commitError && (
            <p role="alert" className="border border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a]">
              {commitError}
            </p>
          )}

          {/* Footer action buttons */}
          <div className="flex flex-wrap justify-end gap-3 pt-3 border-t border-[#2b3b23]">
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
              disabled={hasBlockers || !allRisksChecked || committing || togglingDeps || commitLocked || isPlanExpired}
              onClick={() => void handleCommit()}
              className="mc-btn mc-btn-green gap-2 !px-4 !py-2 text-xs font-bold"
            >
              {committing ? (
                <>
                  <Loader2 size={14} className="animate-spin" />
                  提交安装中…
                </>
              ) : isPlanExpired ? (
                '计划已过期'
              ) : commitLocked ? (
                '提交已锁定'
              ) : (
                <>
                  <CheckCircle2 size={14} />
                  确认并开始安装
                </>
              )}
            </button>
          </div>
        </div>
      </WorkspaceDialog>
    );
  }

  // Upload view
  if (view === 'upload') {
    return (
      <WorkspaceDialog title="自定义上传模组" compact onClose={onClose}>
        <div className="p-4 space-y-4">
          <p className="text-xs text-[#bdc7b7] leading-6">
            请选择本地已下载的 Minecraft 模组 JAR 文件（单文件不超过 256 MiB）。
            上传后服务端将进行隔离暂存、加载器识别与兼容性检验，生成计划后由您确认安装。
          </p>

          {/* File picker & drop zone */}
          <div
            onClick={() => fileInputRef.current?.click()}
            className="border-2 border-dashed border-[#46543b] hover:border-[#87cf69] bg-[#12170f] p-6 text-center cursor-pointer transition-colors"
          >
            <FileUp size={32} className="mx-auto text-[#8e9988] mb-2" />
            <p className="text-xs text-[#cad8c2] font-medium">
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
              onChange={e => {
                const file = e.target.files?.[0];
                if (file) {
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
                }
              }}
            />
          </div>

          {uploading && (
            <div className="space-y-1.5">
              <div className="flex justify-between text-xs text-[#8e9988]">
                <span>正在上传到服务端暂存区…</span>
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

          <div className="flex justify-between items-center pt-2">
            <button type="button" onClick={() => setView('menu')} className="mc-btn mc-btn-gray !px-3 !py-1.5 text-xs">
              返回模式选择
            </button>
            <div className="flex gap-2">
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
                开始上传检验
              </button>
            </div>
          </div>
        </div>
      </WorkspaceDialog>
    );
  }

  // Initial Menu Choice Dialog
  return (
    <WorkspaceDialog title="新增模组" compact onClose={onClose}>
      <div className="p-4 space-y-4">
        <p className="text-xs text-[#bdc7b7] leading-6">
          当前实例运行环境：<span className="font-mono-code text-[#a2de87]">Minecraft {mcVersion} · {loader}</span>
          <br />请选择新增模组的方式：
        </p>
        <div className="border border-[#384831] bg-[#141a12] p-2.5 text-xs text-[#a2b596] leading-relaxed">
          ℹ️ <span className="font-medium text-[#c8d6bf]">安全流程说明</span>：预检可能先下载候选文件到临时目录用于校验；只有确认后才写入 mods，暂存不代表已安装。
        </div>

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
              浏览 Modrinth 与 CurseForge 海量社区模组，已锁定当前实例环境，支持版本选择与服务端精准依赖预检补齐。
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
              上传本地已有的单个 .jar 模组文件（≤256 MiB），由服务端安全暂存并运行兼容性分析后确认。
            </p>
          </button>
        </div>

        <div className="flex justify-end pt-2">
          <button type="button" onClick={onClose} className="mc-btn mc-btn-gray !px-3 !py-1.5 text-xs">
            取消
          </button>
        </div>
      </div>
    </WorkspaceDialog>
  );
};
