import { CatalogFilterField, type FilterField } from './CatalogFilters';
import { catalogButton, catalogInput } from './CatalogUi';
import type { CatalogCapabilities } from './catalog-api';

export type CatalogTerm = { field: string; value: string };
export type CatalogGroupsValue = CatalogTerm[][];
const aliases: Record<string, string> = { category: 'categories', loader: 'loaders', game_version: 'game_versions', disclosure: 'disclosures' };
const labels: Record<string, string> = { category: '平台分类', loader: 'Loader', game_version: 'Minecraft 版本', environment: '项目聚合环境', open_source: '开源状态', license: '许可证', author: '平台作者', disclosure: '披露标签', project_id: '官方项目 ID' };

export function catalogGroupFields(caps: CatalogCapabilities, fields: FilterField[]): FilterField[] {
  return caps.group_fields.map(id => {
    const field = fields.find(field => field.id === (aliases[id] || id));
    return { ...(field || {}), id, label: labels[id] || id, multiple: false, max: undefined, tagInput: false, note: id === 'project_id' ? '当前平台稳定项目 ID，不是 slug。' : id === 'disclosure' ? '填写单个官方披露标识。' : field?.note };
  });
}

export function catalogGroupsIssue(caps: CatalogCapabilities, fields: FilterField[], groups: CatalogGroupsValue): string {
  if (!groups.length) return '';
  if (!caps.supported_fields.includes('groups')) return '当前平台不支持高级组合条件，请清除组合。';
  if (groups.length > 8) return '高级组合最多 8 组。';
  for (const [index, group] of groups.entries()) {
    const prefix = `高级组合第 ${index + 1} 组：`;
    if (!group.length || group.length > 8) return `${prefix}需要 1–8 个条件。`;
    if (group.some(term => term.field === 'loader') && group.some(term => term.field === 'category')) return `${prefix}Loader 与功能分类不能放在同一个 OR 组，请拆成两个组。`;
    for (const term of group) {
      const field = fields.find(field => field.id === term.field);
      if (!field || !caps.group_fields.includes(term.field)) return `${prefix}字段不受当前平台支持。`;
      if (!term.value) return `${prefix}请填写${field.label}，或移除未完成的条件。`;
      if (field.disabled) return `${prefix}${field.disabled}`;
      if (!/^[A-Za-z0-9_.+-]{1,128}$/.test(term.value)) return `${prefix}${field.label}需要单个有效的平台标识。`;
      if (field.options && !field.options.some(option => option.id === term.value)) return `${prefix}${field.label}的值不在当前字典中，请重新选择。`;
    }
  }
  return '';
}

export function catalogGroupSummary(groups: CatalogGroupsValue, fields: FilterField[]): string[] {
  return groups.map(group => group.map(term => {
    const field = fields.find(field => field.id === term.field);
    return `${field?.label || term.field}：${field?.options?.find(option => option.id === term.value)?.label || term.value || '待填写'}`;
  }).join(' 或 '));
}

export function CatalogGroups({ fields, groups, onChange }: { fields: FilterField[]; groups: CatalogGroupsValue; onChange: (groups: CatalogGroupsValue) => void }) {
  const changeGroup = (index: number, terms: CatalogTerm[]) => onChange(groups.map((group, item) => item === index ? terms : group));
  const allowed = (group: CatalogTerm[], field: string) => !(field === 'loader' && group.some(term => term.field === 'category')) && !(field === 'category' && group.some(term => term.field === 'loader'));
  return <section className="mt-5 border-t-2 border-black pt-4"><h4 className="text-sm text-[#c8d6bf]">高级条件组合</h4><p className="mt-2 text-xs leading-6 text-[#8e9988]">每组满足任一条件（OR）；各组之间、与上方普通筛选之间同时满足（AND）。最多 8 组，每组最多 8 条。未完成的组会暂停搜索，不会被忽略。Loader 与功能分类不可混入同一 OR 组。</p><div className="mt-3 space-y-4">{groups.map((group, index) => <fieldset key={index} className="border border-[#46543b] p-3"><legend className="px-2 text-xs text-[#c8edb6]">{index ? 'AND · ' : ''}第 {index + 1} 组 · 满足任一条件</legend><div className="space-y-4">{group.map((term, termIndex) => {
    const field = fields.find(field => field.id === term.field);
    return <div key={`${termIndex}:${term.field}`} className="grid items-end gap-3 sm:grid-cols-[160px_minmax(0,1fr)_auto]"><label className="text-xs text-[#a8b99d]">{termIndex ? 'OR · 条件字段' : '条件字段'}<select className={`${catalogInput} mt-2`} value={term.field} onChange={event => changeGroup(index, group.map((item, itemIndex) => itemIndex === termIndex ? { field: event.target.value, value: '' } : item))}>{fields.map(option => <option key={option.id} value={option.id} disabled={!allowed(group.filter((_, item) => item !== termIndex), option.id)}>{option.label}</option>)}</select></label>{field && <CatalogFilterField field={field} value={term.value ? [term.value] : []} onChange={value => changeGroup(index, group.map((item, itemIndex) => itemIndex === termIndex ? { ...item, value: value[0] || '' } : item))} />}<button type="button" className={catalogButton} onClick={() => { const next = group.filter((_, item) => item !== termIndex); if (next.length) changeGroup(index, next); else onChange(groups.filter((_, item) => item !== index)); }}>移除条件</button></div>;
  })}</div><div className="mt-4 flex flex-wrap gap-3"><button type="button" className={catalogButton} disabled={group.length >= 8 || !fields.length} onClick={() => changeGroup(index, [...group, { field: fields.find(field => allowed(group, field.id))!.id, value: '' }])}>添加 OR 条件</button><button type="button" className={catalogButton} onClick={() => onChange(groups.filter((_, item) => item !== index))}>移除此组</button></div></fieldset>)}</div><button type="button" className={`${catalogButton} mt-4`} disabled={groups.length >= 8 || !fields.length} onClick={() => onChange([...groups, [{ field: fields[0].id, value: '' }]])}>添加 AND 组</button></section>;
}
