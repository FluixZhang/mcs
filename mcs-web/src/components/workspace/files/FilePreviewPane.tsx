import { ArrowLeft, Download, RefreshCw, Search } from 'lucide-react';
import { reasonLabel, type FileEntry, type TextDocument, type ViewerMode } from './api';
import { formatMtime } from './FileVisuals';
import { readOnlyEntry } from './FileTree';
import { ImagePreview } from './ImagePreview';
import { NbtPreview } from './NbtPreview';
import { OpenWith } from './OpenWith';
import { TextEditor, mixedNewlines } from './TextEditor';
import { isDirectory, sizeLabel, type LeaveGuard } from './fileManagerTypes';

type FilePreviewPaneProps = {
  base: string;
  mobileHidden: boolean;
  activeEntry: FileEntry | null;
  viewerEntry: FileEntry | null;
  selected: FileEntry | null;
  openTarget: string;
  viewerMode: ViewerMode;
  viewerSequence: number;
  previewReason: string;
  document: TextDocument | null;
  value: string;
  editing: boolean;
  reading: boolean;
  line: number;
  dirty: boolean;
  canEdit: boolean;
  writable: boolean;
  busy: boolean;
  effectiveBusy: boolean;
  conflict: boolean;
  serverState?: string;
  recoveryNeeded?: boolean;
  editorSearchOpen: boolean;
  imageFit: boolean;
  imageDimensions: string;
  nbtResumeSlot?: number;
  onMobileBack: () => void;
  onSelectMode: (mode: ViewerMode) => void;
  onResetDefault: () => void;
  onStartEdit: () => void;
  onCompare: () => void;
  onDiscardEdit: () => void;
  onSave: () => void;
  onToggleImageFit: () => void;
  onImageDimensions: (dimensions: string) => void;
  onPreviewFailure: (reason: string) => void;
  onRegisterNbtGuard: (guard: LeaveGuard | null) => void;
  onNbtSaved: () => void;
  onNbtReload: (slot?: number) => void;
  onVerifyServer: () => void;
  onValueChange: (value: string) => void;
  onToggleEditorSearch: () => void;
  onOpenEditorSearch: () => void;
  onCloseEditorSearch: () => void;
  onDownload: () => void;
  onReload: () => void;
  onRetryOpen: (path: string) => void;
  onDismiss: () => void;
};

