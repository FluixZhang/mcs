import { File, Folder } from 'lucide-react';

export function formatMtime(mtime?: number): string {
  if (!mtime || !Number.isFinite(mtime)) return '—';
  const d = new Date(mtime * 1000);
  const pad = (n: number) => n < 10 ? `0${n}` : String(n);
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export function SearchHitRow({ path, kind = 'file', line, snippet, isSelected, disabled, onClick }: {
  path: string; kind?: 'file' | 'directory'; line?: number; snippet?: string; isSelected: boolean; disabled?: boolean; onClick: () => void;
}) {
  const directory = kind === 'directory';
  const title = directory
    ? `目录：${path}（点击定位到文件浏览）`
    : `文件：${path}${typeof line === 'number' ? ` (第 ${line} 行)` : ''}`;
  return (
    <button
      type="button"
      className={`file-entry search-hit-entry ${directory ? 'is-directory' : 'is-file'} ${isSelected ? 'selected' : ''}`}
      disabled={disabled}
      onClick={onClick}
      title={title}
      aria-label={title}
    >
      <div className="file-entry-primary">
        {directory
          ? <Folder size={14} className="file-entry-icon file-tree-folder" aria-hidden="true" />
          : <File size={14} className="file-entry-icon search-hit-icon" aria-hidden="true" />}
        <span className={`file-type-badge font-pixel ${directory ? 'badge-directory' : 'badge-search-hit'}`}>
          {directory ? '目录' : '文件'}
        </span>
        <span className="file-entry-name font-mono-code">{path}</span>
        {!directory && typeof line === 'number' && <span className="search-hit-line font-mono-code">:{line}</span>}
        {directory && <span className="file-entry-arrow" aria-hidden="true">›</span>}
      </div>
      {!directory && snippet && (
        <div className="file-entry-meta">
          <span className="search-hit-snippet font-mono-code truncate">{snippet}</span>
        </div>
      )}
    </button>
  );
}
