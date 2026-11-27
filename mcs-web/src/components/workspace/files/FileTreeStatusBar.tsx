import { Lock, X } from 'lucide-react';
import type { FileEntry } from './api';
import { canCutEntries, describeClipboard, type ClipboardState } from './fileSelection';

type FileTreeStatusBarProps = {
  writable: boolean;
  busy: boolean;
  resolvedSelectedEntries: FileEntry[];
  clipboard: ClipboardState | null;
  treeNotice: string | null;
  onCopy: () => void;
  onCut: () => void;
  onClearSelection: () => void;
  onCancelClipboard: () => void;
  onDismissNotice: () => void;
};

export function FileTreeStatusBar({
  writable,
  busy,
  resolvedSelectedEntries,
  clipboard,
  treeNotice,
  onCopy,
  onCut,
  onClearSelection,
  onCancelClipboard,
  onDismissNotice,
}: FileTreeStatusBarProps) {
  const cutCheck = resolvedSelectedEntries.length > 1 ? canCutEntries(resolvedSelectedEntries, writable) : null;

  return (
    <>
      {!writable && (
        <div className="file-tree-status-strip is-readonly" role="status">
          <span className="file-tree-status-text">
            <Lock size={11} aria-hidden="true" />
            <span>只读模式：可浏览、下载与复制，剪切/粘贴/新建/删除需停止实例</span>
          </span>
        </div>
      )}

      {resolvedSelectedEntries.length > 1 && (
        <div className="file-tree-status-strip" role="status">
          <span className="file-tree-status-text font-mono-code">
            已选中 {resolvedSelectedEntries.length} 项
          </span>
          <div className="file-tree-status-actions">
            <button
              type="button"
              className="file-button mc-btn mc-btn-gray file-tree-mini-btn"
              disabled={busy}
              onClick={onCopy}
            >
              复制
            </button>
            <button
              type="button"
              className="file-button mc-btn mc-btn-gray file-tree-mini-btn"
              disabled={busy || !cutCheck?.allowed}
              title={cutCheck?.reason || undefined}
              onClick={onCut}
            >
              剪切
            </button>
            <button
              type="button"
              className="file-button mc-btn mc-btn-gray file-tree-mini-btn"
              disabled={busy}
              onClick={onClearSelection}
            >
              清除
            </button>
          </div>
        </div>
      )}

      {clipboard && clipboard.entries.length > 0 && (
        <div className="file-tree-status-strip" role="status" aria-live="polite">
          <span
            className="file-tree-status-text font-mono-code"
            title={clipboard.entries.map(item => item.path).join('\n')}
          >
            {describeClipboard(clipboard)}
          </span>
          <div className="file-tree-status-actions">
            <button
              type="button"
              className="file-button mc-btn mc-btn-gray file-tree-mini-btn"
              disabled={busy}
              onClick={onCancelClipboard}
            >
              <X size={11} />
              <span>取消</span>
            </button>
          </div>
        </div>
      )}

      {treeNotice && (
        <div className="file-tree-status-strip" role="status">
          <span className="file-tree-status-text font-mono-code">
            {treeNotice}
          </span>
          <div className="file-tree-status-actions">
            <button
              type="button"
              className="file-button mc-btn mc-btn-gray file-tree-mini-btn"
              onClick={onDismissNotice}
              aria-label="关闭提示"
            >
              <X size={11} />
            </button>
          </div>
        </div>
      )}

      <div className="file-tree-help-bar font-mono-code">
        右键目录/空白处可新建与上传 · Shift/Ctrl 多选 · Ctrl+C/X/V 复制粘贴
      </div>
    </>
  );
}
