import React from 'react';
import type { AdditionPlan, PlanDependency } from '../modAdditionsTypes';
import type { BatchView } from './batchTypes';
import { ModIconSmall } from './AdditionsSharedUi';

export const isRequiredDep = (d: PlanDependency) => d.required ?? d.relation === 'required';

export const isMissingDep = (d: PlanDependency) => {
  const s = d.state || d.status;
  return s === 'missing' || s === 'unknown';
};

export const isDownloadableCandidate = (d: PlanDependency) => {
  const hasProvider = Boolean(d.provider && d.provider.trim());
  const hasTarget = Boolean((d.project_id && d.project_id.trim()) || (d.version_id && d.version_id.trim()));
  const hasFile = Boolean(d.file && d.file.trim());
  return (hasProvider && hasTarget && hasFile) || d.will_install;
};

interface AdditionsPlanDependenciesProps {
  plan: AdditionPlan;
  isBatchPlan: boolean;
  batch: BatchView | null;
  toggleDisabled: boolean;
  onToggleIncludeDeps: (nextInclude: boolean) => void;
}

export const AdditionsPlanDependencies: React.FC<AdditionsPlanDependenciesProps> = ({
  plan,
  isBatchPlan,
  batch,
  toggleDisabled,
  onToggleIncludeDeps,
}) => {
  const downloadableMissingDeps = plan.dependencies.filter(
    d => isRequiredDep(d) && isMissingDep(d) && isDownloadableCandidate(d),
  );
  const unresolvableMissingDeps = plan.dependencies.filter(
    d => isRequiredDep(d) && isMissingDep(d) && !isDownloadableCandidate(d),
  );

  return (
    <div className="border-2 border-black bg-[#1a2017] p-4 space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-[#2b3b23] pb-2">
        <h4 className="font-pixel text-xs text-[#c6d6bb]">
          前置模组（{plan.dependencies.length}）
        </h4>
        {!isBatchPlan && downloadableMissingDeps.length > 0 && (
          <label className="flex items-center gap-2 text-xs text-[#cad8c2] cursor-pointer">
            <input
              type="checkbox"
              checked={plan.include_dependencies}
              disabled={toggleDisabled}
              onChange={e => onToggleIncludeDeps(e.target.checked)}
              className="accent-[#87cf69]"
            />
            <span>同时补齐可下载的必需依赖（{downloadableMissingDeps.length} 项）</span>
          </label>
        )}
      </div>

      {plan.dependencies.length === 0 ? (
        <p className="text-xs text-[#8e9988] py-2">当前计划没有列出依赖项。</p>
      ) : (
        <div className="overflow-x-auto">
          <table className="w-full text-left text-xs">
            <thead className="bg-[#12170f] text-[#8e9988]">
              <tr>
                <th className="p-2">依赖名称 / 文件</th>
                <th className="p-2">类型</th>
                <th className="p-2">当前状态</th>
                <th className="p-2">安装处理</th>
              </tr>
            </thead>
            <tbody>
              {plan.dependencies.map((dep, idx) => {
                const depName = dep.name || (isBatchPlan ? '依赖名称待确认' : dep.id || dep.key || '未知依赖');
                const declaredItem =
                  isBatchPlan && !dep.name
                    ? batch?.items.find(i => i.role !== 'root' && (i.project_id || i.item_id) === dep.id)
                    : null;
                const reference = declaredItem?.project_id
                  ? `项目 ID：${declaredItem.project_id}`
                  : declaredItem?.declared_version_id
                  ? `版本 ID：${declaredItem.declared_version_id}`
                  : null;
                const depState = dep.state || dep.status || 'unknown';
                const isRequired = isRequiredDep(dep);
                const isSatisfied = depState === 'satisfied';
                const stateLabel = isSatisfied
                  ? '已安装'
                  : depState === 'missing'
                  ? '未安装'
                  : depState === 'disabled'
                  ? '已停用'
                  : depState === 'conflict'
                  ? '版本冲突'
                  : depState === 'unknown'
                  ? '未检测到'
                  : depState;
                const canAuto = isDownloadableCandidate(dep);

                return (
                  <tr key={dep.id || dep.key || `${idx}`} className="border-t border-[#263121] text-[#9cae91]">
                    <td className="p-2">
                      <div className="flex items-center gap-2">
                        <ModIconSmall url={dep.icon_url} />
                        <div className="min-w-0">
                          <span className="font-medium text-[#cad8c2] break-words">{depName}</span>
                          {reference && <div className="text-[10px] text-[#8e9988]">{reference}</div>}
                          {dep.file && <div className="font-mono-code text-[10px] text-[#7b8a72]">{dep.file}</div>}
                        </div>
                      </div>
                    </td>
                    <td className="p-2 whitespace-nowrap">
                      <span
                        className={`inline-block px-1.5 py-0.2 border text-[10px] ${
                          isRequired
                            ? 'border-[#446b33] bg-[#1e2e17] text-[#9bd983]'
                            : 'border-[#33566b] bg-[#162732] text-[#86c5e8]'
                        }`}
                      >
                        {isRequired ? '必需依赖' : '可选'}
                      </span>
                    </td>
                    <td className="p-2 whitespace-nowrap">
                      <span
                        className={`font-mono-code ${
                          isSatisfied
                            ? 'text-[#94c77c]'
                            : depState === 'missing'
                            ? 'text-[#e07a5f]'
                            : depState === 'unknown'
                            ? 'text-[#8e9988]'
                            : 'text-[#e5c158]'
                        }`}
                      >
                        {stateLabel}
                      </span>
                    </td>
                    <td className="p-2 whitespace-nowrap">
                      {dep.will_install ? (
                        <span className="text-[#87cf69] font-medium">将一并安装</span>
                      ) : isSatisfied ? (
                        <span className="text-[#8e9988]">已满足</span>
                      ) : isRequired ? (
                        canAuto ? (
                          <span className="text-[#dec38c]">未勾选安装</span>
                        ) : (
                          <span className="text-[#e07a5f]">需手动补齐</span>
                        )
                      ) : (
                        <span className="text-[#8e9988]">不安装</span>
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
    </div>
  );
};