export function FilePreviewPane({
  base,
  mobileHidden,
  activeEntry,
  viewerEntry,
  selected,
  openTarget,
  viewerMode,
  viewerSequence,
  previewReason,
  document,
  value,
  editing,
  reading,
  line,
  dirty,
  canEdit,
  writable,
  busy,
  effectiveBusy,
  conflict,
  serverState,
  recoveryNeeded,
  editorSearchOpen,
  imageFit,
  imageDimensions,
  nbtResumeSlot,
  onMobileBack,
  onSelectMode,
  onResetDefault,
  onStartEdit,
  onCompare,
  onDiscardEdit,
  onSave,
  onToggleImageFit,
  onImageDimensions,
  onPreviewFailure,
  onRegisterNbtGuard,
  onNbtSaved,
  onNbtReload,
  onVerifyServer,
  onValueChange,
  onToggleEditorSearch,
  onOpenEditorSearch,
  onCloseEditorSearch,
  onDownload,
  onReload,
  onRetryOpen,
  onDismiss,
}: FilePreviewPaneProps) {
  return (
    <section className={`file-preview ${mobileHidden ? 'mobile-hidden' : ''}`} aria-label="文件预览和编辑">
      <div className="file-toolbar file-preview-heading">
        <div className="file-preview-title">
          <button
            type="button"
            className="file-button mc-btn mc-btn-gray file-mobile-back"
            onClick={onMobileBack}
            aria-label="返回文件列表"
          >
            <ArrowLeft size={13} />列表
          </button>
          {activeEntry && (readOnlyEntry(activeEntry) || !writable) && <span className="file-tree-ro-tag">只读</span>}
          {activeEntry && dirty && <span className="file-warning-badge font-pixel">● 已修改</span>}
          <strong className="file-preview-path font-mono-code">
            {activeEntry?.path || openTarget || '文件预览'}
          </strong>
          {activeEntry?.readonly_reason && <span className="file-readonly-reason">{activeEntry.readonly_reason}</span>}
          {viewerMode === 'text' && document && !previewReason && !canEdit && !activeEntry?.readonly_reason && (
            <span className="file-readonly-reason">
              {mixedNewlines(document)
                ? '混合换行，仅可查看'
                : document.truncated
                  ? '内容截断，仅可查看'
                  : !writable
                    ? '实例运行中，仅可查看'
                    : reasonLabel(document.reason)}
            </span>
          )}
        </div>
        {(activeEntry || openTarget) && (
          <div className="file-preview-actions">
            {viewerEntry && (
              <OpenWith
                entry={viewerEntry}
                currentMode={viewerMode}
                disabled={busy || reading}
                onSelectMode={onSelectMode}
                onResetDefault={onResetDefault}
              />
            )}
            {viewerMode === 'text' && document && !previewReason && (
              <>
                {canEdit && !editing && (
                  <button
                    type="button"
                    className="file-button mc-btn mc-btn-green"
                    disabled={busy}
                    onClick={onStartEdit}
                  >
                    编辑
                  </button>
                )}
                {editing && (
                  <>
                    <button
                      type="button"
                      className="file-button mc-btn mc-btn-gray"
                      disabled={!dirty || busy}
                      title={busy ? '正在处理中' : !dirty ? '文件未修改' : '比较当前改动'}
                      onClick={onCompare}
                    >
                      比较改动
                    </button>
                    <button
                      type="button"
                      className="file-button mc-btn mc-btn-gray"
                      disabled={busy}
                      title={busy ? '正在处理中' : '退出编辑模式'}
                      onClick={onDiscardEdit}
                    >
                      放弃编辑
                    </button>
                    <button
                      type="button"
                      className="file-button mc-btn mc-btn-green"
                      disabled={!dirty || !canEdit || busy || conflict}
                      title={
                        busy
                          ? '正在保存中'
                          : conflict
                            ? '存在版本冲突，请先核对服务器内容'
                            : !canEdit
                              ? '当前文件不可保存'
                              : !dirty
                                ? '文件未修改'
                                : '保存文件修改'
                      }
                      onClick={onSave}
                    >
                      {busy ? '处理中…' : '保存'}
                    </button>
                  </>
                )}
              </>
            )}
            {viewerMode === 'image' && viewerEntry && !previewReason && (
              <button
                type="button"
                className="file-button mc-btn mc-btn-gray"
                disabled={busy || reading}
                onClick={onToggleImageFit}
              >
                {imageFit ? '原始尺寸' : '适应窗口'}
              </button>
            )}
            {activeEntry?.capabilities.download && (
              <button type="button" className="file-button mc-btn mc-btn-gray" disabled={busy} onClick={onDownload}>
                <Download size={12} />下载
              </button>
            )}
            {document && viewerMode === 'text' && (
              <button
                type="button"
                className="file-button mc-btn mc-btn-gray"
                aria-label="文件内查找"
                title="查找 (Ctrl/Cmd+F)"
                aria-expanded={editorSearchOpen}
                onClick={onToggleEditorSearch}
              >
                <Search size={12} />
              </button>
            )}
            <button
              type="button"
              className="file-button mc-btn mc-btn-gray"
              disabled={busy || reading}
              onClick={onReload}
              title="重新读取文件"
            >
              <RefreshCw size={12} />重新读取
            </button>
            <button
              type="button"
              className="file-button mc-btn mc-btn-gray"
              disabled={busy}
              onClick={onDismiss}
              aria-label="关闭文件"
              title="关闭预览"
            >
              ×
            </button>
          </div>
        )}
      </div>

      {reading ? (
        <p className="file-empty font-mono-code">读取文件中…</p>
      ) : viewerMode === 'image' && viewerEntry && !previewReason ? (
        <>
          <ImagePreview
            key={`${base}:${viewerEntry.path}:${viewerSequence}`}
            base={base}
            path={viewerEntry.path}
            revision={viewerEntry.revision}
            fit={imageFit}
            onDimensions={onImageDimensions}
            onFailure={onPreviewFailure}
          />
          <div className="file-editor-status font-mono-code">
            <span>图片预览 · {imageDimensions || '正在读取图片…'}</span>
            <span>{sizeLabel(viewerEntry.size)}</span>
          </div>
        </>
      ) : viewerMode === 'nbt' && viewerEntry && !previewReason ? (
        <NbtPreview
          key={`${base}:${viewerEntry.path}:${viewerSequence}`}
          base={base}
          path={viewerEntry.path}
          revision={viewerEntry.revision}
          onGuard={onRegisterNbtGuard}
          editBase={
            serverState === 'STOPPED' &&
            !recoveryNeeded &&
            !effectiveBusy &&
            !viewerEntry.readonly_reason &&
            viewerEntry.path.split('/')[0] !== 'world'
              ? base
              : undefined
          }
          onSaved={onNbtSaved}
          initialSlot={nbtResumeSlot}
          onReload={onNbtReload}
          onFailure={onPreviewFailure}
        />
      ) : viewerMode === 'text' && document && !previewReason ? (
        <>
          {conflict && (
            <div className="file-conflict-panel">
              <p className="file-warning font-mono-code">
                版本冲突或提交结果待核对：编辑内容已保留。请复制需要保留的内容，或比较改动后重新读取；不提供强制覆盖。
              </p>
              <div>
                <button
                  type="button"
                  className="file-button mc-btn mc-btn-gray"
                  disabled={busy}
                  onClick={onVerifyServer}
                >
                  核对服务器内容
                </button>
              </div>
            </div>
          )}

          <TextEditor
            key={document.path}
            value={value}
            onChange={onValueChange}
            editable={editing && canEdit && !busy}
            line={line}
            onSave={onSave}
            searchOpen={editorSearchOpen}
            onOpenSearch={onOpenEditorSearch}
            onCloseSearch={onCloseEditorSearch}
            info={`${sizeLabel(viewerEntry?.size || selected?.size)} · ${document.encoding} · ${document.bom ? 'BOM' : '无 BOM'} · ${document.newline.toUpperCase()}`}
          />
        </>
      ) : activeEntry ? (
        <div className="file-info mc-scrollbar">
          <h3>文件基本信息</h3>
          <dl>
            <dt>名称</dt><dd>{activeEntry.name}</dd>
            <dt>路径</dt><dd>{activeEntry.path}</dd>
            <dt>类型</dt><dd>{isDirectory(activeEntry) ? '目录' : activeEntry.kind === 'restricted' ? '受保护项目' : '文件'}</dd>
            <dt>大小</dt><dd>{activeEntry.kind === 'restricted' ? '—' : sizeLabel(activeEntry.size)}</dd>
            <dt>修改时间</dt><dd>{formatMtime(activeEntry.mtime)}</dd>
            <dt>访问</dt><dd>{(readOnlyEntry(activeEntry) || !writable) ? '只读' : '按当前文件权限操作'}</dd>
          </dl>
          <p>
            {previewReason ||
              (activeEntry.reason
                ? reasonLabel(activeEntry.reason)
                : viewerMode === 'info'
                  ? '当前以文件信息模式查看。可在上方选择其他打开方式。'
                  : '此文件不提供文本预览。')}
          </p>
        </div>
      ) : openTarget && previewReason ? (
        <div className="file-info mc-scrollbar">
          <h3>读取文件失败</h3>
          <dl>
            <dt>路径</dt><dd>{openTarget}</dd>
          </dl>
          <p className="file-error font-mono-code mt-4">{previewReason}</p>
          <div className="file-toolbar mt-4">
            <button
              type="button"
              className="file-button mc-btn mc-btn-green"
              onClick={() => onRetryOpen(openTarget)}
            >
              <RefreshCw size={12} />重试
            </button>
            <button
              type="button"
              className="file-button mc-btn mc-btn-gray"
              onClick={onDismiss}
            >
              关闭
            </button>
          </div>
        </div>
      ) : (
        <p className="file-empty font-mono-code">从左侧选择文件查看。</p>
      )}
    </section>
  );
}
