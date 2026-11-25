import React, { useEffect, useRef, useState } from 'react';
import { AlertTriangle, CheckCircle2, Loader2, Package, PowerOff, ShieldAlert, Trash2 } from 'lucide-react';
import { WorkspaceDialog } from './WorkspaceDialog';
import { OperationLog } from './OperationLog';
import type { ImpactCommitOutcome, ImpactPlan } from './modAdditionsTypes';

interface Props {
  instanceId: string;
  file: string;
  modName?: string;
  iconUrl?: string;
  action: 'disable' | 'delete';
  onClose: () => void;
  onSuccess: (changed: string[], logId?: string) => void;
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

export const ModImpactDialog: React.FC<Props> = ({
  instanceId,
  file,
  modName,
  iconUrl,
  action,
  onClose,
  onSuccess,
}) => {
  const base = `/api/instances/${encodeURIComponent(instanceId)}/mods`;
  const impactBase = `${base}/impact`;

  const busyRef = useRef(false);
  const epoch = useRef(0);
  const mountedRef = useRef(true);
  const abortRef = useRef<AbortController | null>(null);
  const pollTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  const [loading, setLoading] = useState(true);
  const [previewError, setPreviewError] = useState('');
  const [isPreparing, setIsPreparing] = useState(false);
  const [plan, setPlan] = useState<ImpactPlan | null>(null);
  const [selectedCascades, setSelectedCascades] = useState<Set<string>>(new Set());
  const [acknowledged, setAcknowledged] = useState(false);
  const [committing, setCommitting] = useState(false);
  const [commitLocked, setCommitLocked] = useState(false);
  const [commitError, setCommitError] = useState('');
  const [partialResult, setPartialResult] = useState<ImpactCommitOutcome | null>(null);
  const [showPartialLog, setShowPartialLog] = useState(false);

  useEffect(() => {
    epoch.current += 1;
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      epoch.current += 1;
      abortRef.current?.abort();
      if (pollTimer.current) clearTimeout(pollTimer.current);
      busyRef.current = false;
    };
  }, [instanceId]);

  // Poll sync status if backend returned 202 preparing
  const pollPreparing = async (expectedEpoch: number) => {
    if (!mountedRef.current || epoch.current !== expectedEpoch) return;

    try {
      const syncStatus = await requestJson<{ sync?: { status: string }; diagnosis?: { status: string } }>(`${base}/sync`);
      if (!mountedRef.current || epoch.current !== expectedEpoch) return;
      const syncRunning = syncStatus.sync && ['queued', 'running'].includes(syncStatus.sync.status);
      const diagRunning = syncStatus.diagnosis && ['queued', 'running'].includes(syncStatus.diagnosis.status);

      if (!syncRunning && !diagRunning) {
        setIsPreparing(false);
        void fetchPreview(Array.from(selectedCascades));
        return;
      }

      pollTimer.current = setTimeout(() => void pollPreparing(expectedEpoch), 2000);
    } catch {
      if (!mountedRef.current || epoch.current !== expectedEpoch) return;
      pollTimer.current = setTimeout(() => void pollPreparing(expectedEpoch), 3000);
    }
  };

