import React from 'react';
import { Loader2, Download, XCircle } from 'lucide-react';
import type { BatchView } from './batchTypes';

interface BatchAcquiringStageProps {
  batch: BatchView;
  onCancel: () => void;
  isCancelling: boolean;
}

export const BatchAcquiringStage: React.FC<BatchAcquiringStageProps> = ({
  batch,
  onCancel,
  isCancelling,
}) => {
  const { completed, total, current_file } = batch.progress;
  const percentage = total > 0 ? Math.min(100, Math.round((completed / total) * 100)) : 0;

  return (
    <div className="space-y-4 py-3 text-xs">
      <div className="flex items-center gap-3">
        <Loader2 size={24} className="animate-spin text-[#87cf69] shrink-0" />
        <div className="min-w-0 flex-1">
          <h4 className="font-pixel text-sm text-[#e5c158]">
            正在下载并校验已选模组文件…
          </h4>
          <p className="mt-1 text-[#8e9988]">
            仅下载本次确认选中的模组与闭包依赖，并校验哈希完整性。
          </p>
        </div>
      </div>

      {/* Progress Card */}
      <div className="border-2 border-black bg-[#1a2017] p-4 space-y-3">
        <div className="flex items-center justify-between text-xs text-[#cad8c2] font-mono-code">
          <span>下载进度：{completed} / {total} 项</span>
          <span className="font-bold text-[#87cf69]">{percentage}%</span>
        </div>
        <div className="h-2 w-full overflow-hidden border border-black bg-[#12170f]">
          <div
            className="h-full bg-[#87cf69] transition-all duration-300"
            style={{ width: `${percentage}%` }}
          />
        </div>
        {current_file && (
          <div className="flex items-center gap-2 text-[11px] text-[#8e9988] truncate">
            <Download size={12} className="shrink-0 text-[#87cf69]" />
            <span className="truncate font-mono-code">{current_file}</span>
          </div>
        )}
      </div>

      <div className="flex items-center justify-between text-[11px] text-[#8e9988]">
        <span>关闭此弹窗不会取消下载任务，下载完成后可在任务列表或重新打开继续确认。</span>
        {batch.capabilities.can_cancel && (
          <button
            type="button"
            disabled={isCancelling}
            onClick={onCancel}
            className="mc-btn mc-btn-gray text-xs !px-3 !py-1 text-[#e07a5f] hover:text-white"
          >
            {isCancelling ? '正在取消…' : '取消下载并排空'}
          </button>
        )}
      </div>
    </div>
  );
};
