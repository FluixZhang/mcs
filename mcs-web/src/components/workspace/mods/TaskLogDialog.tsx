import React from 'react';
import { AlertCircle, CheckCircle2, ExternalLink, Loader2 } from 'lucide-react';
import { OperationLog } from '../OperationLog';
import { WorkspaceDialog } from '../WorkspaceDialog';
import {
  getCommunityFailureLabel,
  isCommunityManualDownloadEligible,
  isTrustedOfficialWebUrl,
} from '../modAdditionsTypes';
import {
  BUTTON_CLASS,
  isActiveTask,
  isMaintenanceTask,
  isTaskPlanReady,
  taskKindLabel,
  taskPhaseSummary,
  type BatchSummary,
  type UnifiedTaskItem,
} from './modsTypes';

export interface TaskLogDialogProps {
  instanceId: string;
  logId: string;
  hidden: boolean;
  showOperationLog: boolean;
  selectedTask?: UnifiedTaskItem;
  visibleTasks: UnifiedTaskItem[];
  batchViews: Record<string, BatchSummary>;
  nowMs: number;
  statusError: string;
  error: string;
  working: boolean;
  statusReady: boolean;
  addDisabled: boolean;
  additionsOpen: boolean;
  addTitle?: string;
  mcVersion: string;
  loader: string;
  onMinimize: () => void;
  onOpenAdditionsWithBatch: (batchId: string) => void;
  onOpenAdditionsWithTask: (taskId: string) => void;
  onOpenAdditionsWithUpload: () => void;
  onCancelTask: (task: UnifiedTaskItem) => void;
}

