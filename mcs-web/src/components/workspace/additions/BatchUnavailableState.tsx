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
    ? '安装结果待确认'
    : isRestarted
    ? '服务端已重启'
    : isStale
    ? '服务器环境或前置已变化'
    : isExpired
    ? '本次添加已过期'
    : isCancelled
    ? '已取消添加'
    : isRecoveryRequired
    ? '请先恢复实例'
    : hasChangedFiles
    ? '模组文件已部分写入'
    : '无法继续添加';

  const description = isExecutionUnavailable
    ? '安装已经开始，可能已有文件写入。请先查看任务记录，不要重复安装。'
    : isRestarted
    ? '服务端已重启，请重新选择模组。'
    : isStale
    ? '请按当前服务器环境重新选择模组。'
    : isExpired
    ? '等待确认的时间过长，请重新选择模组。'
    : isCancelled
    ? '本次添加已取消。'
    : isRecoveryRequired
    ? '请在实例管理中完成恢复，再添加模组。'
    : '无法继续添加，请重新发起。';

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
            <div className="font-bold text-[#f7adad]">安装任务：{batch.execution_task_id}</div>
            <p className="text-[11px]">
              请在任务和审计日志中核对已写入的文件及恢复记录。
            </p>
          </div>
        )}
        {/* Prominent Changed Files Warning */}
        {hasChangedFiles && (
          <div className="border border-[#7a4833] bg-[#291b16] p-2.5 text-[#ebd29a] space-y-1">
            <div className="font-bold text-[#f2bf79]">已改动的文件</div>
            <p className="text-[11px] font-mono-code text-[#dec38c]">
              {batch.changed_files.join('、')}
            </p>
            <p className="text-[10px] text-[#8e9988]">
              请先在模组列表核对这些文件，不要重复安装。
            </p>
          </div>
        )}

        {/* Prominent Refresh Error Warning */}
        {hasRefreshError && (
          <div className="border border-[#685333] bg-[#2b251a] p-2.5 text-[#ebd29a] space-y-1">
            <div className="font-bold text-[#f2bf79]">前置检查未完成</div>
            <p className="text-[11px] text-[#dec38c]">
              {batch.refresh_error}
            </p>
            <p className="text-[10px] text-[#8e9988]">
              文件已写入但后续分析异常，可稍后在模组管理点击“模组信息分析”，请勿重复安装。
            </p>
          </div>
        )}

        {batch.issues.length > 0 && (
          <div className="pt-2 border-t border-black/40 space-y-1">
            <div className="font-bold text-[11px]">详细说明</div>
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
      <div className="flex justify-end flex-wrap gap-2">
        {shouldBlockReinstall ? (
          <button
              type="button"
              onClick={onClose}
              className="ui-btn mc-btn mc-btn-gray"
            >
              返回模组列表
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
