import { TriangleAlert } from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import { labels, type Draft } from './nbtStructure';

export function NbtConfirmDialog({ draft, path, slot, source, world, canConfirm, onBack, onConfirm }: {
  draft: Draft; path: string; slot?: number; source?: string; world: boolean;
  canConfirm: boolean; onBack: () => void; onConfirm: () => void;
}) {
  const { payload: edit, action } = draft;
  const danger = world || action === 'remove' || draft.destructive;
  const operation = edit.op === 'move' ? `移动子树 · ${labels[action]}`
    : edit.op === 'copy' ? `复制子树 · ${labels[action]}` : labels[action];
  const details: [string, string][] = [['操作', operation], ['文件', path]];
  if (slot !== undefined) details.push(['区块槽位', String(slot)]);
  if (source && (edit.op === 'move' || edit.op === 'copy')) details.push(['来源节点', source]);
  details.push(['目标节点', draft.label]);
  if (edit.name !== undefined) details.push(['新名称', edit.name || '（空名称）']);
  if (edit.tag !== undefined && action !== 'set') details.push(['类型', edit.tag]);
  if (action === 'set' && draft.original.value !== undefined) details.push(['原值', draft.original.value]);
  if (edit.value !== undefined) details.push(['新值', edit.value]);
  return <WorkspaceDialog compact title="确认 NBT 操作" danger={danger} onClose={onBack} footer={<>
    <button type="button" autoFocus className="ui-btn mc-btn mc-btn-gray" onClick={onBack}>返回编辑</button>
    <button type="button" className={`ui-btn mc-btn ${danger ? 'mc-btn-red' : 'mc-btn-green'}`} disabled={!canConfirm} onClick={onConfirm}>确认执行</button>
  </>}>
    {world && <p role="alert" className="file-warning mb-3 flex items-start gap-2"><TriangleAlert size={16} className="mt-0.5 shrink-0" />高危操作：此修改将写入世界存档，错误的数据可能导致世界无法加载。建议先备份。</p>}
    <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-sm">
      {details.map(([label, text]) => <div key={label} className="contents"><dt>{label}</dt><dd className="m-0 min-w-0 max-h-28 overflow-auto whitespace-pre-wrap break-all font-mono-code">{text === '' ? '（空字符串）' : text}</dd></div>)}
    </dl>
  </WorkspaceDialog>;
}
