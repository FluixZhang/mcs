import React from 'react';
import { Loader2, PowerOff, RefreshCw } from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import type { DisablePreview } from '../clientDisablePlan';
import { ModIcon } from './ModVisuals';
import type { Mod } from './modsTypes';

export interface DisableClientsPreviewDialogProps {
  preview: DisablePreview | null;
  previewCurrent: boolean;
  previewLoading: boolean;
  previewError: string;
  risksAcknowledged: boolean;
  onRisksAcknowledgedChange: (acknowledged: boolean) => void;
  batchSubmitting: boolean;
  disableClientsReason: string;
  mods: Mod[];
  onClose: () => void;
  onRefresh: () => void;
  onSubmit: () => void;
}

export const DisableClientsPreviewDialog: React.FC<DisableClientsPreviewDialogProps> = ({
  preview,
  previewCurrent,
  previewLoading,
  previewError,
  risksAcknowledged,
  onRisksAcknowledgedChange,
  batchSubmitting,
  disableClientsReason,
  mods,
  onClose,
  onRefresh,
  onSubmit,
}) => (
  <WorkspaceDialog
    title="确认停用客户端模组"
    wide
    onClose={onClose}
    footer={
      <div className="flex w-full flex-wrap items-center justify-end gap-3">
        <div className="mr-auto text-xs text-[#8e9988]">
          {preview
            ? `合计将停用 ${preview.total_count} 个模组（含级联 ${preview.cascade_count} 个）`
            : previewLoading
            ? '正在计算实际停用清单…'
            : '尚无可确认的停用清单'}
        </div>
        <div className="flex justify-end items-center gap-2">
          <button type="button" className="ui-btn mc-btn mc-btn-gray" disabled={batchSubmitting} onClick={onClose}>
            取消
          </button>
          <button
            type="button"
            className="ui-btn mc-btn mc-btn-gray"
            disabled={previewLoading || !!disableClientsReason}
            onClick={onRefresh}
          >
            <RefreshCw size={14} />
            重新获取清单
          </button>
          <button
            className="ui-btn mc-btn mc-btn-red gap-2"
            disabled={
              !previewCurrent ||
              (preview?.requires_ack && !risksAcknowledged) ||
              previewLoading ||
              !!disableClientsReason
            }
            onClick={onSubmit}
          >
            {batchSubmitting ? (
              <>
                <Loader2 size={14} className="animate-spin" />
                正在停用…
              </>
            ) : (
              <>
                <PowerOff size={14} />
                确认停用 {preview?.total_count ?? 0} 个模组
              </>
            )}
          </button>
        </div>
      </div>
    }
  >
    <p className="text-sm leading-7 text-[#bdc7b7]">
      以下为待停用的客户端模组及受影响的关联模组。停用后保留文件，下次启动不再加载。
    </p>
    {previewLoading && (
      <div role="status" className="mt-4 flex items-center gap-2 text-xs text-[#9cae91]">
        <Loader2 size={16} className="animate-spin" />
        正在获取实际停用清单…
      </div>
    )}
    {preview && !previewCurrent && (
      <p role="alert" className="mt-4 text-xs text-[#edb49a]">
        模组信息分析结果已变化，请重新获取清单。
      </p>
    )}
    {previewError && (
      <p role="alert" className="mt-4 border border-[#684333] bg-[#2b211a] p-3 text-xs leading-6 text-[#edb49a]">
        {previewError}
      </p>
    )}
    {preview?.requires_ack && (
      <section className="mt-4 border border-[#685733] bg-[#282318] p-3 text-sm text-[#e3c997]">
        <h3 className="font-semibold">部分依赖无法核实</h3>
        <p className="mt-2">
          下面这些模组不会被停用。我们还不能确定它们是否依赖这次要停用的模组。如果有依赖，下次启动服务器时，它们可能加载失败。
        </p>
        <ul className="my-2 max-h-48 list-disc overflow-y-auto pl-5 text-xs leading-6">
          {preview.unknown.map((reason, index) => (
            <li className="break-words" key={index}>
              {reason}
            </li>
          ))}
        </ul>
        <label className="flex items-start gap-2">
          <input
            type="checkbox"
            className="mt-1"
            disabled={!previewCurrent || !!disableClientsReason}
            checked={risksAcknowledged}
            onChange={event => onRisksAcknowledgedChange(event.target.checked)}
          />
          我已核对上述未确认的依赖风险，仍要按此清单停用
        </label>
      </section>
    )}
    {preview && (
      <>
        <div className="mt-4 flex flex-wrap gap-3 font-pixel text-xs text-[#e5c158]">
          <span>初始目标 {preview.candidate_count}</span>
          <span>级联停用 {preview.cascade_count}</span>
          <span>合计 {preview.total_count}</span>
        </div>
        {(['client_candidate', 'mandatory_dependency'] as const).map(reason => (
          <section key={reason} className="mt-5">
            <h3 className="font-pixel text-xs text-[#c6d6bb]">
              {reason === 'client_candidate' ? '初始目标 · 客户端模组' : '级联停用 · 必需依赖被停用'}
            </h3>
            <div className="mt-3 overflow-x-auto border-2 border-black">
              <table className="w-full min-w-[480px] text-left text-xs">
                <thead className="bg-[#1a1e18] text-[#8ea083]">
                  <tr>
                    <th className="p-3">模组 / 文件</th>
                    <th className="p-3">停用原因</th>
                    <th className="p-3">关联目标与依赖</th>
                  </tr>
                </thead>
                <tbody>
                  {preview.files.filter(item => item.reason === reason).length ? (
                    preview.files
                      .filter(item => item.reason === reason)
                      .map(item => (
                        <tr key={item.file} className="border-t border-black text-[#9cae91]">
                          <td className="p-3">
                            <div className="flex items-start gap-3">
                              <ModIcon mod={mods.find(mod => mod.file === item.file)} />
                              <div className="min-w-0">
                                <div className="break-words text-[#cad8c2]">
                                  {mods.find(mod => mod.file === item.file)?.name || item.file}
                                </div>
                                <div className="mt-1 break-all font-mono-code text-[10px] text-[#829577]">
                                  {item.file}
                                </div>
                              </div>
                            </div>
                          </td>
                          <td className="p-3">{item.reason === 'client_candidate' ? '客户端模组' : '必需依赖被停用'}</td>
                          <td className="p-3">
                            {item.causes.length
                              ? item.causes.map((cause, index) => {
                                  const dependencyMod = mods.find(mod => mod.file === cause.file);
                                  return (
                                    <div
                                      key={`${cause.file}:${cause.dependency}:${index}`}
                                      className="flex items-start gap-3 py-2 first:pt-0 last:pb-0"
                                    >
                                      <ModIcon mod={dependencyMod} />
                                      <div className="min-w-0 leading-6">
                                        <p className="break-words text-[#cad8c2]">
                                          因必需依赖「{dependencyMod?.name || cause.file}」将被停用，需要一并停用
                                        </p>
                                        <details className="mt-1 text-[10px] text-[#829577]">
                                          <summary className="cursor-pointer">技术详情</summary>
                                          <p className="break-all font-mono-code">文件：{cause.file}</p>
                                          <p className="break-all font-mono-code">依赖标识：{cause.dependency}</p>
                                        </details>
                                      </div>
                                    </div>
                                  );
                                })
                              : reason === 'client_candidate'
                              ? '模组信息分析确认的客户端目标'
                              : '服务器未提供具体依赖原因'}
                          </td>
                        </tr>
                      ))
                  ) : (
                    <tr>
                      <td colSpan={3} className="p-3 text-[#819374]">
                        无
                      </td>
                    </tr>
                  )}
                </tbody>
              </table>
            </div>
          </section>
        ))}
      </>
    )}
    {disableClientsReason && <p className="mt-4 text-xs text-[#86947d]">{disableClientsReason}</p>}
  </WorkspaceDialog>
);
