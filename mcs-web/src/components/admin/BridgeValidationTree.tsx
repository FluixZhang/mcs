import { useState, type ReactNode } from 'react';
import { ChevronDown, ChevronRight, Folder, FolderOpen, MoreHorizontal } from 'lucide-react';
import { FileContextMenu } from '../workspace/files/FileContextMenu';
import '../workspace/files/files.css';
import '../workspace/files/tree-menu.css';
import { validationLabel, loaders, newest, type Catalog, type Run, type Target } from './bridgeValidation';

export type MatchTarget = Omit<Target, 'loader_version'> & { loader_version?: string };
type Action = { label: string; run: () => void; disabled: boolean };
function Branch({ title, actions = [], children, initialOpen = false }: {
  title: string; actions?: Action[]; children: ReactNode; initialOpen?: boolean;
}) {
  const [open, setOpen] = useState(initialOpen);
  const [menu, setMenu] = useState<{ x: number; y: number; trigger: HTMLElement } | null>(null);
  const Icon = open ? FolderOpen : Folder;
  return <li>
    <div className="flex items-center" onContextMenu={e => {
      if (!actions.length) return;
      e.preventDefault(); setMenu({ x: e.clientX, y: e.clientY, trigger: e.currentTarget.querySelector('button')! });
    }}>
      <button type="button" className="file-tree-row" aria-expanded={open} onClick={() => setOpen(!open)}>
        {open ? <ChevronDown size={13}/> : <ChevronRight size={13}/>}<Icon size={15} className="file-tree-folder" />
        <span className="file-tree-name" title={title}>{title}</span>
      </button>
      {actions.length > 0 && <button type="button" className="px-2 py-1" aria-label={`${title} 操作：${actions.map(action => action.label).join('、')}`} aria-haspopup="menu" aria-expanded={!!menu} onClick={e => {
        const rect = e.currentTarget.getBoundingClientRect(); setMenu({ x: rect.left, y: rect.bottom, trigger: e.currentTarget });
      }}><MoreHorizontal size={16}/></button>}
    </div>
    {open && <div className="ml-3 border-l border-[#343a30] pl-1">{children}</div>}
    {menu && actions.length > 0 && <FileContextMenu open x={menu.x} y={menu.y} title={title}
      items={actions.map(action => ({ type: 'action', key: action.label, label: action.label, disabled: action.disabled, onSelect: action.run }))}
      onClose={restore => { if (restore) menu.trigger.focus(); setMenu(null); }} />}
  </li>;
}

export function BridgeValidationTree({ mcVersion, targets, runs, busy, matching, choose, autoMatch }: {
  mcVersion: string; targets: Catalog['targets']; runs: Run[]; busy: boolean; matching: boolean; choose: (target: Target) => void; autoMatch: (target: MatchTarget) => void;
}) {
  return <ul aria-label="Bridge 验证目录" className="file-tree-group file-tree-container border border-[#343a30]">
    <Branch title={`MC ${mcVersion}`} initialOpen>
      <ul>{Object.entries(loaders).map(([loader, name]) => {
        const builds = new Map(targets.filter(t => t.loader === loader).map(t => [t.loader_version, t]));
        const hasAvailable = [...builds.values()].some(t => t.available);
        const versions = [...builds.keys()].sort(newest);
        const match = (loader_version?: string): Action => ({ label: '自动匹配 Bridge', disabled: busy || matching || !hasAvailable,
          run: () => autoMatch({ mc_version: mcVersion, loader, ...(loader_version ? { loader_version } : {}) }) });
        return <Branch key={loader} title={name} actions={[match()]}>
          {!versions.length && <p className="file-tree-status">暂无加载器版本</p>}
          <ul>{versions.map(loader_version => {
            const build = builds.get(loader_version);
            const current = build?.available;
            const records = runs.filter(r => r.loader === loader && r.loader_version === loader_version);
            const verified = build?.verified_artifact_ids ?? [];
            return <Branch key={loader_version} title={`${loader_version}${current ? '' : ' · 来源已撤回'}${verified.length ? ` · 已匹配 ${verified.length} 个工件` : ''}`}
              actions={current ? [{ label: '验证 Bridge 文件', disabled: busy, run: () => choose({ mc_version: mcVersion, loader, loader_version }) }, match(loader_version)] : []}>
              {verified.length > 0 && <p className="file-tree-status break-all">已验证工件：{verified.join('、')}</p>}
              {records.length ? <ul>{records.map(r => <li className="file-tree-status break-all" key={r.id}>{r.file} · {validationLabel(r.status)} · {r.summary || r.id}</li>)}</ul>
                : <p className="file-tree-status">暂无验证记录</p>}
            </Branch>;
          })}</ul>
        </Branch>;
      })}</ul>
    </Branch>
  </ul>;
}
