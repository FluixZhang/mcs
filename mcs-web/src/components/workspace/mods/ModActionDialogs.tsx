import React from 'react';
import { Loader2 } from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import { ModIcon } from './ModVisuals';
import type { Mod } from './modsTypes';

export interface EnableModDialogProps {
  modAction: { mod: Mod; kind: 'enable'; forceReason?: string };
  submitting: boolean;
  working: boolean;
  busy: boolean;
  writable: boolean;
  actionStale: boolean;
  actionMod?: Mod;
  error: string;
  onClose: () => void;
  onSubmit: () => void;
}

export const EnableModDialog: React.FC<EnableModDialogProps> = ({
  modAction,
  submitting,
  working,
  busy,
  writable,
  actionStale,
  actionMod,
  error,
  onClose,
  onSubmit,
}) => (
  <WorkspaceDialog
    title={modAction.forceReason ? '强制启用确认' : '启用模组'}
    compact
    danger={!!modAction.forceReason}
    onClose={onClose}
    footer={
      <div className="flex w-full justify-end gap-3">
        <button className="ui-btn mc-btn mc-btn-gray" disabled={submitting} onClick={onClose}>
          取消
        </button>
        <button
          className={`ui-btn ${modAction.forceReason ? 'mc-btn mc-btn-red' : 'mc-btn mc-btn-green'}`}
          disabled={working || busy || !writable || actionStale || !actionMod || !actionMod.toggleable}
          onClick={onSubmit}
        >
          {submitting ? (
            <>
              <Loader2 size={14} className="animate-spin" />
              提交中…
            </>
          ) : modAction.forceReason ? (
            '确认强制启用'
          ) : (
            '确认启用'
          )}
        </button>
      </div>
    }
  >
    <div className="flex items-start gap-4 border-2 border-black bg-[#1d231b] p-4">
      <ModIcon mod={modAction.mod} />
      <div className="min-w-0">
        <h3 className="break-words font-pixel text-sm leading-7 text-[#e5c158]">
          {modAction.mod.name || modAction.mod.file}
        </h3>
        <p className="mt-2 break-all font-mono-code text-xs text-[#8e9988]">{modAction.mod.file}</p>
      </div>
    </div>
    <p className="mt-4 text-sm leading-7 text-[#bdc7b7]">启用后将在下次启动实例时加载此模组。</p>
    {modAction.forceReason && (
      <div role="alert" className="mt-3 border border-[#684333] bg-[#2b211a] p-3 text-xs leading-6 text-[#edb49a]">
        <p>{modAction.forceReason}</p>
        <p>强制启用可能导致启动失败或模组不兼容。只有再次确认才会提交强制启用请求。</p>
      </div>
    )}
    {actionStale && (
      <p role="alert" className="mt-3 text-xs text-[#edb49a]">
        模组文件或状态已变化，本次确认已过期。请关闭对话框并刷新列表后重新选择。
      </p>
    )}
    {error && (
      <p role="alert" className="mt-3 text-xs text-[#edb49a]">
        {error}
      </p>
    )}
    {(!writable || busy) && (
      <p className="mt-3 text-xs text-[#86947d]">请先停止实例、解决恢复状态并等待活动任务完成。</p>
    )}
  </WorkspaceDialog>
);

export interface ClearMetadataDialogProps {
  submitting: boolean;
  working: boolean;
  busy: boolean;
  error: string;
  onClose: () => void;
  onConfirm: () => void;
}

export const ClearMetadataDialog: React.FC<ClearMetadataDialogProps> = ({
  submitting,
  working,
  busy,
  error,
  onClose,
  onConfirm,
}) => (
  <WorkspaceDialog
    title="清除识别缓存"
    compact
    danger
    onClose={onClose}
    footer={
      <div className="flex w-full justify-end gap-3">
        <button className="ui-btn mc-btn mc-btn-gray" disabled={submitting} onClick={onClose}>
          取消
        </button>
        <button className="ui-btn mc-btn mc-btn-red gap-2" disabled={working || busy} onClick={onConfirm}>
          {submitting ? (
            <>
              <Loader2 size={14} className="animate-spin" />
              正在清理…
            </>
          ) : (
            '确认清理'
          )}
        </button>
      </div>
    }
  >
    <p className="text-sm leading-7 text-[#bdc7b7]">
      这会清除已识别的模组信息与分析结果，通常只用于排查异常。清除后可点击“模组信息分析”重新生成。
    </p>
    <p className="mt-3 border-2 border-[#46543b] bg-[#12170f] p-3 text-xs leading-6 text-[#a8bd99]">
      不会删除 JAR 文件，也不会删除历史事件日志。
    </p>
    {error && (
      <p role="alert" className="mt-3 text-xs text-[#edb49a]">
        {error}
      </p>
    )}
  </WorkspaceDialog>
);