export const TaskLogDialog: React.FC<TaskLogDialogProps> = ({
  instanceId,
  logId,
  hidden,
  showOperationLog,
  selectedTask,
  visibleTasks,
  batchViews,
  nowMs,
  statusError,
  error,
  working,
  statusReady,
  addDisabled,
  additionsOpen,
  addTitle,
  mcVersion,
  loader,
  onMinimize,
  onOpenAdditionsWithBatch,
  onOpenAdditionsWithTask,
  onOpenAdditionsWithUpload,
  onCancelTask,
}) => (
  <WorkspaceDialog
    title={selectedTask && isMaintenanceTask(selectedTask.kind) ? `${taskKindLabel(selectedTask.kind)}日志` : '模组任务日志'}
    wide
    hidden={hidden}
    onMinimize={onMinimize}
    minimizeOnly
    onClose={onMinimize}
  >
    <div className="space-y-3">
      {statusError && (
        <p role="alert" className="text-xs text-[#edb49a]">
          {statusError}。任务状态暂未核实。
        </p>
      )}
      {error && (
        <p role="alert" className="text-xs text-[#edb49a]">
          {error}
        </p>
      )}
      {visibleTasks.map(task => {
        const isActive = ['queued', 'running'].includes(task.status);
        const isPlanReady = isTaskPlanReady(task, nowMs);
        const isStalePlan =
          task.status === 'succeeded' &&
          (task.phase === 'plan_expired' ||
            task.phase === 'plan_unavailable' ||
            task.phase === 'plan_cancelled' ||
            (task.phase === 'plan_ready' && !isPlanReady));
        const isPhaseWaitingOrVerifying = [
          'waiting_sync',
          'waiting_mod_scan',
          'draining_mod_scan',
          'verifying_inventory',
        ].includes(task.phase);
        const currentFile = isActive && !isPhaseWaitingOrVerifying && task.current_file ? task.current_file : '';
        const detailText = !isActive
          ? ''
          : task.phase === 'waiting_sync'
          ? '等待模组信息更新完成'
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
                {isActive ? (
                  <Loader2 size={14} className="animate-spin text-[#5fd4f0]" />
                ) : task.status === 'succeeded' && !isStalePlan ? (
                  <CheckCircle2 size={14} className="text-[#7be068]" />
                ) : (
                  <AlertCircle size={14} className="text-[#edb49a]" />
                )}
                <span className="truncate font-medium">
                  {taskKindLabel(task.kind)} · {taskPhaseSummary(task, nowMs)}
                </span>
              </div>
              <div className="flex items-center gap-2 shrink-0">
                {task.batch_id &&
                  (() => {
                    const bp = batchViews[task.batch_id]?.phase;
                    if (bp === 'selection_ready') {
                      return (
                        <button
                          type="button"
                          className="mc-btn mc-btn-green !px-2 !py-0.5 !text-[10px] font-bold"
                          onClick={() => onOpenAdditionsWithBatch(task.batch_id!)}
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
                          onClick={() => onOpenAdditionsWithBatch(task.batch_id!)}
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
                          onClick={() => onOpenAdditionsWithBatch(task.batch_id!)}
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
                        onClick={() => onOpenAdditionsWithBatch(task.batch_id!)}
                      >
                        查看进度
                      </button>
                    );
                  })()}
                {!task.batch_id && isPlanReady && (
                  <button
                    type="button"
                    className="mc-btn mc-btn-green !px-2 !py-0.5 !text-[10px] font-bold"
                    onClick={() => onOpenAdditionsWithTask(task.id)}
                  >
                    确认安装
                  </button>
                )}
                {isActive && (
                  <button
                    type="button"
                    disabled={
                      working ||
                      !statusReady ||
                      Boolean(statusError) ||
                      task.cancel_requested ||
                      ['publishing', 'saving', 'draining_mod_scan'].includes(task.phase)
                    }
                    className={BUTTON_CLASS}
                    onClick={() => onCancelTask(task)}
                  >
                    取消
                  </button>
                )}
              </div>
            </div>
            {isActive && (
              <>
                <div
                  className="mt-2 mc-progress-bar w-full"
                  role="progressbar"
                  aria-label="模组任务进度"
                  aria-valuemin={0}
                  aria-valuemax={task.total || undefined}
                  aria-valuenow={task.total ? task.completed : undefined}
                >
                  {task.total ? (
                    <div
                      className="mc-progress-fill-running"
                      style={{
                        width: `${Math.min(100, Math.round((task.completed / task.total) * 100))}%`,
                      }}
                    />
                  ) : (
                    <div className="mc-progress-fill-running mc-progress-fill-indeterminate" />
                  )}
                </div>
                <div className="mt-2 flex gap-3 text-[11px] text-[#8c9c83]">
                  <span>
                    {task.completed} / {task.total}
                  </span>
                  <span className="truncate" title={currentFile || undefined}>
                    {detailText}
                  </span>
                </div>
              </>
            )}
            {task.kind === 'community_prepare' &&
              task.status === 'failed' &&
              task.community_failure &&
              (() => {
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
                      <span className="font-bold text-[#e5aa95]">{getCommunityFailureLabel(cf.code)}</span>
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
                          onClick={onOpenAdditionsWithUpload}
                          className="mc-btn mc-btn-green !px-2 !py-0.5 !text-[10px] font-bold disabled:opacity-50 disabled:cursor-not-allowed"
                        >
                          上传文件
                        </button>
                      </div>
                    </div>
                    <div className="space-y-0.5 font-mono-code text-[10px] text-[#bda79e]">
                      {cf.file_name && <div>文件：{cf.file_name}</div>}
                      <div>版本：{cf.version_id}</div>
                      {(mcVersion || loader) && (
                        <div>
                          环境：MC {mcVersion || '未知'} · {loader || '通用'}
                        </div>
                      )}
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
                ⚠️ 模组变动已写入，但后续依赖分析异常：{task.refresh_error}
                （可稍后点击“模组信息分析”，不要重复安装）
              </div>
            )}
          </div>
        );
      })}
      {showOperationLog && (
        <OperationLog
          instanceId={instanceId}
          logId={selectedTask?.phase === 'waiting_sync' && selectedTask.depends_on ? selectedTask.depends_on : logId}
          live={isActiveTask(selectedTask)}
        />
      )}
    </div>
  </WorkspaceDialog>
);
