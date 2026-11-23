import { validPath, parentPath, type FileEntry, type Directory } from '../files/api';
import { useState } from 'react';
import { ChevronDown, ChevronRight, File, Folder } from 'lucide-react';
import { useWorldRead } from './worldApi';

type TreeSelection = { selected?: string; onSelect: (file: FileEntry) => void };
function Branch({
  base,
  path,
  depth,
  selected,
  onSelect,
}: { base: string; path: string; depth: number } & TreeSelection) {
  const { data, error, retry } = useWorldRead<Directory>(`${base}?${new URLSearchParams({ path })}`);
  const [opened, setOpened] = useState<string[]>([]),
    [limit, setLimit] = useState(100);
  if (error)
    return (
      <li role="alert">
        {error} <button onClick={retry}>重试</button>
      </li>
    );
  if (!data) return <li className="file-tree-status" role="status">读取中…</li>;
  return (
    <>
      {data.entries
        .slice(0, limit)
        .filter((e) => validPath(e.path) && parentPath(e.path) === path)
        .map((e) => {
          const folder = e.kind === 'directory' && e.capabilities?.browse === true,
            open = opened.includes(e.path);
          const style = { paddingLeft: Math.min(depth, 16) * 10 };
          return (
            <li key={e.path}>
              {folder ? (
                <button
                  className="file-tree-row"
                  style={style}
                  aria-expanded={open}
                  onClick={() =>
                    setOpened((prev) => (open ? prev.filter((p) => p !== e.path) : [...prev, e.path]))
                  }
                >
                  {open ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
                  <Folder className="file-tree-folder" size={14} />
                  <span className="file-tree-name">{e.name}</span>
                </button>
              ) : e.kind === 'file' ? (
                <button
                  type="button"
                  className={`file-tree-row ${selected === e.path ? 'is-selected' : ''}`}
                  style={style}
                  title={e.path}
                  aria-pressed={selected === e.path}
                  onClick={() => onSelect(e)}
                >
                  <span className="file-tree-chevron" />
                  <File size={14} />
                  <span className="file-tree-name">{e.name}</span>
                </button>
              ) : (
                <div className="file-tree-row" style={style} title={e.path}>
                  <span className="file-tree-chevron" />
                  <File size={14} />
                  <span className="file-tree-name">{e.name}</span>
                </div>
              )}
              {folder && open && (
                <ul>
                  <Branch
                    base={base}
                    path={e.path}
                    depth={depth + 1}
                    selected={selected}
                    onSelect={onSelect}
                  />
                </ul>
              )}
            </li>
          );
        })}
      {!data.entries.length && <li className="file-tree-status">空目录</li>}
      {data.entries.length > limit && (
        <li>
          <button className="file-tree-more" onClick={() => setLimit((n) => n + 100)}>
            显示更多
          </button>
        </li>
      )}
      {data.incomplete && <li className="file-tree-status">目录未完全列出</li>}
    </>
  );
}
export function WorldTree({
  base,
  root,
  selected,
  onSelect,
}: { base: string; root: string } & TreeSelection) {
  return (
    <aside className="world-tree mc-panel-sub" onContextMenu={event => event.preventDefault()}>
      <h3 className="file-tree-root-bar">
        <Folder size={14} />
        {root}/
      </h3>
      <ul aria-label="世界文件" className="mc-scrollbar">
        <Branch base={base} path={root} depth={1} selected={selected} onSelect={onSelect} />
      </ul>
    </aside>
  );
}
