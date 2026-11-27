import React from 'react';
import type { RefObject } from 'react';
import { FileUp, Loader2, Upload } from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import type { BatchView } from './batchTypes';
import { isBatchActivePhase } from './additionsApi';
import { ActiveBatchAlert, UnknownLockAlert } from './AdditionsSharedUi';

interface AdditionsUploadViewProps {
  minimized: boolean;
  selectedFile: File | null;
  uploadProgress: number;
  uploading: boolean;
  uploadError: string;
  fileInputRef: RefObject<HTMLInputElement | null>;
  commitLocked: boolean;
  batch: BatchView | null;
  batchInFlightAction: string | null;
  isBatchUnknownLocked: boolean;
  unknownCancelLocked: boolean;
  onMinimize: () => void;
  onClose: () => void;
  onBack: () => void;
  onOpenBatch: () => void;
  onFileSelect: (file?: File | null) => void;
  onUploadSubmit: () => void;
}

export const AdditionsUploadView: React.FC<AdditionsUploadViewProps> = ({
  minimized,
  selectedFile,
  uploadProgress,
  uploading,
  uploadError,
  fileInputRef,
  commitLocked,
  batch,
  batchInFlightAction,
  isBatchUnknownLocked,
  unknownCancelLocked,
  onMinimize,
  onClose,
  onBack,
  onOpenBatch,
  onFileSelect,
  onUploadSubmit,
}) => {
  const hasActiveBatch = isBatchActivePhase(batch?.phase);

  return (
    <WorkspaceDialog
      hidden={minimized}
      onMinimize={onMinimize}
      minimizeOnly={uploading}
      title="上传模组"
      compact
      onClose={onClose}
      footer={
        <div className="flex w-full flex-wrap items-center justify-end gap-3">
          <button type="button" onClick={onBack} disabled={uploading} className="ui-btn mc-btn mc-btn-gray">
            返回
          </button>
          <div className="flex justify-end items-center gap-2">
            <button type="button" onClick={onClose} disabled={uploading} className="ui-btn mc-btn mc-btn-gray">
              取消
            </button>
            <button
              type="button"
              disabled={
                !selectedFile ||
                uploading ||
                commitLocked ||
                isBatchUnknownLocked ||
                batchInFlightAction !== null ||
                hasActiveBatch
              }
              onClick={onUploadSubmit}
              className="ui-btn mc-btn mc-btn-green gap-2 font-bold disabled:opacity-50 disabled:cursor-not-allowed"
              title={
                isBatchUnknownLocked
                  ? '请先核实上一次操作是否成功，再上传文件'
                  : hasActiveBatch
                  ? '请先完成或取消正在添加的模组，再上传文件'
                  : undefined
              }
            >
              {uploading ? <Loader2 size={14} className="animate-spin" /> : <Upload size={14} />}
              上传并检查
            </button>
          </div>
        </div>
      }
    >
      <div className="space-y-4">
        {isBatchUnknownLocked && (
          <UnknownLockAlert
            unknownCancelLocked={unknownCancelLocked}
            actionLabel="前往核实"
            onAction={onOpenBatch}
          />
        )}
        {hasActiveBatch && (
          <ActiveBatchAlert
            message="请先完成或取消正在添加的模组，再上传文件。"
            onContinue={onOpenBatch}
          />
        )}
        <p className="text-xs text-[#bdc7b7] leading-6">
          选择适用于当前 Minecraft 版本和加载器的 .jar 文件（最大 256 MiB）。
        </p>

        {/* File picker & drop zone */}
        <div
          role="button"
          tabIndex={0}
          aria-label="选择或拖拽 .jar 模组文件"
          onClick={() => fileInputRef.current?.click()}
          onKeyDown={e => {
            if (e.key === 'Enter' || e.key === ' ') {
              e.preventDefault();
              fileInputRef.current?.click();
            }
          }}
          onDragOver={e => {
            e.preventDefault();
            e.stopPropagation();
          }}
          onDrop={e => {
            e.preventDefault();
            e.stopPropagation();
            onFileSelect(e.dataTransfer.files?.[0]);
          }}
          className="border-2 border-dashed border-[#46543b] hover:border-[#87cf69] focus-visible:outline focus-visible:outline-2 focus-visible:outline-[#87cf69] bg-[#12170f] p-6 text-center cursor-pointer transition-colors"
        >
          <FileUp size={32} className="mx-auto text-[#8e9988] mb-2" />
          <p className="text-xs text-[#cad8c2] font-medium break-all">
            {selectedFile ? selectedFile.name : '点击选择或拖拽 .jar 模组文件到此处'}
          </p>
          {selectedFile && (
            <p className="text-[11px] text-[#8e9988] mt-1 font-mono-code">
              大小：{(selectedFile.size / 1024 / 1024).toFixed(2)} MiB
            </p>
          )}
          <input
            ref={fileInputRef}
            type="file"
            accept=".jar"
            className="hidden"
            onChange={e => onFileSelect(e.target.files?.[0])}
          />
        </div>

        {uploading && (
          <div className="space-y-1.5">
            <div className="flex justify-between text-xs text-[#8e9988]">
              <span>正在上传文件…</span>
              <span>{uploadProgress}%</span>
            </div>
            <div
              className="mc-progress-bar w-full"
              role="progressbar"
              aria-label="上传模组进度"
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={uploadProgress}
            >
              <div className="mc-progress-fill-running" style={{ width: `${uploadProgress}%` }} />
            </div>
          </div>
        )}

        {uploadError && (
          <p role="alert" className="text-xs text-[#edb49a]">
            ⚠️ {uploadError}
          </p>
        )}
      </div>
    </WorkspaceDialog>
  );
};
