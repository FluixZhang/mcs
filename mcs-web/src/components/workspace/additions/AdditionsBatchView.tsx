import React, { useState } from 'react';
import { CheckCircle2, Loader2 } from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import type { BatchView, RequestView } from './batchTypes';
import { BatchSelectionStage, BatchSelectionFooter, selectionShowsIssue } from './BatchSelectionStage';
import { BatchAcquiringStage } from './BatchAcquiringStage';
import { BatchAwaitingFilesStage } from './BatchAwaitingFilesStage';
import { BatchUnavailableState, BatchUnavailableFooter } from './BatchUnavailableState';
import { UnknownLockAlert } from './AdditionsSharedUi';

function getBatchPhaseTitle(batch: BatchView | null): string {
  if (!batch) return '添加模组';
  switch (batch.phase) {
    case 'resolving_metadata': return '检查前置模组';
    case 'selection_ready': return '选择前置模组';
    case 'acquiring': return '下载模组';
    case 'awaiting_files': return '补齐模组文件';
    case 'inspecting': return '检查模组文件';
    case 'final_review': return '确认安装';
    case 'submitted': return '已提交安装';
    case 'completed': return '添加结果';
    case 'expired': return '本次添加已过期';
    case 'stale': return '服务器环境已变化';
    case 'cancelled': return '已取消添加';
    case 'recovery_required': return '请先恢复实例';
    case 'unavailable':
    default: return '添加模组';
  }
}

interface AdditionsBatchViewProps {
  minimized: boolean;
  batch: BatchView | null;
  batchLoading: boolean;
  batchActionError: string;
  batchInFlightAction: string | null;
  isBatchUnknownLocked: boolean;
  unknownCancelLocked: boolean;
  onMinimize: () => void;
  onClose: () => void;
  onSelectOptional: (optionalIds: string[]) => void;
  onStartAcquisition: () => void;
  onRetryFiles: (fileIds: string[]) => void;
  onSyncModrinth: (fileIds: string[]) => void;
  onUploadSingleFile: (file: File) => Promise<{ success: boolean; request: RequestView | null; error?: string }>;
  onCancelBatch: () => void;
  onResolveUnknownPost: () => void;
  onResetToCatalog: () => void;
}

