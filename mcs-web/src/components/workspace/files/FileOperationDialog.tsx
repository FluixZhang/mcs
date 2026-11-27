import { useEffect, useRef, useState } from 'react';
import { AlertCircle, AlertTriangle, File, Folder, Upload } from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import {
  filesRequest,
  failureMessage,
  joinPath,
  parentPath,
  type Directory,
} from './api';
import {
  isDirectory,
  sizeLabel,
  type FileOperation,
  type OperationOutcomeState,
} from './fileManagerTypes';

type FileOperationDialogProps = {
  base: string;
  operation: FileOperation;
  input: string;
  upload: File | null;
  progress: number;
  busy: boolean;
  writable: boolean;
  operationAllowed: boolean;
  operationError: string;
  operationConflict: boolean;
  operationOutcome: OperationOutcomeState | null;
  onInputChange: (value: string) => void;
  onUploadChange: (file: File | null) => void;
  onRefresh: () => void;
  onSubmit: () => void;
  onClose: () => void;
};

const OPERATION_TITLES: Record<FileOperation['kind'], string> = {
  file: '新建文件',
  directory: '新建目录',
  upload: '上传文件',
  delete: '删除确认',
  rename: '重命名',
  move: '移动文件 / 空目录',
};

export function FileOperationDialog({
  base,
  operation,
  input,
  upload,
  progress,
  busy,
  writable,
  operationAllowed,
  operationError,
  operationConflict,
  operationOutcome,
  onInputChange,
  onUploadChange,
  onRefresh,
  onSubmit,
  onClose,
}: FileOperationDialogProps) {
  const renameInput = useRef<HTMLInputElement>(null);
  const [picker, setPicker] = useState(false);
  const [pickerPath, setPickerPath] = useState('');
  const [pickerDirectory, setPickerDirectory] = useState<Directory | null>(null);
  const [pickerError, setPickerError] = useState('');
  const [pickerPage, setPickerPage] = useState(0);
  const pickerSequence = useRef(0);

  useEffect(() => {
    const field = renameInput.current;
    if (operation.kind !== 'rename' || !field) return;
    const dot = field.value.lastIndexOf('.');
    field.focus();
    field.setSelectionRange(0, operation.entry?.kind === 'file' && dot > 0 ? dot : field.value.length);
  }, [operation]);

  useEffect(() => setPickerPage(0), [pickerPath, pickerDirectory]);

  useEffect(() => {
    if (!picker) return;
    const controller = new AbortController();
    const sequence = ++pickerSequence.current;
    setPickerDirectory(null);
    setPickerError('');
    filesRequest<Directory>(base, `?${new URLSearchParams({ path: pickerPath })}`, 'GET', undefined, controller.signal)
      .then(result => {
        if (!controller.signal.aborted && sequence === pickerSequence.current) setPickerDirectory(result);
      })
      .catch(error => {
        if (!controller.signal.aborted && sequence === pickerSequence.current) setPickerError(failureMessage(error));
      });
    return () => controller.abort();
  }, [base, picker, pickerPath]);

  const pickerEntries = pickerDirectory?.entries.filter(entry => isDirectory(entry) && entry.capabilities.browse) || [];
  const lastPickerPage = Math.max(0, Math.ceil(pickerEntries.length / 100) - 1);
  const visiblePickerPage = Math.min(pickerPage, lastPickerPage);

  const handleClose = () => {
    setPicker(false);
    onClose();
  };

  return (
    <>
      <WorkspaceDialog
        title={OPERATION_TITLES[operation.kind]}
        compact={operation.kind !== 'move'}
        danger={operation.kind === 'delete'}
        onClose={handleClose}
        footer={
          <>
            {operationConflict && (
              <button
                type="button"
                className="ui-btn mc-btn mc-btn-gray"
                disabled={busy}
                onClick={onRefresh}
              >
                {operationOutcome ? '刷新并核对提交结果' : '刷新版本并重新核对'}
              </button>
            )}

            <button
              type="button"
              className="ui-btn mc-btn mc-btn-gray"
              disabled={busy}
              onClick={handleClose}
            >
              取消
            </button>
            <button
              type="button"
              className={`ui-btn ${operation.kind === 'delete' ? 'mc-btn mc-btn-red' : 'mc-btn mc-btn-green'}`}
              disabled={busy || !operationAllowed || operationConflict || !!operationOutcome}
              title={
                busy
                  ? '正在提交操作'
                  : operationOutcome
                    ? '提交结果待核对，请先刷新核对'
                    : operationConflict
                      ? '版本已变化，请先刷新核对'
                      : !writable
                        ? '请先停止实例后再执行文件修改'
                        : !operationAllowed
                          ? (operation.kind === 'upload'
                              ? '请选择一个不超过 64 MiB 的文件'
                              : operation.kind === 'rename' || operation.kind === 'move'
                                ? '请输入与原路径不同的有效目标'
                                : '请输入有效名称')
                          : undefined
              }
              onClick={onSubmit}
            >
              {busy
                ? '处理中，请勿关闭…'
                : operationOutcome
                  ? '提交结果待核对'
                  : operationError
                    ? '核对后重试'
                    : operation.kind === 'delete'
                      ? '永久删除'
                      : operation.kind === 'rename'
                        ? '重命名'
                        : operation.kind === 'upload'
                          ? '上传'
                          : operation.kind === 'move'
                            ? '移动'
                            : '创建'}
            </button>
          </>
        }
      >
        <div className={operation.kind === 'rename' ? 'file-modal file-rename-form' : 'instance-files file-modal'}>
          {operation.kind === 'rename' ? (
            <div className="file-modal-field">
              <label className="file-modal-label" htmlFor="rename-input">新名称</label>
              <input
                id="rename-input"
                ref={renameInput}
                disabled={busy}
                value={input}
                className="file-modal-input"
                autoComplete="off"
                spellCheck={false}
                onChange={event => onInputChange(event.target.value)}
                onKeyDown={event => {
                  if (event.nativeEvent.isComposing || event.key === 'Process' || event.keyCode === 229) return;
                  if (event.key === 'Enter' && !busy && operationAllowed) {
                    event.preventDefault();
                    onSubmit();
                  }
                }}
              />
            </div>
          ) : operation.kind === 'file' || operation.kind === 'directory' ? (
            <div className="file-modal-create-section">
              <div className="file-modal-card mb-2">
                <div className="file-modal-meta">
                  <span className="text-[#8fa085]">所在目录：</span>
                  <span className="file-modal-meta-value font-mono-code text-[#bed0ac] break-all">
                    {operation.parent.path ? operation.parent.path : '实例根目录 (/)'}
                  </span>
                </div>
              </div>
              <div className="file-modal-field">
                <label className="file-modal-label" htmlFor="create-input">
                  {operation.kind === 'directory' ? '目录名称' : '文件名称'}
                </label>
                <input
                  id="create-input"
                  autoFocus
                  disabled={busy}
                  value={input}
                  className="file-modal-input font-mono-code"
                  aria-label="名称或目标路径"
                  placeholder={operation.kind === 'directory' ? '新建文件夹名称' : 'example.txt'}
                  onChange={event => onInputChange(event.target.value)}
                  onKeyDown={event => {
                    if (event.nativeEvent.isComposing || event.key === 'Process' || event.keyCode === 229) return;
                    if (event.key === 'Enter' && !busy && operationAllowed) {
                      event.preventDefault();
                      onSubmit();
                    }
                  }}
                />
              </div>
            </div>
          ) : operation.kind === 'upload' ? (
            <div className="file-modal-upload-section">
              <div className="file-modal-card mb-2">
                <div className="file-modal-meta">
                  <span className="text-[#8fa085]">上传目标目录：</span>
                  <span className="file-modal-meta-value font-mono-code text-[#bed0ac] break-all">
                    {operation.parent.path ? operation.parent.path : '实例根目录 (/)'}
                  </span>
                </div>
              </div>

              <label className={`file-upload-dropzone ${upload ? 'has-file' : ''} ${busy ? 'is-busy' : ''}`}>
                <input
                  type="file"
                  aria-label="选择上传文件"
                  disabled={busy}
                  className="file-hidden-input visually-hidden"
                  onChange={event => onUploadChange(event.target.files?.[0] || null)}
                />
                {!upload ? (
                  <div className="file-upload-prompt">
                    <Upload size={22} className="text-[#7da86b] mx-auto mb-1.5" />
                    <p className="text-xs text-[#dce8d3] font-medium">选择本地文件</p>
                    <p className="text-[11px] text-[#8fa085] mt-1">单文件最大 64 MiB</p>
                  </div>
                ) : (
                  <div className="file-upload-file-info">
                    <div className="flex items-center gap-2 min-w-0">
                      <File size={16} className="text-[#7da86b] shrink-0" />
                      <div className="min-w-0 text-left">
                        <p className="font-mono-code text-xs text-[#e5eedf] font-semibold truncate">
                          {upload.name}
                        </p>
                        <p className="text-[11px] text-[#8fa085]">
                          {sizeLabel(upload.size)}
                          {upload.size > 64 * 1024 * 1024 && (
                            <span className="text-[#ff8080] ml-2 font-bold">超出 64 MiB 限制</span>
                          )}
                        </p>
                      </div>
                    </div>
                    <span className="text-[11px] text-[#7da86b] hover:underline shrink-0">重新选择</span>
                  </div>
                )}
              </label>

              {busy && (
                <div className="file-upload-progress mt-3">
                  <div className="flex items-center justify-between text-xs font-mono-code mb-1">
                    <span className="text-[#dce8d3]">
                      {progress === 100 ? '正在服务端校验与提交，请勿关闭…' : '正在上传中…'}
                    </span>
                    <span className="text-[#7da86b] font-bold">{progress}%</span>
                  </div>
                  <div
                    className="mc-progress-bar w-full"
                    role="progressbar"
                    aria-label="文件上传进度"
                    aria-valuemin={0}
                    aria-valuemax={100}
                    aria-valuenow={progress}
                  >
                    <div className="mc-progress-fill-running" style={{ width: `${progress}%` }} />
                  </div>
                </div>
              )}
            </div>
          ) : operation.kind === 'move' ? (
            <div className="file-modal-move-section">
              <div className="file-modal-card mb-2">
                <div className="file-modal-meta">
                  <span className="text-[#8fa085]">当前源路径：</span>
                  <span className="file-modal-meta-value font-mono-code text-[#bed0ac] break-all">
                    {operation.entry?.path}
                  </span>
                </div>
              </div>

              <div className="file-modal-field">
                <label className="file-modal-label" htmlFor="move-target-input">
                  目标相对路径（相对于实例根目录）
                </label>
                <div className="flex gap-2">
                  <input
                    id="move-target-input"
                    autoFocus
                    disabled={busy}
                    value={input}
                    className="file-modal-input flex-1 font-mono-code"
                    aria-label="名称或目标路径"
                    placeholder="config/example.txt"
                    onChange={event => onInputChange(event.target.value)}
                    onKeyDown={event => {
                      if (event.nativeEvent.isComposing || event.key === 'Process' || event.keyCode === 229) return;
                      if (event.key === 'Enter' && !busy && operationAllowed) {
                        event.preventDefault();
                        onSubmit();
                      }
                    }}
                  />
                  <button
                    type="button"
                    className="file-button mc-btn mc-btn-gray shrink-0 !text-xs !px-3"
                    disabled={busy}
                    onClick={() => {
                      setPickerPath(parentPath(input));
                      setPicker(true);
                    }}
                  >
                    浏览目录
                  </button>
                </div>
              </div>

              <div className="file-modal-hint-box text-xs text-[#8fa085] leading-relaxed">
                目标路径必须不存在；仅支持文件和空目录，不覆盖或合并目录。移动非空目录内容请使用剪切和粘贴。
              </div>
            </div>
          ) : (
            <div className="file-modal-delete-section">
              <div className="file-modal-alert-card is-danger">
                <AlertTriangle size={18} className="text-[#f08570] shrink-0 mt-0.5" />
                <div className="file-modal-alert-content">
                  <p className="font-semibold text-[#ffc5b8]">
                    确定要永久删除此{operation.entry?.kind === 'directory' ? '目录' : '文件'}吗？
                  </p>
                  <p className="text-xs text-[#d19c90] mt-1 leading-relaxed">
                    此操作不可恢复。{operation.entry?.kind === 'directory' ? '此目录下的所有文件和子目录也将被永久删除。' : ''}
                  </p>
                </div>
              </div>
              <div className="file-modal-card mt-2">
                <div className="file-modal-meta">
                  <span className="text-[#8fa085]">目标条目：</span>
                  <span className="file-modal-meta-value font-mono-code text-[#e5eedf] font-semibold break-all">
                    {operation.entry?.name}
                  </span>
                </div>
                <div className="file-modal-meta mt-1">
                  <span className="text-[#8fa085]">完整路径：</span>
                  <span className="file-modal-meta-value font-mono-code text-[#bed0ac] text-[11px] break-all">
                    {operation.entry?.path}
                  </span>
                </div>
              </div>
            </div>
          )}

          {operationError && (
            <div className="file-modal-alert-card is-danger" role="alert">
              <AlertCircle size={16} className="text-[#f08570] shrink-0 mt-0.5" />
              <div className="file-modal-alert-content">
                <p className="file-error-text text-xs leading-relaxed">{operationError}</p>
              </div>
            </div>
          )}
        </div>
      </WorkspaceDialog>

      {picker && (
        <WorkspaceDialog
          title="选择目标目录"
          onClose={() => setPicker(false)}
          footer={
            <>
              <button type="button" className="ui-btn mc-btn mc-btn-gray" onClick={() => setPicker(false)}>
                取消
              </button>
              <button
                type="button"
                className="ui-btn mc-btn mc-btn-green"
                disabled={!pickerDirectory?.capabilities.create}
                onClick={() => {
                  onInputChange(joinPath(pickerPath, operation.entry!.name));
                  setPicker(false);
                }}
              >
                使用此目录
              </button>
            </>
          }
        >
          <div className="instance-files file-modal">
            <div className="file-modal-card">
              <div className="file-modal-meta">
                <span className="text-[#8fa085]">当前浏览位置：</span>
                <span className="file-modal-meta-value font-mono-code text-[#bed0ac] break-all">
                  {pickerPath ? `实例 / ${pickerPath}` : '实例根目录 (/)'}
                </span>
              </div>
            </div>
            <div className="file-toolbar">
              <button
                type="button"
                className="file-button mc-btn mc-btn-gray"
                onClick={() => setPickerPath('')}
              >
                根目录
              </button>
              <button
                type="button"
                className="file-button mc-btn mc-btn-gray"
                disabled={!pickerPath}
                onClick={() => setPickerPath(parentPath(pickerPath))}
              >
                上级
              </button>
            </div>

            {pickerError && (
              <div className="file-modal-alert-card is-danger" role="alert">
                <AlertCircle size={16} className="text-[#f08570] shrink-0 mt-0.5" />
                <div className="file-modal-alert-content">
                  <p className="file-error-text text-xs leading-relaxed">{pickerError}</p>
                </div>
              </div>
            )}
            {!pickerDirectory && !pickerError && <p>读取中…</p>}

            <div className="file-picker-list mc-scrollbar">
              {pickerEntries
                .slice(visiblePickerPage * 100, (visiblePickerPage + 1) * 100)
                .map(entry => (
                  <button
                    type="button"
                    className="file-entry"
                    key={entry.path}
                    onClick={() => setPickerPath(entry.path)}
                  >
                    <div className="file-entry-primary">
                      <Folder size={14} className="file-entry-icon text-[#e5c158]" />
                      <span className="file-entry-name font-mono-code truncate">{entry.name}</span>
                      <span className="file-entry-arrow" aria-hidden="true">›</span>
                    </div>
                  </button>
                ))}
            </div>

            {pickerEntries.length > 0 && (
              <div className="file-pagination file-toolbar">
                <span className="file-pagination-info font-mono-code">
                  已加载 {pickerEntries.length} 个可浏览目录 · 第 {visiblePickerPage + 1}/{lastPickerPage + 1} 页
                </span>
                <div className="file-pagination-actions">
                  <button
                    type="button"
                    className="file-button mc-btn mc-btn-gray"
                    disabled={visiblePickerPage === 0}
                    onClick={() => setPickerPage(visiblePickerPage - 1)}
                  >
                    上一页
                  </button>
                  <button
                    type="button"
                    className="file-button mc-btn mc-btn-gray"
                    disabled={visiblePickerPage === lastPickerPage}
                    onClick={() => setPickerPage(visiblePickerPage + 1)}
                  >
                    下一页
                  </button>
                </div>
              </div>
            )}

            {pickerDirectory?.incomplete && <p className="file-warning">目录列表不完整</p>}
            {pickerDirectory && !pickerDirectory.capabilities.create && (
              <p className="file-hint">此目录不可写；可继续进入允许的子目录。</p>
            )}
          </div>
        </WorkspaceDialog>
      )}
    </>
  );
}
