import { useMemo, useState } from 'react';
import { ChevronRight, File, Folder, FolderOpen } from 'lucide-react';
import type { Decision, PatchItem } from './patchApi';

const PAGE_SIZE = 60;
const byName = new Intl.Collator('zh-CN', {numeric: true});

type FolderRow = { name: string; path: string; count: number; unresolved: number };

type Props = {
  items: PatchItem[];
  choices: Map<string, Decision>;
  disabled: boolean;
  choose: (path: string, decision: Decision) => void;
};

export function PatchFiles({items, choices, disabled, choose}: Props) {
  const [directory, setDirectory] = useState('');
  const [page, setPage] = useState(0);
  const rows = useMemo(() => {
    const folders = new Map<string, FolderRow>();
    const files: {name: string; item: PatchItem}[] = [];
    const prefix = directory ? directory + '/' : '';
    for (const item of items) {
      if (!item.path.startsWith(prefix)) continue;
      const relative = item.path.slice(prefix.length);
      const slash = relative.indexOf('/');
      if (slash < 0) { files.push({name: relative, item}); continue; }
      const name = relative.slice(0, slash);
      const folder = folders.get(name) ?? {name, path: prefix + name, count: 0, unresolved: 0};
      folder.count++;
      if (item.conflict && !choices.has(item.path)) folder.unresolved++;
      folders.set(name, folder);
    }
    return [
      ...[...folders.values()].sort((a,b) => byName.compare(a.name,b.name)),
      ...files.sort((a,b) => Number(b.item.conflict) - Number(a.item.conflict) || byName.compare(a.name,b.name)),
    ];
  }, [directory, items, choices]);
  const crumbs = directory ? directory.split('/') : [];
  function enter(path: string) { setDirectory(path); setPage(0); }
  const pages = Math.max(1, Math.ceil(rows.length / PAGE_SIZE));
  return <div className="patch-files">
    <nav aria-label="Patch 目录" className="patch-crumbs"><FolderOpen size={15} aria-hidden="true"/>
      <button type="button" aria-current={directory ? undefined : 'location'} onClick={() => enter('')}>根目录</button>
      {crumbs.map((name, index) => <span key={index}><ChevronRight size={12} aria-hidden="true"/>
        <button type="button" aria-current={index === crumbs.length - 1 ? 'location' : undefined} onClick={() => enter(crumbs.slice(0,index+1).join('/'))}>{name}</button></span>)}
    </nav>
    <ul key={`${directory}:${page}`} aria-label="Patch 文件清单" className="patch-list mc-scrollbar">
      {rows.slice(page * PAGE_SIZE, (page + 1) * PAGE_SIZE).map(row => 'item' in row ? <li key={row.item.path} className="patch-file-row">
        <div className="patch-entry-name" title={row.item.path}><File size={15}/><span>{row.name}</span></div>
        <small>{(row.item.size/1024).toLocaleString(undefined,{maximumFractionDigits:1})} KiB</small>
        {row.item.conflict ? <div role="group" aria-label={row.item.path} className="file-transfer-item-actions">
          {(['skip','overwrite'] as const).map(d => <button key={d} type="button" disabled={disabled} aria-pressed={choices.get(row.item.path) === d} className={`file-transfer-action-btn ${choices.get(row.item.path) === d ? `is-active-${d}` : ''}`} onClick={() => choose(row.item.path, d)}>{d === 'skip' ? '跳过' : '覆盖'}</button>)}
        </div> : <span className="file-transfer-badge is-clean">新增</span>}
      </li> : <li key={row.path}><button type="button" className="patch-folder" onClick={() => enter(row.path)} aria-label={`打开目录 ${row.path}`}>
        <span className="patch-entry-name"><Folder size={16}/><span>{row.name}</span></span>
        <small>{row.count} 个文件</small>{row.unresolved > 0 && <span className="patch-unresolved">待选 {row.unresolved}</span>}<ChevronRight size={14}/>
      </button></li>)}
    </ul>
    {pages > 1 && <nav className="patch-pages" aria-label="Patch 文件分页"><button type="button" className="file-transfer-action-btn" disabled={!page} onClick={() => setPage(page - 1)}>上一页</button><span>{page + 1} / {pages}</span><button type="button" className="file-transfer-action-btn" disabled={page + 1 >= pages} onClick={() => setPage(page + 1)}>下一页</button></nav>}
  </div>;
}
