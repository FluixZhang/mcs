import { useEffect, useRef } from 'react';
import { AlertTriangle, FileDiff, Loader2, X } from 'lucide-react';
import type { TransferMode, TransferPreflightItem, TransferResolution } from './transferApi.ts';
import { GitDiffViewer } from './gitDiff.tsx';

export interface TransferDiffModalProps {
  item: TransferPreflightItem;
  loading: boolean;
  error?: string;
  original?: string;
  changed?: string;
  metaNotice?: string;
  resolution?: TransferResolution;
  mode: TransferMode;
  onSetResolution: (item: TransferPreflightItem, res: TransferResolution) => void;
  onClose: () => void;
  formatMtime: (mtime: number | null) => string;
}

export function TransferDiffModal({
  item,
  loading,
  error,
  original,
  changed,
  metaNotice,
  resolution,
  mode,
  onSetResolution,
  onClose,
  formatMtime,
}: TransferDiffModalProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);

  useEffect(() => {
    const node = dialogRef.current;
    const previous =
      document.activeElement instanceof HTMLElement ? document.activeElement : null;
    node?.showModal();
    return () => {
      node?.close();
      if (previous?.isConnected) previous.focus();
    };
  }, []);

  return (
    <dialog
      ref={dialogRef}
      className="mc-dialog-surface file-transfer-diff-dialog-surface m-auto p-0 text-[#e8ece1] backdrop:bg-black/80 backdrop:backdrop-blur-xs"
      aria-labelledby="transfer-diff-dialog-title"
      aria-describedby="transfer-diff-dialog-path"
      onCancel={(event) => {
        event.preventDefault();
        event.stopPropagation();
        onClose();
      }}
    >
      <div className="file-transfer-diff-dialog-inner flex flex-col h-full min-h-0 overflow-hidden">
        <header className="mc-dialog-header">
          <h2
            id="transfer-diff-dialog-title"
            className="mc-dialog-title flex items-center gap-2"
          >
            <FileDiff size={14} className="text-[#89e589] shrink-0" />
            <span className="truncate">文本差异对比</span>
          </h2>
          <button
            type="button"
            aria-label={`关闭文本差异对比 · ${item.destination}`}
            onClick={onClose}
            className="ui-btn ui-btn-icon shrink-0"
          >
            <X size={16} />
          </button>
        </header>

        {/* 单个滚动正文：确切高度（≤视口），消除多层滚动与零高度空白 */}
        <div className="mc-dialog-body file-transfer-diff-dialog-body mc-scrollbar">
          <p id="transfer-diff-dialog-path" className="shrink-0 break-all font-mono-code text-xs text-[#8e9988]">{item.destination}</p>
          {loading ? (
            <div
              className="file-transfer-diff-state file-transfer-banner is-info font-mono-code p-8 text-center"
              role="status"
            >
              <span className="flex items-center justify-center gap-2 text-[#e2ebdc]">
                <Loader2 size={16} className="animate-spin text-[#8fdf76]" />
                <span className="text-[13px]">正在加载源与目标文本内容…</span>
              </span>
            </div>
          ) : error ? (
            <div
              className="file-transfer-diff-state file-transfer-banner is-error font-mono-code p-4"
              role="alert"
            >
              <span className="flex items-start gap-2.5">
                <AlertTriangle size={16} className="shrink-0 mt-0.5 text-[#ff6b6b]" />
                <span className="text-[12px] text-[#ffb4a4]">{error}</span>
              </span>
            </div>
          ) : (
            <GitDiffViewer
              original={original ?? ''}
              changed={changed ?? ''}
              originalTitle={`目标现有 (${formatMtime(item.target?.mtime ?? null)})`}
              changedTitle={`传入新项 (${formatMtime(item.source.mtime)})`}
            />
          )}
        </div>

        <footer className="mc-dialog-footer">
          <div className="file-transfer-diff-footer">
            <div className="font-mono-code text-[11px] text-[#8a9981]">
              {metaNotice}
            </div>
            <div className="ml-auto flex flex-wrap justify-end items-center gap-2 font-mono-code">
              {item.status === 'conflict' && (
                <>
                  <button
                    type="button"
                    className={`ui-btn mc-btn ${
                      resolution === 'overwrite' ? 'mc-btn-green' : 'mc-btn-gray'
                    }`}
                    onClick={() => onSetResolution(item, 'overwrite')}
                  >
                    设为覆盖
                  </button>
                  <button
                    type="button"
                    className={`ui-btn mc-btn ${
                      resolution === 'skip' ? 'mc-btn-green' : 'mc-btn-gray'
                    }`}
                    onClick={() => onSetResolution(item, 'skip')}
                  >
                    {mode === 'move' ? '设为取消剪切' : '设为取消复制'}
                  </button>
                </>
              )}
              <button
                type="button"
                className="ui-btn"
                onClick={onClose}
              >
                关闭对比
              </button>
            </div>
          </div>
        </footer>
      </div>
    </dialog>
  );
}
