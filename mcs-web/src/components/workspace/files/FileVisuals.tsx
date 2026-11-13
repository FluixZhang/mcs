import { Search } from 'lucide-react';

export function formatMtime(mtime?: number): string {
  if (!mtime || !Number.isFinite(mtime)) return '—';
  const d = new Date(mtime * 1000);
  const pad = (n: number) => n < 10 ? `0${n}` : String(n);
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export function SearchHitRow({ path, line, snippet, isSelected, disabled, onClick }: {
  path: string; line?: number; snippet?: string; isSelected: boolean; disabled?: boolean; onClick: () => void;
}) {
  return <button type="button" className={`file-entry search-hit-entry ${isSelected ? 'selected' : ''}`}
    disabled={disabled} onClick={onClick} title={`${path}${line ? ` (第 ${line} 行)` : ''}`}>
    <div className="file-entry-primary">
      <Search size={14} className="file-entry-icon search-hit-icon" />
      <span className="file-entry-name font-mono-code">{path}</span>
      {line && <span className="font-mono-code">:{line}</span>}
    </div>
    {snippet && <div className="file-entry-meta"><span className="search-hit-snippet font-mono-code truncate">{snippet}</span></div>}
  </button>;
}
