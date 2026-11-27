import React from 'react';
import { AlertCircle, AlertTriangle, Loader2, Trash2, X } from 'lucide-react';

interface DeleteInstanceDialogProps {
  instanceId: string;
  instanceName: string;
  deleting: boolean;
  deleteBlocked: boolean;
  deleteError: string;
  onConfirm: () => void;
  onClose: () => void;
}

export const DeleteInstanceDialog: React.FC<DeleteInstanceDialogProps> = ({
  instanceId,
  instanceName,
  deleting,
  deleteBlocked,
  deleteError,
  onConfirm,
  onClose,
}) => (
  <div
    className="mc-dialog-overlay"
    onClick={() => {
      if (!deleting) onClose();
    }}
  >
    <div
      role="dialog"
      aria-modal="true"
      aria-labelledby="delete-instance-title"
      onClick={(event) => event.stopPropagation()}
      className="mc-dialog-surface mc-dialog-compact"
    >
      <div className="mc-dialog-header mc-dialog-header-danger">
        <div className="flex items-center gap-2 min-w-0">
          <AlertTriangle size={16} className="shrink-0 text-[#ff6b6b]" />
          <div id="delete-instance-title" className="mc-dialog-title mc-dialog-title-danger">
            删除实例
          </div>
        </div>
        <button
          type="button"
          disabled={deleting}
          onClick={onClose}
          aria-label="关闭"
          className="ui-btn ui-btn-icon shrink-0"
        >
          <X size={16} />
        </button>
      </div>

      <div className="mc-dialog-body space-y-3">
        <p className="text-xs font-mono-code text-[#b8c2b3] leading-relaxed">
          即将删除实例 <span className="font-bold text-[#e5c158]">{instanceName}</span>
          <span className="text-[#8e9988]">（ID: {instanceId}）</span>。
          <span className="font-bold text-[#ff6b6b]">此操作不可撤销。</span>
        </p>

        <p className="border border-[#6b2b2b] bg-[#2a1212] p-3 text-[11px] font-mono-code text-[#ffb0b0] leading-relaxed">
          将永久删除全部存档、模组、配置、日志及实例记录，无法撤销。请先备份。
        </p>

        {deleteError && (
          <div className="border-2 border-[#5c1f1f] bg-[#2a1212] px-3 py-2 text-[11px] font-mono-code text-[#ffb0b0] flex items-start gap-2">
            <AlertCircle size={14} className="mt-0.5 shrink-0 text-[#ff6b6b]" />
            <span>{deleteError}</span>
          </div>
        )}
      </div>

      <div className="mc-dialog-footer">
        <button type="button" onClick={onClose} disabled={deleting} className="ui-btn">
          取消
        </button>
        <button
          type="button"
          onClick={onConfirm}
          disabled={deleting || deleteBlocked}
          title={
            deleting
              ? '正在删除实例'
              : deleteBlocked
                ? '请先停止实例后再删除'
                : '永久删除此实例'
          }
          className="ui-btn mc-btn mc-btn-red"
        >
          {deleting ? <Loader2 size={12} className="animate-spin" /> : <Trash2 size={12} />}
          {deleting ? '删除中…' : '确认删除'}
        </button>
      </div>
    </div>
  </div>
);
