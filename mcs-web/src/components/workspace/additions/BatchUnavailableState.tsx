import React from 'react';
import { AlertCircle, AlertTriangle, RefreshCw } from 'lucide-react';
import type { BatchView } from './batchTypes';

interface BatchUnavailableStateProps {
  batch: BatchView;
}

export const BatchUnavailableState: React.FC<BatchUnavailableStateProps> = ({
  batch,
}) => {
  const isRestarted = batch.issues.some(i => i.code === 'process_restarted');
  const isExpired = batch.phase === 'expired';
  const isStale = batch.phase === 'stale';
  const isCancelled = batch.phase === 'cancelled';
  const isRecoveryRequired = batch.phase === 'recovery_required';
  const hasExecutionTask = Boolean(batch.execution_task_id);
  const isExecutionUnavailable = Boolean(
    hasExecutionTask &&
    (batch.phase === 'unavailable' || batch.phase === 'failed' || isRecoveryRequired || batch.issues.some(i => i.code === 'execution_unavailable'))
  );
  const hasChangedFiles = Boolean(batch.changed_files && batch.changed_files.length > 0);
  const hasRefreshError = Boolean(batch.refresh_error);

  const heading = isExecutionUnavailable
    ? '发布结果未确认，需核对记录'
    : isRestarted
    ? '服务端已重启'
    : isStale
    ? '上下文或选择条件已变化'
    : isExpired
    ? '安装批次已过期'
    : isCancelled
    ? '安装批次已取消'
    : isRecoveryRequired
    ? '实例需先恢复状态'
    : hasChangedFiles
    ? '模组文件已部分写入'
    : '当前批次已不可继续';

  const description = isExecutionUnavailable
    ? '安装发布任务已启动但当前结果未确认，空改动列表不证明未写入物理文件。为防重复写入或状态覆盖已暂停操作，请核对发布与恢复记录。'
    : isRestarted
    ? '服务端已重启，当前批次及暂存授权已失效，请重新发起。'
    : isStale
    ? '环境上下文或前置依赖选择条件已发生变化，当前批次已失效，请重新选择。'
    : isExpired
    ? '当前批次已超过安全时效（租期已到），请重新发起。'
    : isCancelled
    ? '该安装批次已被显式取消。'
    : isRecoveryRequired
    ? '实例存在未决恢复要求，无法继续操作。请先前往实例管理处理恢复。'
    : '当前批次已不可继续，请重新发起。';

  return (
    <div className="space-y-4 py-3 text-xs">
      <div
        role="alert"
        className={`border-2 p-4 space-y-2.5 ${
          isCancelled || isExpired || isStale
            ? 'border-[#685333] bg-[#2b251a] text-[#ebd29a]'
            : 'border-[#802f2f] bg-[#291414] text-[#f09c9c]'
        }`}
      >
        <div className="flex items-center gap-2 font-bold text-sm">
          {isCancelled || isExpired || isStale ? (
            <AlertTriangle size={18} className="shrink-0 text-[#f2bf79]" />
          ) : (
            <AlertCircle size={18} className="shrink-0 text-[#f7adad]" />
          )}
          <span>{heading}</span>
        </div>
        <p className="leading-5 text-[11px] text-[#dec38c]">
          {description}
        </p>

        {/* Prominent Execution / Publication Outcome Warning */}
        {(isExecutionUnavailable || (hasExecutionTask && !isCancelled)) && (
          <div className="border border-[#802f2f] bg-[#291414] p-2.5 text-[#f09c9c] space-y-1">
            <div className="font-bold text-[#f7adad]">⚠️ 发布结果未确认（关联安装任务 {batch.execution_task_id}）：</div>
            <p className="text-[11px]">
              该批次已启动安装发布流程，发布进程或租约状态未确认，空改动列表不证明未写入物理文件。为防覆盖或状态破坏已禁止直接重新安装，请前往任务与审计日志核对发布和恢复记录。
            </p>
          </div>
        )}
        {/* Prominent Changed Files Warning */}
        {hasChangedFiles && (
          <div className="border border-[#7a4833] bg-[#291b16] p-2.5 text-[#ebd29a] space-y-1">
            <div className="font-bold text-[#f2bf79]">⚠️ 文件已实际改动：</div>
            <p className="text-[11px] font-mono-code text-[#dec38c]">
              已写入磁盘文件：{batch.changed_files.join('、')}
            </p>
            <p className="text-[10px] text-[#8e9988]">
              物理文件已产生改动，切勿盲目重复安装，请在模组列表中核对当前状态。
            </p>
          </div>
        )}

        {/* Prominent Refresh Error Warning */}
        {hasRefreshError && (
          <div className="border border-[#685333] bg-[#2b251a] p-2.5 text-[#ebd29a] space-y-1">
            <div className="font-bold text-[#f2bf79]">⚠️ 后续依赖同步异常：</div>
            <p className="text-[11px] text-[#dec38c]">
              {batch.refresh_error}
            </p>
            <p className="text-[10px] text-[#8e9988]">
              文件已写入但后续分析异常，可稍后在模组管理点击“检查模组”，请勿重复安装。
            </p>
          </div>
        )}

        {/* Prominent Recovery Required Warning */}
        {isRecoveryRequired && (
          <div className="border border-[#802f2f] bg-[#291414] p-2.5 text-[#f09c9c] space-y-1">
            <div className="font-bold text-[#f7adad]">⚠️ 实例处于未决恢复状态：</div>
            <p className="text-[11px]">
              必须先解决实例恢复状态才能继续进行任何模组写入操作。
            </p>
          </div>
        )}

        {batch.issues.length > 0 && (
          <div className="pt-2 border-t border-black/40 space-y-1">
            <div className="font-bold text-[11px]">原因明细：</div>
            <ul className="list-disc pl-5 space-y-0.5 text-[11px]">
              {batch.issues.map((issue, idx) => (
                <li key={idx}>{issue.message}</li>
              ))}
            </ul>
          </div>
        )}
      </div>
    </div>
  );
};

export function BatchUnavailableFooter({ batch, onReset, onClose }: {
  batch: BatchView;
  onReset: () => void;
  onClose: () => void;
}) {
  const shouldBlockReinstall = batch.phase === 'recovery_required' ||
    Boolean(batch.changed_files?.length || batch.refresh_error || batch.execution_task_id);
  return (
      <div className="flex flex-wrap gap-2">
        {shouldBlockReinstall ? (
          <button
              type="button"
              onClick={onClose}
              className="ui-btn mc-btn mc-btn-gray"
            >
              关闭并查看当前模组
          </button>
        ) : (
          <>
            <button type="button" onClick={onClose} className="ui-btn mc-btn mc-btn-gray">关闭</button>
          <button
            type="button"
            onClick={onReset}
            className="ui-btn mc-btn mc-btn-green"
          >
            <RefreshCw size={13} />
            重新选择模组
          </button>
          </>
        )}
      </div>
  );
}