export const AdditionsBatchView: React.FC<AdditionsBatchViewProps> = ({
  minimized,
  batch,
  batchLoading,
  batchActionError,
  batchInFlightAction,
  isBatchUnknownLocked,
  unknownCancelLocked,
  onMinimize,
  onClose,
  onSelectOptional,
  onStartAcquisition,
  onRetryFiles,
  onSyncModrinth,
  onUploadSingleFile,
  onCancelBatch,
  onResolveUnknownPost,
  onResetToCatalog,
}) => {
  const [batchFooterTarget, setBatchFooterTarget] = useState<HTMLDivElement | null>(null);

  const isDynamic = Boolean(batch && ['resolving_metadata', 'acquiring', 'inspecting'].includes(batch.phase));
  const isUnavailable = Boolean(batch && ['unavailable', 'expired', 'stale', 'cancelled', 'failed', 'recovery_required'].includes(batch.phase));
  const resumableBatch = batch
    ? !isUnavailable && !['submitted', 'completed'].includes(batch.phase)
    : batchLoading || batchInFlightAction !== null || isBatchUnknownLocked;

  return (
    <WorkspaceDialog
      hidden={minimized}
      onMinimize={resumableBatch ? onMinimize : undefined}
      title={getBatchPhaseTitle(batch)}
      minimizeOnly={resumableBatch}
      wide={batch?.phase === 'selection_ready' || batch?.phase === 'awaiting_files'}
      compact={!batch || isDynamic}
      onClose={onClose}
      footer={
        <div className="flex w-full flex-wrap items-center justify-end gap-3 text-xs text-[#8e9988]">
          <div className="flex items-center gap-2 empty:hidden">
            {batch && batch.capabilities.can_cancel && ['selection_ready', 'resolving_metadata', 'acquiring', 'inspecting'].includes(batch.phase) && (
              <button
                type="button"
                disabled={batchInFlightAction === 'cancel' || isBatchUnknownLocked}
                onClick={onCancelBatch}
                className="ui-btn mc-btn mc-btn-gray text-[#e07a5f] hover:text-white"
              >
                {batchInFlightAction === 'cancel' ? '正在取消…' : batch.phase === 'acquiring' ? '取消下载' : '取消添加'}
              </button>
            )}
          </div>
          {!isUnavailable && (
            <div className="flex justify-end flex-wrap items-center gap-2 empty:hidden">
              {/* Keep cancellation in the upload stage so it can stop its local sequential queue immediately. */}
              {batch?.phase === 'awaiting_files' && (
                <div className="flex justify-end flex-wrap gap-2 empty:hidden" ref={setBatchFooterTarget} />
              )}
              {!resumableBatch && (
                <button type="button" onClick={onClose} className="ui-btn mc-btn mc-btn-gray">关闭</button>
              )}
            </div>
          )}
          {batch?.phase === 'selection_ready' && (
            <BatchSelectionFooter
              batch={batch}
              onConfirmAcquire={onStartAcquisition}
              isSubmitting={batchInFlightAction !== null || isBatchUnknownLocked}
            />
          )}
          {batch && isUnavailable && (
            <BatchUnavailableFooter
              batch={batch}
              onClose={onClose}
              onReset={onResetToCatalog}
            />
          )}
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
        {batchLoading && !batch && (
          <div className="flex items-center gap-3 py-6 text-xs text-[#cad8c2]">
            <Loader2 size={20} className="animate-spin text-[#87cf69]" />
            <span>正在读取模组信息…</span>
          </div>
        )}

        {batchActionError && !selectionShowsIssue(batch, batchActionError) && (
          <div role="alert" className="border border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a]">
            {batchActionError}
          </div>
        )}

        {batch && batch.phase === 'resolving_metadata' && (
          <div className="flex items-center gap-3 py-6 text-xs text-[#cad8c2]">
            <Loader2 size={18} className="animate-spin text-[#5fd4f0]" />
            <span className="font-semibold text-sm text-[#e5c158]">正在查找前置模组…</span>
          </div>
        )}

        {batch && batch.phase === 'selection_ready' && (
          <BatchSelectionStage
            batch={batch}
            onToggleOptional={onSelectOptional}
            isSubmitting={batchInFlightAction !== null || isBatchUnknownLocked}
          />
        )}

        {batch && batch.phase === 'acquiring' && (
          <BatchAcquiringStage batch={batch} />
        )}

        {batch && batch.phase === 'awaiting_files' && (
          <BatchAwaitingFilesStage
            batch={batch}
            footerTarget={batchFooterTarget}
            onUploadFile={onUploadSingleFile}
            onSyncModrinth={onSyncModrinth}
            onRetryFiles={onRetryFiles}
            onCancel={onCancelBatch}
            isCancelling={batchInFlightAction === 'cancel'}
            inFlightAction={batchInFlightAction}
            unknownPostLocked={isBatchUnknownLocked}
          />
        )}

        {batch && batch.phase === 'inspecting' && (
          <div className="flex items-center gap-3 py-6 text-xs text-[#cad8c2]">
            <Loader2 size={20} className="animate-spin text-[#87cf69]" />
            <div>
              <div className="font-bold text-sm text-[#e5c158]">正在检查下载的文件…</div>
              <div className="text-[11px] text-[#8e9988] mt-1">
                检查完成后即可查看安装内容。
              </div>
            </div>
          </div>
        )}

        {batch && (batch.phase === 'submitted' || batch.phase === 'completed') && (
          <div className="space-y-4 py-3 text-xs">
            <div role="status" className="border-2 border-[#3f6b32] bg-[#182316] p-4 text-xs text-[#c8edb6] space-y-2.5">
              <div className="flex items-center gap-2 font-bold text-sm text-[#9bd983]">
                <CheckCircle2 size={18} className="shrink-0" />
                <span>{batch.phase === 'completed' ? '处理完成' : '已提交安装'}</span>
              </div>
              <p className="leading-5 text-[11px] text-[#bdc7b7]">
                {batch.phase === 'completed'
                  ? batch.changed_files && batch.changed_files.length > 0
                    ? '模组文件已放入服务器的 mods 目录。'
                    : batch.issues.some(i => i.code === 'already_satisfied')
                    ? '无需新增文件；未执行安装。'
                    : '没有文件改动。'
                  : '安装已在后台开始，可在任务列表查看结果。'}
              </p>

              {batch.changed_files && batch.changed_files.length > 0 && (
                <div className="border border-[#2d4d24] bg-[#141d12] p-2.5 space-y-1">
                  <div className="font-bold text-[#87cf69]">实际写入文件：</div>
                  <div className="font-mono-code text-[11px] text-[#a4bd9b]">
                    {batch.changed_files.join('、')}
                  </div>
                </div>
              )}

              {batch.refresh_error && (
                <div className="border border-[#685333] bg-[#2b251a] p-2.5 text-[#ebd29a] space-y-1">
                  <div className="font-bold text-[#f2bf79]">前置检查未完成</div>
                  <div className="text-[11px] text-[#dec38c]">{batch.refresh_error}</div>
                  <div className="text-[10px] text-[#8e9988]">文件已就绪，但后续分析未完成。可稍后在模组管理点击“模组信息分析”。</div>
                </div>
              )}

              {batch.issues.length > 0 && (
                <div className="border-t border-[#2d4d24] pt-2 space-y-1 text-[11px]">
                  <div className="font-bold text-[#9bd983]">提示</div>
                  <ul className="list-disc pl-5 space-y-0.5 text-[#a4bd9b]">
                    {batch.issues.map((issue, idx) => (
                      <li key={idx}>{issue.message}</li>
                    ))}
                  </ul>
                </div>
              )}
            </div>
          </div>
        )}

        {batch && ['unavailable', 'expired', 'stale', 'cancelled', 'failed', 'recovery_required'].includes(batch.phase) && (
          <BatchUnavailableState batch={batch} />
        )}
      </div>
    </WorkspaceDialog>
  );
};
