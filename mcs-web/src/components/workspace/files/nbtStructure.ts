import { nbtTarget, type NbtMutation, type NbtNode, type NbtTag } from './api.ts';

export type Selection = { node: NbtNode; parent?: NbtNode; ordinal?: number; ancestors: number[] };
export type Clipboard = { snapshot: string; source: Selection; mode: 'copy' | 'move' };
export const labels = {
  set: '编辑值',
  rename: '重命名',
  remove: '删除',
  append: '添加子节点',
  before: '在前面插入',
  after: '在后面插入',
  replace: '替换类型',
  copy: '复制',
  cut: '剪切',
  paste: '粘贴',
  pasteBefore: '在前面粘贴',
  pasteAfter: '在后面粘贴',
} as const;
export type Action = keyof typeof labels;
export const tags: NbtTag[] = [
  'Byte',
  'Short',
  'Int',
  'Long',
  'Float',
  'Double',
  'String',
  'Compound',
  'List',
  'ByteArray',
  'IntArray',
  'LongArray',
];
export const container = (tag: NbtTag) =>
  ['Compound', 'List', 'ByteArray', 'IntArray', 'LongArray'].includes(tag);
const elementTypes: Partial<Record<NbtTag, NbtTag>> = {
  ByteArray: 'Byte',
  IntArray: 'Int',
  LongArray: 'Long',
};
function childTypes(node?: NbtNode): NbtTag[] {
  if (!node || node.id === null) return [];
  if (node.tag === 'Compound') return tags;
  if (node.tag === 'List') {
    if (node.element_tag && node.element_tag !== 'End') return [node.element_tag];
    return node.count === 0 ? tags : [];
  }
  const type = elementTypes[node.tag];
  return type ? [type] : [];
}
function address({ node, parent, ordinal }: Selection) {
  if (node.id !== null) return { node: node.id };
  return parent && parent.id !== null && ordinal !== undefined ? { node: parent.id, index: ordinal } : null;
}
export const rowKey = (s: Selection) =>
  s.node.id !== null ? `n${s.node.id}` : `v${s.parent?.id}:${s.ordinal}`;
export const rowName = (s: Selection) => s.node.name || (s.parent ? '(空名称)' : '根');

export function allowed(action: Action, selected: Selection, clip: Clipboard | null, snapshot: string) {
  const { node, parent, ordinal } = selected;
  const addr = address(selected);
  if (!addr) return false;
  switch (action) {
    case 'set':
      return (
        nbtTarget(node, addr.index !== undefined ? { node: addr.node, index: addr.index } : undefined) !==
        null
      );
    case 'rename':
      return parent ? parent.tag === 'Compound' : node.id !== null;
    case 'replace':
      return parent?.tag === 'Compound'; // Other sequences have a fixed element type.
    case 'remove':
    case 'cut':
    case 'copy':
      return !!parent;
    case 'append':
      return childTypes(node).length > 0;
    case 'before':
    case 'after':
      return ordinal !== undefined && childTypes(parent).length > 0;
    case 'paste':
    case 'pasteBefore':
    case 'pasteAfter': {
      const dest = action === 'paste' ? node : parent;
      if (!dest || !clip || clip.snapshot !== snapshot || !childTypes(dest).includes(clip.source.node.tag))
        return false;
      // For a sibling gap the selected node itself is not a destination ancestor.
      const ancestry = action === 'paste' ? selected.ancestors : selected.ancestors.slice(0, -1);
      const id = clip.source.node.id;
      return id === null || (dest.id !== id && !ancestry.includes(id));
    }
  }
}

export type Draft = {
  action: Exclude<Action, 'copy' | 'cut'>;
  label: string;
  snapshot: string;
  payload: NbtMutation;
  choices: NbtTag[];
  named: boolean;
  confirmed: boolean;
  destructive: boolean;
  original: { tag?: NbtTag; name?: string; value?: string };
};
const defaultValue = (tag: NbtTag) => (container(tag) ? undefined : tag === 'String' ? '' : '0');
export function changeTag(draft: Draft, tag: NbtTag): Draft {
  return { ...draft, payload: { ...draft.payload, tag, value: defaultValue(tag) } };
}
export function startDraft(
  action: Draft['action'],
  selected: Selection,
  clip: Clipboard | null,
  snapshot: string,
): Draft | null {
  if (!allowed(action, selected, clip, snapshot)) return null;
  const { node, parent, ordinal } = selected;
  let payload: NbtMutation = { ...address(selected)! };
  let choices: NbtTag[] = [],
    named = false;
  switch (action) {
    case 'set':
      payload.tag = node.tag;
      payload.value = node.value!;
      break;
    case 'rename':
      payload.op = 'rename';
      payload.name = node.name_truncated ? '' : node.name;
      named = true;
      break;
    case 'remove':
      payload.op = 'remove';
      break;
    case 'replace':
      choices = tags.filter((tag) => tag !== node.tag);
      payload = { ...payload, op: 'replace', tag: choices[0], value: defaultValue(choices[0]) };
      break;
    case 'append':
    case 'before':
    case 'after': {
      const dest = action === 'append' ? node : parent!;
      named = dest.tag === 'Compound';
      choices = childTypes(dest);
      const tag = choices.includes('String') ? 'String' : choices[0];
      payload = {
        op: 'insert',
        node: dest.id!,
        tag,
        value: defaultValue(tag),
        ...(named && { name: '' }),
        ...(action !== 'append' && { at: ordinal! + Number(action === 'after') }),
      };
      break;
    }
    case 'paste':
    case 'pasteBefore':
    case 'pasteAfter': {
      const dest = action === 'paste' ? node : parent!;
      const source = clip!.source,
        src = address(source)!;
      named = dest.tag === 'Compound';
      payload = {
        op: clip!.mode,
        node: dest.id!,
        source_node: src.node,
        source_index: src.index,
        ...(action !== 'paste' && { at: ordinal! + Number(action === 'pasteAfter') }),
        ...(named && {
          name: source.parent?.tag === 'Compound' && !source.node.name_truncated ? source.node.name : '',
        }),
      };
      break;
    }
  }
  return {
    action,
    snapshot,
    label: `${rowName(selected)} (${node.tag})`,
    payload,
    choices,
    named,
    original: { tag: payload.tag, value: payload.value, name: payload.name },
    confirmed: false,
    destructive: action === 'replace' && container(node.tag),
  };
}
export function draftChanged(d: Draft) {
  return (
    d.confirmed ||
    d.original.name !== d.payload.name ||
    d.original.tag !== d.payload.tag ||
    d.original.value !== d.payload.value
  );
}
export function validDraft(d: Draft) {
  if (d.destructive && !d.confirmed) return false;
  return !['set', 'rename'].includes(d.action) || draftChanged(d);
}