  // Fetch preview plan from server
  const fetchPreview = async (cascades: string[]) => {
    epoch.current += 1;
    const currentEpoch = epoch.current;

    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;

    setLoading(true);
    setPreviewError('');

    try {
      const response = await fetch(`${impactBase}/preview`, {
        method: 'POST',
        credentials: 'same-origin',
        signal: controller.signal,
        headers: { 'X-MCS-Request': '1', 'Content-Type': 'application/json' },
        body: JSON.stringify({ action, file, cascade_files: cascades }),
      });

      if (controller.signal.aborted || !mountedRef.current || epoch.current !== currentEpoch) return;

      if (response.status === 202) {
        setIsPreparing(true);
        void pollPreparing(currentEpoch);
        return;
      }

      if (!response.ok) {
        const errJson = await response.json().catch(() => null);
        throw new ApiError(errJson?.message || '获取影响分析计划失败', response.status);
      }

      const planData: ImpactPlan = await response.json();
      if (controller.signal.aborted || !mountedRef.current || epoch.current !== currentEpoch) return;

      setPlan(planData);
      setSelectedCascades(new Set(planData.cascade_files || []));
      setAcknowledged(false);
    } catch (err) {
      if (controller.signal.aborted || !mountedRef.current || epoch.current !== currentEpoch) return;
      setPreviewError(err instanceof Error ? err.message : '获取影响分析计划失败');
    } finally {
      if (!controller.signal.aborted && mountedRef.current && epoch.current === currentEpoch) {
        setLoading(false);
      }
    }
  };

  useEffect(() => {
    void fetchPreview([]);
  }, [instanceId, file, action]);

  // Toggle single dependent cascade
  const handleToggleDependent = (depFile: string, nextChecked: boolean) => {
    if (committing || commitLocked) return;
    const nextSet = new Set(selectedCascades);
    if (nextChecked) nextSet.add(depFile);
    else nextSet.delete(depFile);
    setSelectedCascades(nextSet);
    void fetchPreview(Array.from(nextSet));
  };

  // Toggle all dependents cascade
  const handleToggleAll = (checkAll: boolean) => {
    if (!plan || committing || commitLocked) return;
    const nextCascades = checkAll ? plan.dependents.map(d => d.file) : [];
    setSelectedCascades(new Set(nextCascades));
    void fetchPreview(nextCascades);
  };

  // Commit impact action
  const handleCommit = async () => {
    if (!plan || busyRef.current || committing || commitLocked) return;
    if (plan.requires_ack && !acknowledged) {
      setCommitError('请勾选确认已知晓风险事项');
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
      const result = await requestJson<ImpactCommitOutcome>(`${impactBase}/commit`, 'POST', {
        action,
        file: plan.file,
        cascade_files: plan.cascade_files,
        confirmation_token: plan.confirmation_token,
        acknowledge_risks: acknowledged,
      }, controller.signal);

      if (!mountedRef.current || epoch.current !== currentEpoch) return;

      // Handle partial completion explicitly!
      if (result.partial) {
        setPlan(null); // Invalidate plan and token!
        setCommitLocked(true); // Forbid repeating the original commit!
        setPartialResult(result);
        return;
      }

      onSuccess(result.changed || [plan.file], result.log_id || undefined);
      onClose();
    } catch (err) {
      if (!mountedRef.current || epoch.current !== currentEpoch) return;

      if (err instanceof ApiError && (err.status === 409 || err.status === 410)) {
        setPlan(null);
        busyRef.current = false;
        setCommitting(false);
        setCommitError('操作计划已过期或环境已变化，已清除失效计划，请重新获取。');
      } else {
        // Unknown outcome (network error, 5xx, or parse failure):
        // Lock duplicate submit to avoid blindly re-submitting!
        setPlan(null);
        setCommitLocked(true);
        setCommitError(`提交结果待核实（${err instanceof Error ? err.message : '网络或服务异常'}）。为防重复操作已锁定提交，请前往任务日志查看实际处理状态。`);
      }
    }
  };

  const actionText = action === 'delete' ? '删除' : '停用';
  const notices = [...(plan?.warnings ?? []), ...(plan?.unknown ?? [])];
  const isDanger = action === 'delete' || selectedCascades.size > 0;

