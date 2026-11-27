import { AlertCircle, AlertTriangle } from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import type { FileEntry, TextDocument, ViewerMode } from './api';
import { VIEWER_LABELS } from './OpenWith';
import { ChangeComparison, editorText } from './TextEditor';

type FileManagerDialogsProps = {
  compare: boolean;
  document: TextDocument | null;
  value: string;
  serverCopy: TextDocument | null;
  pendingLeave: (() => void) | null;
  pendingModeConfirm: { path: string; revision: string; mode: ViewerMode } | null;
  viewerEntry: FileEntry | null;
  errorDialog: { title: string; message: string } | null;
  busy: boolean;
  canEdit: boolean;
  conflict: boolean;
  auditWarning: string;
  error: string;
  onCloseCompare: () => void;
  onCloseServerCopy: () => void;
  onClosePendingLeave: () => void;
  onDiscardAndLeave: () => void;
  onSaveAndLeave: () => void;
  onClosePendingModeConfirm: () => void;
  onConfirmModeSwitch: (mode: ViewerMode) => void;
  onCloseErrorDialog: () => void;
};

export function FileManagerDialogs({
  compare,
  document,
  value,
  serverCopy,
  pendingLeave,
  pendingModeConfirm,
  viewerEntry,
  errorDialog,
  busy,
  canEdit,
  conflict,
  auditWarning,
  error,
  onCloseCompare,
  onCloseServerCopy,
  onClosePendingLeave,
  onDiscardAndLeave,
  onSaveAndLeave,
  onClosePendingModeConfirm,
  onConfirmModeSwitch,
  onCloseErrorDialog,
}: FileManagerDialogsProps) {
  return (
    <>
      {compare && document && (
        <WorkspaceDialog title="比较改动" wide onClose={onCloseCompare}>
          <ChangeComparison original={editorText(document)} changed={value} />
        </WorkspaceDialog>
      )}

      {serverCopy && (
        <WorkspaceDialog title="服务器版本与本地编辑" wide onClose={onCloseServerCopy}>
          <p className="file-warning">
            只比较，不覆盖本地编辑。需要重新读取时，关闭此窗口后使用「重新读取」。
          </p>
          <ChangeComparison original={editorText(serverCopy)} changed={value} />
        </WorkspaceDialog>
      )}

      {pendingLeave && (
        <WorkspaceDialog
          title="未保存的修改"
          compact
          danger
          onClose={onClosePendingLeave}
          footer={
            <>
              <button
                type="button"
                className="ui-btn mc-btn mc-btn-gray"
                disabled={busy}
                onClick={onClosePendingLeave}
              >
                留在此处
              </button>
              <button
                type="button"
                className="ui-btn mc-btn mc-btn-red"
                disabled={busy}
                onClick={onDiscardAndLeave}
              >
                放弃并继续
              </button>
              <button
                type="button"
                className="ui-btn mc-btn mc-btn-green"
                disabled={busy || !canEdit || conflict}
                onClick={onSaveAndLeave}
              >
                保存并继续
              </button>
            </>
          }
        >
          <div className="instance-files file-modal">
            <div className="file-modal-alert-card is-danger">
              <AlertTriangle size={18} className="text-[#f08570] shrink-0 mt-0.5" />
              <div className="file-modal-alert-content">
                <p className="font-semibold text-[#ffc5b8]">当前文件有未保存的修改</p>
                <p className="text-xs text-[#d19c90] mt-1">离开前如何处理当前编辑内容？</p>
              </div>
            </div>
            {auditWarning && <p className="file-warning">{auditWarning}</p>}
            {error && <p className="file-error" role="alert">{error}</p>}

            {(!canEdit || conflict) && (
              <p className="file-hint">当前无法保存，可留在此处复制内容或放弃修改。</p>
            )}
          </div>
        </WorkspaceDialog>
      )}

      {pendingModeConfirm && viewerEntry &&
        pendingModeConfirm.path === viewerEntry.path &&
        pendingModeConfirm.revision === viewerEntry.revision && (
        <WorkspaceDialog
          title="确认打开方式"
          compact
          onClose={onClosePendingModeConfirm}
          footer={
            <>
              <button
                type="button"
                className="ui-btn mc-btn mc-btn-gray"
                onClick={onClosePendingModeConfirm}
              >
                取消
              </button>
              <button
                type="button"
                className="ui-btn mc-btn mc-btn-green"
                onClick={() => onConfirmModeSwitch(pendingModeConfirm.mode)}
              >
                确认切换
              </button>
            </>
          }
        >
          <div className="space-y-3">
            <p className="font-mono-code text-sm leading-relaxed" style={{ color: '#dce8d3' }}>
              该文件默认推荐以「<strong style={{ color: '#7be068' }}>{VIEWER_LABELS[viewerEntry.default_viewer || 'info']}</strong>」打开。
            </p>
            <p className="font-mono-code text-sm leading-relaxed" style={{ color: '#ffaaaa' }}>
              确定要以「<strong style={{ color: '#e5c158' }}>{VIEWER_LABELS[pendingModeConfirm.mode]}</strong>」打开吗？若文件格式不匹配可能无法正常显示。
            </p>
          </div>
        </WorkspaceDialog>
      )}

      {errorDialog && (
        <WorkspaceDialog
          title={errorDialog.title || '操作失败'}
          compact
          danger
          onClose={onCloseErrorDialog}
          footer={
            <button
              type="button"
              className="ui-btn mc-btn mc-btn-green"
              onClick={onCloseErrorDialog}
            >
              确定
            </button>
          }
        >
          <div className="instance-files file-modal">
            <div className="file-modal-alert-card is-danger">
              <AlertCircle size={20} className="text-[#f08570] shrink-0 mt-0.5" />
              <div className="file-modal-alert-content">
                <p className="file-error-dialog-text font-mono-code" role="alert">
                  {errorDialog.message}
                </p>
              </div>
            </div>
          </div>
        </WorkspaceDialog>
      )}
    </>
  );
}
