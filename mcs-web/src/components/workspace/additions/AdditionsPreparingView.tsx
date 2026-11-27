import React from 'react';
import { AlertCircle, ExternalLink, Loader2 } from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import {
  type AdditionTask,
  isCommunityManualDownloadEligible,
  isTrustedOfficialWebUrl,
} from '../modAdditionsTypes';

function additionPhaseText(task?: AdditionTask | null): string {
  if (!task) return '正在检查模组与依赖…';
  if (task.status === 'failed') return '准备失败';
  if (task.status === 'cancelled') return '已取消';
  if (task.status === 'interrupted') return '已中断';
  if (task.status === 'succeeded') {
    if (task.phase === 'plan_submitted') return '已提交安装';
    if (task.phase === 'plan_expired') return '计划已过期';
    if (task.phase === 'plan_cancelled') return '计划已取消';
    if (task.phase === 'plan_unavailable') return '计划已失效';
    return task.phase === 'plan_ready' ? '安装计划已就绪' : '已完成';
  }
  if (task.phase === 'draining_mod_scan' || (task.cancel_requested && task.phase === 'waiting_mod_scan')) {
    return '正在取消，等待扫描结束…';
  }
  if (task.cancel_requested) {
    return '正在取消…';
  }
  switch (task.phase) {
    case 'receiving_upload': return '正在接收上传模组文件…';
    case 'waiting_mod_scan': return '正在等待模组扫描完成…';
    case 'draining_mod_scan': return '正在取消，等待扫描结束…';
    case 'verifying_inventory': return '正在检查服务器已有的模组…';
    case 'staging_candidates': return '正在下载并检查模组文件…';
    case 'inspecting': return '正在读取模组信息与校验文件…';
    case 'diagnosing': return '正在检查环境兼容性与依赖关系…';
    case 'plan_ready': return '安装计划已就绪';
    case 'publishing': return '正在写入模组文件…';
    case 'saving': return '正在保存配置…';
    case 'finalizing': return '正在完成安装并更新配置…';
    case 'recovering': return '正在确认恢复状态…';
    case 'queued': return '正在排队等待处理…';
    case 'running': return '正在处理中，请稍候…';
    default: return '正在检查兼容性，请稍候…';
  }
}

interface AdditionsPreparingViewProps {
  minimized: boolean;
  mcVersion: string;
  loader: string;
  activeTask: AdditionTask | null;
  prepareError: string;
  retryingTaskRead: boolean;
  commitLocked: boolean;
  onMinimize: () => void;
  onClose: () => void;
  onReselect: () => void;
  onTransitionToUpload: () => void;
}

