import React from 'react';
import type { FileEntry, ViewerMode } from './api';

export const VIEWER_LABELS: Record<ViewerMode, string> = {
  text: '文本编辑器',
  image: '图片预览',
  nbt: 'NBT 预览',
  info: '文件信息',
};

export interface OpenWithProps {
  entry: FileEntry;
  currentMode: ViewerMode;
  disabled?: boolean;
  onSelectMode: (mode: ViewerMode) => void;
  onResetDefault: () => void;
}

export const OpenWith: React.FC<OpenWithProps> = ({
  entry,
  currentMode,
  disabled = false,
  onSelectMode,
  onResetDefault,
}) => {
  const defaultMode: ViewerMode = entry.default_viewer || 'info';
  const isManual = currentMode !== defaultMode;

  const findViewer = (id: 'text' | 'image' | 'nbt') =>
    entry.viewers?.find(v => v.id === id);

  const textViewer = findViewer('text');
  const textAvailable = textViewer ? textViewer.available : !!entry.capabilities.read;
  const textReason = textViewer?.reason || '';

  const imageViewer = findViewer('image');
  const imageAvailable = imageViewer ? imageViewer.available : !!entry.capabilities.preview_image;
  const imageReason = imageViewer?.reason || '';

  const nbtViewer = findViewer('nbt');
  const nbtAvailable = nbtViewer ? nbtViewer.available : false;
  const nbtReason = nbtViewer?.reason || '';

  return (
    <div className="file-open-with" role="group" aria-label="文件打开方式">
      <label className="file-open-with-label">
        <span className="file-open-with-title">打开为:</span>
        <select
          className="file-viewer-select"
          value={currentMode}
          disabled={disabled}
          aria-label="选择打开方式"
          onChange={e => onSelectMode(e.target.value as ViewerMode)}
        >
          <option value="text" disabled={!textAvailable}>
            {`文本编辑器${!textAvailable ? ` (${textReason || '不可用'})` : ''}`}
          </option>
          <option value="image" disabled={!imageAvailable}>
            {`图片预览${!imageAvailable ? ` (${imageReason || '不可用'})` : ''}`}
          </option>
          <option value="nbt" disabled={!nbtAvailable}>
            {`NBT 预览${!nbtAvailable ? ` (${nbtReason || '不可用'})` : ''}`}
          </option>
          <option value="info">文件信息</option>
        </select>
      </label>
      {isManual && (
        <span className="file-manual-mode-wrap">
          <span className="file-manual-badge font-pixel" title="当前为手动选择的打开方式">
            手动模式
          </span>
          <button
            type="button"
            className="file-button mc-btn mc-btn-gray file-reset-default-btn"
            disabled={disabled}
            onClick={onResetDefault}
            title={`恢复默认打开方式（${VIEWER_LABELS[defaultMode]}）`}
          >
            恢复默认
          </button>
        </span>
      )}
    </div>
  );
};