  // View: Partial Completion Callout
  if (partialResult) {
    return (
      <WorkspaceDialog
        title={`${actionText}模组 - 部分完成`}
        compact
        danger
        onClose={() => {
          onSuccess(partialResult.changed || [], partialResult.log_id || undefined);
          onClose();
        }}
        footer={
          <div className="flex w-full justify-end">
            <button
              type="button"
              onClick={() => {
                onSuccess(partialResult.changed || [], partialResult.log_id || undefined);
                onClose();
              }}
              className="mc-btn mc-btn-green !px-4 !py-2 text-xs font-bold"
            >
              刷新列表并关闭
            </button>
          </div>
        }
      >
        <div className="space-y-4">
          <div className="border border-[#7a4833] bg-[#291b16] p-4 text-xs text-[#edb49a] space-y-2">
            <div className="flex items-center gap-2 font-bold text-[#f7adad]">
              <AlertTriangle size={18} className="shrink-0 text-[#f2bf79]" />
              <span>操作部分完成，未全部执行成功</span>
            </div>
            <p className="leading-5 text-[#e8c3b5]">
              {partialResult.error || '批处理过程中部分文件未能按预期更改。为保护状态一致性，原确认已作废，禁止重复提交。'}
            </p>
          </div>

          <div className="border border-[#35402e] bg-[#141812] p-3 text-xs space-y-2">
            <h5 className="font-semibold text-[#c8d6bf]">已实际更改的文件（{partialResult.changed?.length || 0} 个）：</h5>
            {partialResult.changed && partialResult.changed.length > 0 ? (
              <ul className="list-disc pl-5 font-mono-code text-[11px] text-[#9bd983] space-y-0.5">
                {partialResult.changed.map(f => (
                  <li key={f}>{f}</li>
                ))}
              </ul>
            ) : (
              <p className="text-[11px] text-[#8e9988]">尚无文件成功更改。</p>
            )}
          </div>

          {partialResult.log_id && (
            <div className="space-y-2">
              <div className="flex items-center justify-between text-[11px]">
                <span className="text-[#8e9988]">
                  操作日志{' '}
                  <span className="font-mono-code text-[10px] text-[#718465]" title={partialResult.log_id}>
                    #{partialResult.log_id.slice(0, 8)}
                  </span>
                </span>
                <button
                  type="button"
                  onClick={() => setShowPartialLog(v => !v)}
                  className="mc-btn mc-btn-gray !px-2 !py-0.5 text-[10px]"
                >
                  {showPartialLog ? '收起日志' : '查看操作日志'}
                </button>
              </div>
              {showPartialLog && (
                <div className="border border-[#263121] bg-[#12170f] p-2 max-h-56 overflow-auto">
                  <OperationLog instanceId={instanceId} logId={partialResult.log_id} live={false} />
                </div>
              )}
            </div>
          )}
        </div>
      </WorkspaceDialog>
    );
  }