export const AdditionsPreparingView: React.FC<AdditionsPreparingViewProps> = ({
  minimized,
  mcVersion,
  loader,
  activeTask,
  prepareError,
  retryingTaskRead,
  commitLocked,
  onMinimize,
  onClose,
  onReselect,
  onTransitionToUpload,
}) => {
  const isFailedCommunityPrepare =
    !commitLocked &&
    activeTask?.status === 'failed' &&
    activeTask?.kind === 'community_prepare';
  const failure = isFailedCommunityPrepare ? activeTask?.community_failure : null;
  const isManualGuidanceEligible = isCommunityManualDownloadEligible(failure);
  const trustedProjectUrl = failure?.manual_download?.project_url
    ? isTrustedOfficialWebUrl(failure.provider, failure.manual_download.project_url)
    : null;
  const resumableTask = !prepareError || retryingTaskRead;

  return (
    <WorkspaceDialog
      hidden={minimized}
      minimizeOnly={resumableTask}
      onMinimize={resumableTask ? onMinimize : undefined}
      title={activeTask?.kind === 'recovery_accept' ? '确认模组恢复' : activeTask?.kind === 'install' ? '模组安装进度' : '检查模组'}
      compact
      onClose={onClose}
      footer={
        !resumableTask ? (
          <div className="flex w-full flex-wrap items-center justify-end gap-3">
            <div className="flex justify-end flex-wrap items-center gap-2">
              <button
                type="button"
                onClick={onReselect}
                className="ui-btn mc-btn mc-btn-gray"
              >
                返回重选
              </button>
              {isManualGuidanceEligible && (
                <button
                  type="button"
                  onClick={onTransitionToUpload}
                  className="ui-btn mc-btn mc-btn-green font-bold"
                >
                  上传本地文件
                </button>
              )}
            </div>
            <button type="button" onClick={onClose} className="ui-btn mc-btn mc-btn-gray">
              关闭
            </button>
          </div>
        ) : undefined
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
                ? (activeTask?.kind === 'install' ? '模组安装未完成' : '未能完成安装检查')
                : additionPhaseText(activeTask)}
            </h4>
            {!prepareError && activeTask?.current_file && (
              <p className="mt-1 break-all text-xs text-[#8e9988]">{activeTask.current_file}</p>
            )}
          </div>
        </div>

        {isFailedCommunityPrepare && isManualGuidanceEligible && failure && (
          <div className="space-y-3">
            {failure.code === 'distribution_restricted' ? (
              <div className="border border-[#7a4833] bg-[#291b16] p-3 text-xs space-y-2">
                <div className="flex items-center gap-2 font-bold text-[#e5aa95]">
                  <AlertCircle size={15} className="shrink-0" />
                  <span>CurseForge 不允许自动下载</span>
                </div>
                <p className="text-[#e8c3b5] leading-5">
                  该模组在 CurseForge 明确标记不允许第三方工具自动分发，服务端无法自动下载该版本。
                </p>
              </div>
            ) : (
              <div className="border border-[#685333] bg-[#2b251a] p-3 text-xs space-y-2">
                <div className="flex items-center gap-2 font-bold text-[#f2bf79]">
                  <AlertCircle size={15} className="shrink-0" />
                  <span>没有可用的下载链接</span>
                </div>
                <p className="text-[#ebd29a] leading-5">
                  请前往模组的官方页面，下载对应版本。
                </p>
              </div>
            )}

            {/* Exact mod identity details for finding file */}
            <div className="border border-[#46543b] bg-[#1a2017] p-3 text-xs space-y-1.5 text-[#cad8c2]">
              <div className="font-bold text-[#e5c158]">需要下载的文件</div>
              <div className="text-[11px] text-[#8e9988]">
                请前往官方项目页手动下载对应的模组文件后上传。核对信息如下：
              </div>
              <div className="space-y-1 font-mono-code text-[11px] text-[#a8bd99] pt-1">
                {failure.file_name && (
                  <div>文件名称：<span className="text-white select-all">{failure.file_name}</span></div>
                )}
                <div>版本标识：<span className="text-white select-all">{failure.version_id}</span></div>
                {(mcVersion || loader) && (
                  <div>当前环境：<span className="text-[#e5c158]">MC {mcVersion || '未知'} · {loader || '通用'}</span></div>
                )}
              </div>

              <div className="pt-2 flex flex-wrap items-center gap-3">
                {trustedProjectUrl ? (
                  <a
                    href={trustedProjectUrl}
                    target="_blank"
                    rel="noopener noreferrer"
                    className="inline-flex items-center gap-1.5 mc-btn mc-btn-green !px-3 !py-1 text-xs font-bold"
                  >
                    <ExternalLink size={13} />
                    <span>官方项目页</span>
                  </a>
                ) : (
                  <span className="text-[11px] text-[#8e9988]">暂无官方项目直达链接，请自行前往平台访问</span>
                )}
              </div>
            </div>
          </div>
        )}

        {prepareError && (
          <div role="alert" className="border border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a]">
            <p>{prepareError}</p>
          </div>
        )}
      </div>
    </WorkspaceDialog>
  );
};
