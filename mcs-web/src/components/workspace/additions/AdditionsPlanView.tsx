import React from 'react';
import { AlertCircle, AlertTriangle, CheckCircle2, Loader2, ShieldAlert } from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import type { AdditionPlan } from '../modAdditionsTypes';
import type { BatchView } from './batchTypes';
import { NeoForgeVersionRisk, NEOFORGE_VERSION_MISMATCH } from './NeoForgeVersionRisk';
import { ModIconSmall, UnknownLockAlert } from './AdditionsSharedUi';
import { AdditionsPlanDependencies } from './AdditionsPlanDependencies';
import type { PlanLifecycle } from './useAdditionPlanPolling';

const CONFIG_ACTION_LABELS = {
  create: '将创建',
  update: '将更新',
  unchanged: '无需修改',
  blocked: '无法修改',
} as const;

const CONFIG_KEY_HINTS: Record<string, string> = {
  'settings.internal-webserver.enabled': '关闭内置网页服务（改由面板直接预览地图）',
  'settings.debug-mode': '关闭调试模式（减少冗余日志）',
  'settings.update-checker': '关闭自动更新检查',
};

interface AdditionsPlanViewProps {
  minimized: boolean;
  plan: AdditionPlan | null;
  planLifecycle: PlanLifecycle;
  reverifyRequired: boolean;
  planCheckError: string;
  nowMs: number;
  togglingDeps: boolean;
  acknowledgedRisks: Set<string>;
  commitError: string;
  cancellingPlan: boolean;
  committing: boolean;
  commitLocked: boolean;
  isBatchPlan: boolean;
  isBatchCommitBlocked: boolean;
  canCancelPlan: boolean;
  batch: BatchView | null;
  batchActionError: string;
  isBatchUnknownLocked: boolean;
  unknownCancelLocked: boolean;
  onMinimize: () => void;
  onClose: () => void;
  onReselect: () => void;
  onCancelPlan: () => void;
  onCommit: () => void;
  onToggleIncludeDeps: (nextInclude: boolean) => void;
  onSetRiskChecked: (code: string, checked: boolean) => void;
  onAcknowledgeReverify: () => void;
  onResolveUnknownPost: () => Promise<void>;
}