  return (
    <WorkspaceDialog
      title={action === 'delete' ? '删除模组与反向依赖影响' : '停用模组与反向依赖影响'}
      wide
      danger={isDanger}
      onClose={onClose}
      footer={
        <div className="flex w-full flex-wrap items-center justify-end gap-3">
          <div className="mr-auto text-xs text-[#8e9988]">
            {commitLocked ? (
              <span className="text-[#e07a5f]">⚠️ 操作已锁定，请查看任务日志</span>
            ) : !plan && !loading ? (
              <span className="text-[#e07a5f]">⚠️ 计划已失效，请重新获取</span>
            ) : plan?.requires_ack && !acknowledged ? (
              <span className="text-[#e5aa95]">⚠️ 需先勾选已知晓风险后方可执行</span>
            ) : selectedCascades.size > 0 ? (
              <span className="text-[#dec38c]">已选择联动处理 {selectedCascades.size} 个反向依赖模组</span>
            ) : (
              <span className="text-[#9bd983]">核对无误后可直接执行</span>
            )}
          </div>
          <div className="flex justify-end flex-wrap items-center gap-2">
            {!plan && !loading && !commitLocked && (
              <button
                type="button"
                onClick={() => {
                  setCommitError('');
                  void fetchPreview(Array.from(selectedCascades));
                }}
                className="mc-btn mc-btn-gray !px-3.5 !py-2 text-xs"
              >
                重新获取计划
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
              disabled={loading || !plan || committing || commitLocked || (plan.requires_ack && !acknowledged)}
              onClick={() => void handleCommit()}
              className={`${isDanger ? 'mc-btn mc-btn-red' : 'mc-btn mc-btn-green'} gap-2 !px-4 !py-2 text-xs font-bold`}
            >
              {committing ? (
                <>
                  <Loader2 size={14} className="animate-spin" />
                  正在执行…
                </>
              ) : commitLocked ? (
                '操作已锁定'
              ) : action === 'delete' ? (
                <>
                  <Trash2 size={14} />
                  确认删除{selectedCascades.size > 0 ? `（含联动 ${selectedCascades.size + 1} 个）` : ''}
                </>
              ) : (
                <>
                  <PowerOff size={14} />
                  确认停用{selectedCascades.size > 0 ? `（含联动 ${selectedCascades.size + 1} 个）` : ''}
                </>
              )}
            </button>
          </div>
        </div>
      }
    >
      <div className="space-y-4">
        {/* Target mod card */}
        <div className="border-2 border-black bg-[#1d231b] p-4 flex items-start gap-4">
          <ModIconSmall url={iconUrl} />
          <div className="min-w-0 flex-1">
            <h3 className="font-pixel text-sm text-[#e5c158] break-words">
              {modName || file}
            </h3>
            <p className="mt-1 font-mono-code text-xs text-[#8e9988] break-all">{file}</p>
          </div>
        </div>

        {/* Action description */}
        <p className="text-xs text-[#bdc7b7] leading-6">
          {action === 'delete'
            ? '将永久删除此模组文件（不可恢复）。如有其他模组依赖它，可勾选一并删除。'
            : '停用后保留文件，下次启动不再加载。如有其他模组依赖它，可勾选一并停用。'}
        </p>

        {/* Loading / Preparing state */}
        {loading && (
          <div className="border border-[#35402e] bg-[#141812] p-4 flex items-center gap-3 text-xs text-[#9cae91]">
            <Loader2 size={18} className="animate-spin text-[#87cf69]" />
            <span>{isPreparing ? '正在同步模组信息并分析依赖关系，请稍候…' : '正在检查反向依赖影响…'}</span>
          </div>
        )}

        {previewError && (
          <div role="alert" className="border border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a]">
            <p>{previewError}</p>
            <button
              type="button"
              onClick={() => void fetchPreview(Array.from(selectedCascades))}
              className="mc-btn mc-btn-gray !px-3 !py-1 text-xs mt-2"
            >
              重试获取计划
            </button>
          </div>
        )}

        {/* Plan Result */}
        {plan && !loading && (
          <>
            {/* Dependents Cascade selection */}
            {plan.dependents.length > 0 ? (
              <div className="border-2 border-black bg-[#1a2017] p-4 space-y-3">
                <div className="flex flex-wrap items-center justify-between gap-3 border-b border-[#2b3b23] pb-2">
                  <div>
                    <h4 className="font-pixel text-xs text-[#e5aa95] flex items-center gap-2">
                      <AlertTriangle size={15} />
                      受影响的反向依赖模组（共 {plan.dependents.length} 个）
                    </h4>
                    <p className="text-[11px] text-[#8e9988] mt-1">
                      以下模组声明依赖当前模组；可勾选联动一并{actionText}，防止下次启动产生缺失错误。
                    </p>
                  </div>
                  <button
                    type="button"
                    disabled={committing || commitLocked}
                    onClick={() => handleToggleAll(selectedCascades.size < plan.dependents.length)}
                    className="mc-btn mc-btn-gray !px-2.5 !py-1 text-[11px]"
                  >
                    {selectedCascades.size < plan.dependents.length ? '全部联动勾选' : '取消联动勾选'}
                  </button>
                </div>

                <div className="overflow-x-auto">
                  <table className="w-full text-left text-xs">
                    <thead className="bg-[#12170f] text-[#8e9988]">
                      <tr>
                        <th className="p-2 w-10">联动</th>
                        <th className="p-2">受影响模组</th>
                        <th className="p-2">依赖原因说明</th>
                      </tr>
                    </thead>
                    <tbody>
                      {plan.dependents.map(dep => {
                        const isChecked = selectedCascades.has(dep.file);
                        return (
                          <tr key={dep.file} className="border-t border-[#263121] text-[#9cae91]">
                            <td className="p-2 text-center">
                              <input
                                type="checkbox"
                                checked={isChecked}
                                disabled={committing || commitLocked}
                                onChange={e => handleToggleDependent(dep.file, e.target.checked)}
                                className="accent-[#e5aa95]"
                                aria-label={`联动${actionText} ${dep.name || dep.file}`}
                              />
                            </td>
                            <td className="p-2">
                              <div className="flex items-center gap-2.5">
                                <ModIconSmall url={dep.icon_url} />
                                <div className="min-w-0">
                                  <div className="font-medium text-[#cad8c2] break-words">{dep.name || dep.file}</div>
                                  <div className="font-mono-code text-[10px] text-[#7b8a72]">{dep.file}</div>
                                </div>
                              </div>
                            </td>
                            <td className="p-2">
                              <span className="text-[#dec38c] text-[11px] leading-5">{dep.reason}</span>
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </div>
              </div>
            ) : (
              <div className="border border-[#35402e] bg-[#141812] p-3 text-xs text-[#94c77c] flex items-center gap-2">
                <CheckCircle2 size={16} />
                <span>当前计划无需联动处理其他已启用的模组。</span>
              </div>
            )}

            {action === 'delete' && !!plan.dormant_required_consumers?.length && (
              <div className="border border-[#35402e] bg-[#141812] p-3 text-xs text-[#bdc7b7]">
                <p>以下已停用模组声明的必需依赖与目标文件匹配。它们不会被联动删除；以后启用前请核对所需依赖。</p>
                <ul className="mt-1 list-disc pl-5 font-mono-code break-all">
                  {plan.dormant_required_consumers.map(file => <li key={file}>{file}</li>)}
                </ul>
              </div>
            )}

            {/* Warnings */}
            {notices.length > 0 && (
              <div role="status" className="border border-[#685333] bg-[#2b251a] p-3 text-xs text-[#ebd29a] space-y-1">
                <div className="font-medium text-[#f2bf79] flex items-center gap-1.5">
                  <AlertTriangle size={14} />
                  <span>注意事项</span>
                </div>
                <ul className="list-disc pl-5 space-y-0.5 text-[11px] text-[#dec38c]">
                  {notices.map((w, idx) => (
                    <li key={idx}>{w}</li>
                  ))}
                </ul>
              </div>
            )}

            {/* Residual risks & requires_ack */}
            {plan.requires_ack && (
              <div className="border border-[#7a4833] bg-[#291b16] p-3 text-xs text-[#e8c3b5] space-y-2">
                <div className="font-bold text-[#e5aa95] flex items-center gap-1.5">
                  <ShieldAlert size={15} />
                  <span>风险操作确认</span>
                </div>
                {plan.residual_risks && plan.residual_risks.length > 0 && (
                  <ul className="list-disc pl-5 space-y-0.5 text-[11px]">
                    {plan.residual_risks.map((risk, idx) => (
                      <li key={idx}>{risk}</li>
                    ))}
                  </ul>
                )}
                <label className="flex items-center gap-2 cursor-pointer pt-1 font-medium text-[#f7d6cc]">
                  <input
                    type="checkbox"
                    checked={acknowledged}
                    disabled={committing || commitLocked}
                    onChange={e => setAcknowledged(e.target.checked)}
                    className="accent-[#e5aa95]"
                  />
                  <span>我已知晓反向依赖受影响风险，确认继续{actionText}</span>
                </label>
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
};
