import {
  ArrowDownToLine,
  ArrowUpToLine,
  ClipboardPaste,
  Copy,
  FilePenLine,
  ListPlus,
  Pencil,
  Repeat2,
  Scissors,
  Trash2,
} from 'lucide-react';
import { FileContextMenu, type ContextMenuItem } from './FileContextMenu';
import {
  allowed,
  changeTag,
  container,
  labels,
  rowName,
  type Action,
  type Clipboard,
  type Draft,
  type Selection,
} from './nbtStructure';
import type { NbtTag } from './api';
import './tree-menu.css';

const icons = {
  set: Pencil,
  rename: FilePenLine,
  remove: Trash2,
  append: ListPlus,
  before: ArrowUpToLine,
  after: ArrowDownToLine,
  replace: Repeat2,
  copy: Copy,
  cut: Scissors,
  paste: ClipboardPaste,
  pasteBefore: ArrowUpToLine,
  pasteAfter: ArrowDownToLine,
};
const groups: Action[][] = [
  ['set', 'rename', 'replace'],
  ['append', 'before', 'after'],
  ['copy', 'cut', 'paste', 'pasteBefore', 'pasteAfter'],
  ['remove'],
];
export type MenuPoint = { x: number; y: number; anchor: HTMLElement };
export function NbtMenu({
  point,
  selected,
  clip,
  snapshot,
  editable,
  onAction,
  onClose,
}: {
  point: MenuPoint;
  selected: Selection;
  clip: Clipboard | null;
  snapshot: string;
  editable: boolean;
  onAction: (action: Action) => void;
  onClose: (restore?: boolean) => void;
}) {
  const items: ContextMenuItem[] = [];
  groups.forEach((group, i) => {
    if (i) items.push({ key: `sep${i}`, type: 'separator' });
    for (const action of group) {
      if ((action === 'pasteBefore' || action === 'pasteAfter') && (!clip || clip.snapshot !== snapshot))
        continue;
      const Icon = icons[action];
      items.push({
        type: 'action',
        key: action,
        label: labels[action],
        icon: <Icon className="nbt-menu-icon" size={14} />,
        danger: action === 'remove',
        disabled: !editable || !allowed(action, selected, clip, snapshot),
        onSelect: () => onAction(action),
      });
    }
  });
  return (
    <FileContextMenu
      open
      {...point}
      title={rowName(selected)}
      subtitle={`${selected.node.tag} · NBT`}
      readonlyNotice={editable ? undefined : '当前快照不可修改'}
      items={items}
      onClose={onClose}
      portalContainer={point.anchor.closest('dialog')}
    />
  );
}

export function DraftFields({
  draft: d,
  disabled,
  update,
}: {
  draft: Draft;
  disabled: boolean;
  update: (d: Draft) => void;
}) {
  const change = (fields: Partial<Draft['payload']>) =>
    update({ ...d, payload: { ...d.payload, ...fields } });
  return (
    <div className="nbt-draft-fields">
      {d.action === 'remove' && <p className="file-warning">删除此节点及其全部子节点？此操作无法撤销。</p>}
      {d.action.startsWith('paste') && (
        <p>
          {d.payload.op === 'move' ? '移动' : '复制'}子树到
          {d.action === 'paste'
            ? '此容器的末尾'
            : d.action === 'pasteBefore'
              ? '所选节点之前'
              : '所选节点之后'}
          。
        </p>
      )}
      {d.named && (
        <label>
          名称
          <input
            className="file-modal-input font-mono-code"
            autoFocus
            disabled={disabled}
            value={d.payload.name ?? ''}
            placeholder="同级唯一的名称"
            onChange={(e) => change({ name: e.target.value })}
          />
        </label>
      )}
      {d.choices.length > 0 && (
        <label>
          类型
          <select
            className="file-modal-input"
            value={d.payload.tag}
            disabled={disabled || d.choices.length === 1}
            onChange={(e) => update(changeTag(d, e.target.value as NbtTag))}
          >
            {d.choices.map((tag) => (
              <option key={tag}>{tag}</option>
            ))}
          </select>
        </label>
      )}
      {d.payload.tag &&
        (container(d.payload.tag) ? (
          <p className="file-hint">新容器为空，可保存后逐项添加。</p>
        ) : (
          <label>
            新值
            <textarea
              className="file-modal-input font-mono-code"
              autoFocus={!d.named}
              rows={3}
              spellCheck={false}
              readOnly={disabled}
              value={d.payload.value ?? ''}
              onChange={(e) => change({ value: e.target.value })}
            />
          </label>
        ))}
      {d.destructive && (
        <label className="file-warning">
          <input
            type="checkbox"
            checked={d.confirmed}
            disabled={disabled}
            onChange={(e) => update({ ...d, confirmed: e.target.checked })}
          />{' '}
          我确认丢弃原有子节点
        </label>
      )}
    </div>
  );
}