export const AdditionsPlanView: React.FC<AdditionsPlanViewProps> = ({
  minimized,
  plan,
  planLifecycle,
  reverifyRequired,
  planCheckError,
  nowMs,
  togglingDeps,
  acknowledgedRisks,
  commitError,
  cancellingPlan,
  committing,
  commitLocked,
  isBatchPlan,
  isBatchCommitBlocked,
  canCancelPlan,
  batch,
  batchActionError,
  isBatchUnknownLocked,
  unknownCancelLocked,
  onMinimize,
  onClose,
  onReselect,
  onCancelPlan,
  onCommit,
  onToggleIncludeDeps,
  onSetRiskChecked,
  onAcknowledgeReverify,
  onResolveUnknownPost,
}) => {
  const config = plan?.squaremap_config;
  const hasBlockers = Boolean(plan?.blockers.length || config?.action === 'blocked');
  const otherBlockers =
    plan?.blockers.filter(
      message => !config?.reason || (message !== config.reason && message !== `${config.path}：${config.reason}`),
    ) ?? [];
  const allRisksChecked = plan ? plan.risks.every(r => acknowledgedRisks.has(r.code)) : false;

  // The API acknowledges by code. Render one control for that same scope,
  // while keeping every distinct message visible rather than hiding details.
  const riskGroups = new Map<string, string[]>();
  for (const risk of plan?.risks ?? []) {
    const messages = riskGroups.get(risk.code) ?? [];
    if (!messages.includes(risk.message)) messages.push(risk.message);
    riskGroups.set(risk.code, messages);
  }

  const isPlanSubmitted = !commitLocked && planLifecycle === 'submitted';
  const isPlanExpired = !commitLocked && !isPlanSubmitted && planLifecycle === 'expired';
  const unavailableLabel = planLifecycle === 'cancelled' ? '计划已取消' : '计划已失效';
  const isPlanUnavailable =
    !commitLocked &&
    !isPlanSubmitted &&
    !isPlanExpired &&
    (planLifecycle === 'unavailable' || !plan);
  const isLocalTtlElapsed =
    !commitLocked &&
    !isPlanSubmitted &&
    !isPlanExpired &&
    !isPlanUnavailable &&
    Boolean(plan?.expires_at_ms && nowMs >= plan.expires_at_ms);
  const isCheckUnavailable =
    !commitLocked &&
    !isPlanSubmitted &&
    !isPlanExpired &&
    !isPlanUnavailable &&
    Boolean(planCheckError);
  const canReselect = !commitLocked && (isPlanExpired || isPlanUnavailable);

  return (
    <WorkspaceDialog
      hidden={minimized}
      onMinimize={plan ? onMinimize : undefined}
      minimizeOnly={Boolean(plan)}
      title={isPlanSubmitted ? '安装计划已提交' : plan ? '确认安装' : '安装计划状态'}
      wide
      onClose={onClose}
      footer={
        <div className="flex w-full flex-wrap items-center justify-end gap-3">
          <div className="mr-auto text-xs text-[#8e9988]">
            {commitLocked ? (
              <span className="text-[#e07a5f]">⚠️ 提交结果待核实，已锁定重复提交</span>
            ) : isPlanSubmitted ? (
              <span className="text-[#9bd983]">✓ 已提交安装，请在任务列表中查看进度</span>
            ) : isPlanExpired ? (
              <span className="text-[#e07a5f]">⚠️ 计划已过期，请重新选择</span>
            ) : isPlanUnavailable ? (
              <span className="text-[#e07a5f]">⚠️ {unavailableLabel}，请重新选择</span>
            ) : isLocalTtlElapsed ? (
              <span className="text-[#e5c158]">⚠️ 有效期已到，状态待核实</span>
            ) : isCheckUnavailable ? (
              <span className="text-[#e5c158]">⚠️ 状态核对暂不可用，已暂停提交</span>
            ) : cancellingPlan ? (
              <span role="status">正在取消计划，请等待服务端确认。</span>
            ) : hasBlockers ? (
              <span className="font-medium text-[#f09c9c]">⚠️ 请先处理阻止安装的问题</span>
            ) : reverifyRequired ? (
              <span className="text-[#e5aa95]">⚠️ 计划已更新，请先勾选确认已重新核对</span>
            ) : !allRisksChecked ? (
              <span className="text-[#e5aa95]">⚠️ 尚有未确认的风险</span>
            ) : null}
          </div>
          <div className="flex justify-end flex-wrap items-center gap-2">
            {canReselect && (
              <button
                type="button"
                disabled={committing || togglingDeps}
                onClick={onReselect}
                className="ui-btn mc-btn mc-btn-gray"
              >
                重新选择
              </button>
            )}
            {plan && (
              <button
                type="button"
                className="ui-btn mc-btn mc-btn-gray"
                disabled={!canCancelPlan}
                onClick={onCancelPlan}
              >
                {cancellingPlan ? '正在取消…' : '取消计划'}
              </button>
            )}
            {!plan && (
              <button type="button" onClick={onClose} className="ui-btn mc-btn mc-btn-gray">
                关闭
              </button>
            )}
            <button
              type="button"
              disabled={
                !plan ||
                hasBlockers ||
                !allRisksChecked ||
                reverifyRequired ||
                committing ||
                togglingDeps ||
                commitLocked ||
                isPlanSubmitted ||
                isPlanExpired ||
                isPlanUnavailable ||
                isLocalTtlElapsed ||
                isCheckUnavailable ||
                cancellingPlan ||
                isBatchCommitBlocked ||
                isBatchUnknownLocked
              }
              onClick={onCommit}
              className="ui-btn mc-btn mc-btn-green gap-2 font-bold"
            >
              {committing ? (
                <>
                  <Loader2 size={14} className="animate-spin" />
                  提交安装中…
                </>
              ) : commitLocked ? (
                '提交已锁定'
              ) : isPlanSubmitted ? (
                '已提交安装'
              ) : isPlanExpired ? (
                '计划已过期'
              ) : isPlanUnavailable ? (
                unavailableLabel
              ) : isLocalTtlElapsed ? (
                '有效期已到，状态待核实'
              ) : isCheckUnavailable ? (
                '状态核对暂不可用'
              ) : (
                <>
                  <CheckCircle2 size={14} />
                  开始安装
                </>
              )}
            </button>
          </div>
        </div>
      }
    >
      <div className="space-y-4">
        {isBatchUnknownLocked && (
          <UnknownLockAlert
            unknownCancelLocked={unknownCancelLocked}
            actionLabel="核实状态"
            onAction={onResolveUnknownPost}
          />
        )}
        {isPlanSubmitted && (
          <div role="status" className="border-2 border-[#3f6b32] bg-[#182316] p-4 text-xs text-[#c8edb6] space-y-2">
            <div className="flex items-center gap-2 font-bold text-[#9bd983]">
              <CheckCircle2 size={16} className="shrink-0" />
              <span>已提交安装</span>
            </div>
            <p className="leading-5 text-[#bdc7b7]">
              可在模组管理的任务列表查看安装进度，无需再次提交。
            </p>
          </div>
        )}

        {!plan && isPlanExpired && (
          <div role="alert" className="border-2 border-[#685333] bg-[#2b251a] p-4 text-xs text-[#ebd29a] space-y-2">
            <div className="flex items-center gap-2 font-bold text-[#f2bf79]">
              <AlertTriangle size={16} className="shrink-0" />
              <span>计划已过期</span>
            </div>
            <p className="leading-5 text-[#dec38c]">
              {commitError || '该安装计划已超过有效期，无法继续确认。请点击下方「重新选择」重新发起模组检查，或关闭窗口。'}
            </p>
          </div>
        )}

        {!plan && isPlanUnavailable && (
          <div role="alert" className="border-2 border-[#684333] bg-[#2b211a] p-4 text-xs text-[#edb49a] space-y-2">
            <div className="flex items-center gap-2 font-bold text-[#f7adad]">
              <AlertCircle size={16} className="shrink-0" />
              <span>{unavailableLabel}</span>
            </div>
            <p className="leading-5 text-[#e8c3b5]">
              {commitError || '当前计划已失效，请查看任务记录或重新选择模组。'}
            </p>
          </div>
        )}

        {isLocalTtlElapsed && (
          <div role="status" className="border border-[#685333] bg-[#2b251a] p-3 text-xs text-[#ebd29a]">
            ⚠️ 有效期已到，状态待核实：本地确认时限已到，正在与服务端核对计划最终状态（确认是否已提交安装）。核对完成前已暂停确认操作，可稍候或关闭窗口查看任务列表。
          </div>
        )}

        {isCheckUnavailable && (
          <div role="alert" className="border border-[#685333] bg-[#2b251a] p-3 text-xs text-[#ebd29a]">
            ⚠️ {planCheckError}
          </div>
        )}

        {plan && reverifyRequired && (
          <div role="alert" className="border border-[#685333] bg-[#2b251a] p-3 text-xs text-[#ebd29a] space-y-2">
            <p className="font-medium text-[#f2bf79]">
              ⚠️ 安装计划已在其他窗口更新，原风险确认已重置。请核对最新依赖与风险后勾选下方确认。
            </p>
            <label className="flex items-center gap-2 cursor-pointer text-[#cad8c2]">
              <input
                type="checkbox"
                checked={!reverifyRequired}
                onChange={e => {
                  if (e.target.checked) {
                    onAcknowledgeReverify();
                  }
                }}
                className="accent-[#87cf69]"
              />
              <span>我已重新核对更新后的安装计划内容</span>
            </label>
          </div>
        )}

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
                  {(plan.target_mod.size_bytes ?? plan.target_mod.size)
                    ? ` · ${(((plan.target_mod.size_bytes ?? plan.target_mod.size)!) / 1024 / 1024).toFixed(2)} MiB`
                    : ''}
                </p>
              </div>
            </div>

            {config && (
              <section aria-label="地形底图配置" className="border border-[#46543b] bg-[#1a2017] p-3 text-xs space-y-2">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="font-semibold text-[#e5c158]">地形底图初始化配置</span>
                    <strong
                      className={`mc-pill ${
                        config.action === 'blocked'
                          ? 'mc-pill-danger'
                          : config.action === 'unchanged'
                          ? 'mc-pill-neutral'
                          : 'mc-pill-running'
                      }`}
                    >
                      {CONFIG_ACTION_LABELS[config.action]}
                    </strong>
                  </div>
                  <code className="font-mono-code text-[11px] text-[#9aa695] break-all">{config.path}</code>
                </div>
                {config.changes.length > 0 && (
                  <ul className="space-y-1.5 border-t border-[#2b3327] pt-2">
                    {config.changes.map(change => (
                      <li key={change.key} className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-0.5">
                        <span className="text-[#d7dfd1]">{CONFIG_KEY_HINTS[change.key] ?? change.key}</span>
                        <span className="font-mono-code text-[11px] text-[#8e9988] break-all">
                          {change.key}: {change.before === null ? '未设置' : String(change.before)} → {String(change.after)}
                        </span>
                      </li>
                    ))}
                  </ul>
                )}
                {config.reason && <p role="alert" className="text-[#f09c9c]">{config.reason}</p>}
              </section>
            )}

            {/* Blockers Alert */}
            {otherBlockers.length > 0 && (
              <div role="alert" className="border-2 border-[#802f2f] bg-[#291414] p-3 text-xs text-[#f09c9c] space-y-2">
                <div className="flex items-center gap-2 font-bold text-[#f7adad]">
                  <ShieldAlert size={16} className="shrink-0" />
                  <span>无法安装</span>
                </div>
                <ul className="list-disc pl-5 space-y-1">
                  {otherBlockers.map((blocker, idx) => (
                    <li key={idx}>{blocker}</li>
                  ))}
                </ul>
              </div>
            )}

            {/* Dependencies Section */}
            <AdditionsPlanDependencies
              plan={plan}
              isBatchPlan={isBatchPlan}
              batch={batch}
              toggleDisabled={
                cancellingPlan ||
                togglingDeps ||
                committing ||
                commitLocked ||
                isLocalTtlElapsed ||
                isCheckUnavailable
              }
              onToggleIncludeDeps={onToggleIncludeDeps}
            />

            {/* Risks acknowledgment */}
            {plan.risks.length > 0 && (
              <div className="border border-[#7a4833] bg-[#291b16] p-4 text-xs space-y-3">
                <div className="flex items-center gap-2 font-bold text-[#e5aa95]">
                  <AlertCircle size={16} className="shrink-0" />
                  <span>安装风险</span>
                </div>
                <div className="space-y-2">
                  {Array.from(riskGroups, ([code, messages]) =>
                    code === NEOFORGE_VERSION_MISMATCH ? (
                      <NeoForgeVersionRisk
                        key={JSON.stringify([plan.plan_id, plan.confirmation_token])}
                        messages={messages}
                        ignored={acknowledgedRisks.has(code)}
                        disabled={
                          hasBlockers ||
                          cancellingPlan ||
                          committing ||
                          togglingDeps ||
                          isLocalTtlElapsed ||
                          isCheckUnavailable ||
                          isBatchUnknownLocked
                        }
                        onChange={checked => onSetRiskChecked(code, checked)}
                      />
                    ) : (
                      <label key={code} className="flex items-start gap-2.5 cursor-pointer text-[#e8c3b5]">
                        <input
                          type="checkbox"
                          checked={acknowledgedRisks.has(code)}
                          onChange={e => onSetRiskChecked(code, e.target.checked)}
                          className="mt-0.5 accent-[#e5aa95]"
                        />
                        <span className="space-y-1 leading-5">
                          {messages.map(message => (
                            <span key={message} className="block">{message}</span>
                          ))}
                        </span>
                      </label>
                    ),
                  )}
                </div>
              </div>
            )}
          </>
        )}

        {isBatchPlan && batchActionError && !isBatchUnknownLocked && (
          <p role="alert" className="text-xs text-[#edb49a]">{batchActionError}</p>
        )}
        {commitError && (plan !== null || commitLocked) && (
          <p role="alert" className="border border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a]">
            {commitError}
          </p>
        )}
      </div>
    </WorkspaceDialog>
  );
};
