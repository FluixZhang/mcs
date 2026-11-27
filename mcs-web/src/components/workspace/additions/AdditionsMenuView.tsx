import React from 'react';
import { Download, Upload } from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import type { BatchView } from './batchTypes';
import { isBatchActivePhase } from './additionsApi';
import { ActiveBatchAlert, UnknownLockAlert } from './AdditionsSharedUi';

interface AdditionsMenuViewProps {
  minimized: boolean;
  mcVersion: string;
  loader: string;
  batch: BatchView | null;
  batchInFlightAction: string | null;
  isBatchUnknownLocked: boolean;
  unknownCancelLocked: boolean;
  onMinimize: () => void;
  onClose: () => void;
  onOpenCatalog: () => void;
  onOpenUpload: () => void;
  onOpenBatch: () => void;
}

export const AdditionsMenuView: React.FC<AdditionsMenuViewProps> = ({
  minimized,
  mcVersion,
  loader,
  batch,
  batchInFlightAction,
  isBatchUnknownLocked,
  unknownCancelLocked,
  onMinimize,
  onClose,
  onOpenCatalog,
  onOpenUpload,
  onOpenBatch,
}) => {
  const hasActiveBatch = isBatchActivePhase(batch?.phase);
  const actionsDisabled = isBatchUnknownLocked || batchInFlightAction !== null || hasActiveBatch;

  return (
    <WorkspaceDialog
      hidden={minimized}
      onMinimize={onMinimize}
      title="添加模组"
      compact
      onClose={onClose}
      footer={
        <div className="flex w-full justify-end">
          <button type="button" onClick={onClose} className="ui-btn mc-btn mc-btn-gray">
            取消
          </button>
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
            message="已有模组正在添加，请先完成或取消。"
            onContinue={onOpenBatch}
          />
        )}
        <p className="text-xs text-[#bdc7b7] leading-6">
          当前环境：<span className="font-mono-code text-[#a2de87]">Minecraft {mcVersion} · {loader}</span>
          <br />选好文件后会先检查前置和兼容性，再由你确认安装。
        </p>

        <div className="grid gap-3 sm:grid-cols-2">
          {/* Card 1: Community Download */}
          <button
            type="button"
            disabled={actionsDisabled}
            onClick={onOpenCatalog}
            className="group flex flex-col items-start border-2 border-black bg-[#1a2017] hover:bg-[#252f20] hover:border-[#87cf69] p-4 text-left transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
          >
            <div className="flex items-center gap-2 text-[#87cf69]">
              <Download size={18} />
              <span className="font-pixel text-xs text-[#e5c158] group-hover:text-[#f2d87e]">在线找模组</span>
            </div>
            <p className="text-[11px] text-[#8e9988] mt-2 leading-relaxed">
              从 CurseForge 或 Modrinth 搜索适配当前环境的模组并选择版本。
            </p>
          </button>

          {/* Card 2: Custom Upload */}
          <button
            type="button"
            disabled={actionsDisabled}
            onClick={onOpenUpload}
            className="group flex flex-col items-start border-2 border-black bg-[#1a2017] hover:bg-[#252f20] hover:border-[#87cf69] p-4 text-left transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
          >
            <div className="flex items-center gap-2 text-[#87cf69]">
              <Upload size={18} />
              <span className="font-pixel text-xs text-[#e5c158] group-hover:text-[#f2d87e]">上传本地文件</span>
            </div>
            <p className="text-[11px] text-[#8e9988] mt-2 leading-relaxed">
              上传本地已有的 .jar 模组文件（不超过 256 MiB）。
            </p>
          </button>
        </div>
      </div>
    </WorkspaceDialog>
  );
};
