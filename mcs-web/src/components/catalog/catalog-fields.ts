import type { CatalogCapabilities, CatalogDictionaries, CatalogOption, CatalogProvider } from './catalog-api';
import { catalogEnvironment } from './catalog-api';
import type { FilterField, FilterOption, FilterValues } from './CatalogFilters';

const options = (items: CatalogOption[] = []): FilterOption[] => items.map(item => ({ id: item.id, label: `${item.name || item.label || item.id}${item.browse_only ? '（仅浏览）' : ''}` }));
export function catalogFields(provider: CatalogProvider, caps: CatalogCapabilities, dictionaries: CatalogDictionaries | null, dictionaryError: string, values: FilterValues): FilterField[] {
  const supports = (name: string) => caps.supported_fields.includes(name);
  const unavailable = (field: string) => dictionaryError ? '平台筛选字典读取失败；请重试，已选条件不会被忽略。' : dictionaries?.dictionary_errors.some(error => error.field === field) ? '此字典暂不可用；请重试，已选条件不会被忽略。' : !dictionaries ? '正在读取平台字典…' : undefined;
  const fields: FilterField[] = [];
  if (supports('game_versions') || supports('game_version')) fields.push({ id: 'game_versions', label: 'Minecraft 版本', options: options(dictionaries?.game_versions), multiple: supports('game_versions'), max: caps.limits.game_version_count, disabled: unavailable('game_versions'), note: `满足任一版本；字典来源为 ${dictionaries?.game_versions_source || provider}，不是实例版本列表。` });
  if (supports('loaders') || supports('loader')) fields.push({ id: 'loaders', label: 'Loader', options: options(dictionaries?.loaders || caps.loaders), multiple: supports('loaders'), max: caps.limits.loader_count, disabled: caps.loader_requires_game_version && !values.game_versions?.length ? '此平台要求先选择 Minecraft 版本。' : undefined, note: '满足任一 Loader；Forge 与 NeoForge 不互相等同。' });
  if (supports('categories') || supports('category')) fields.push({ id: 'categories', label: '平台分类', options: options(dictionaries?.categories), multiple: supports('categories'), max: caps.limits.category_count, disabled: unavailable('categories'), note: (caps.category_modes.length === 1 && caps.category_modes[0] === 'all') || values.category_mode?.[0] === 'all' ? '同时包含所选分类（AND）；分类、MC、Loader 条件之间为 AND。' : '满足任一所选分类（OR）；分类、MC、Loader 条件之间为 AND。' });
  if (supports('category_mode') && caps.category_modes.length > 1) fields.push({ id: 'category_mode', label: '分类匹配关系', options: caps.category_modes.map(id => ({ id, label: id === 'all' ? '同时包含所选分类（AND）' : '满足任一所选分类（OR）' })), note: '未选择时使用平台默认关系；Modrinth 默认满足任一分类。' });
  if (supports('sort')) fields.push({ id: 'sort', label: '平台原生排序', options: options(caps.sorts).filter(option => option.id !== 'default') });
  if (supports('environment')) fields.push({ id: 'environment', label: '项目聚合运行环境', options: options(dictionaries?.environments).map(option => ({ ...option, label: catalogEnvironment(option.id) })), note: '项目多个版本的聚合标签，不代表当前 MC / Loader 文件兼容。' });
  if (supports('open_source')) fields.push({ id: 'open_source', label: '开源状态', options: [{ id: 'true', label: '仅开源' }, { id: 'false', label: '仅非开源' }] });
  if (supports('license')) fields.push({ id: 'license', label: '许可证', options: options(dictionaries?.licenses), disabled: unavailable('licenses') });
  if (supports('author')) fields.push({ id: 'author', label: '平台作者', note: '使用平台作者标识，不与 CurseForge 作者 ID 互换。' });
  if (supports('disclosures')) fields.push({ id: 'disclosures', label: '披露标签', ...(dictionaries?.disclosures.length ? { options: options(dictionaries.disclosures), multiple: true } : { tagInput: true, note: '平台未提供标签字典。可添加官方披露标识，逐项显示为标签；不接受原始 facets 或 JSON。' }) });
  for (const [id, label, note] of [['author_id', '作者成员 ID', 'authorId：项目作者成员的数字 ID。'], ['primary_author_id', '主要作者 ID', 'primaryAuthorId：项目所有者的数字 ID。'], ['slug', '项目 Slug', '使用当前平台官方 slug。'], ['game_version_type_id', '游戏版本类型 ID', 'gameVersionTypeId：平台游戏版本类型，不是 Release / Beta / Alpha。']] as const) if (supports(id)) fields.push({ id, label, note, numeric: id !== 'slug' });
  if (supports('sort_order')) fields.push({ id: 'sort_order', label: '排序方向', options: [{ id: 'asc', label: '升序' }, { id: 'desc', label: '降序' }], disabled: !values.sort?.length ? '需先选择具体的平台排序。' : undefined, note: '不选择时遵循平台默认方向；名称默认 A–Z。' });
  return fields;
}

/** Never silently serialize only part of a condition if capabilities change. */
export function catalogFilterIssue(caps: CatalogCapabilities, fields: FilterField[], values: FilterValues): string {
  for (const [id, selected] of Object.entries(values)) {
    if (!selected.length) continue;
    const field = fields.find(field => field.id === id);
    if (!field) return `当前平台不支持条件 ${id}。请移除该条件。`;
    if (field.disabled) return field.disabled;
    if (field.max && selected.length > field.max) return `${field.label}最多支持 ${field.max} 项；当前保留了 ${selected.length} 项，请调整。`;
    if (!field.multiple && !field.tagInput && selected.length > 1) return `${field.label}当前仅支持单选，请调整条件。`;
    if (field.options && selected.some(value => !field.options!.some(option => option.id === value))) return `${field.label}包含当前平台字典中没有的值，请移除对应条件或重试字典。`;
    if (field.numeric && selected.some(value => !/^[1-9]\d*$/.test(value) || Number(value) > 2147483647)) return `${field.label}须为正整数 ID（不超过 2147483647）。`;
  }
  return '';
}

export function catalogQuery(provider: CatalogProvider, caps: CatalogCapabilities, values: FilterValues, keyword: string, offset: number, groups: { field: string; value: string }[][] = []) {
  const params = new URLSearchParams({ provider, offset: String(offset), limit: String(Math.min(16, caps.limits.limit)) });
  if (keyword.trim()) params.set('q', keyword.trim());
  for (const [field, selected] of Object.entries(values)) {
    if (!selected.length) continue;
    if (['categories', 'game_versions', 'loaders'].includes(field)) {
      const single = ({ categories: 'category', game_versions: 'game_version', loaders: 'loader' } as Record<string, string>)[field];
      if (caps.supported_fields.includes(field)) params.set(field, JSON.stringify(selected));
      else params.set(single, selected[0]);
    } else if (field === 'disclosures') params.set(field, JSON.stringify(selected));
    else params.set(field, selected[0]);
  }
  if (groups.length) params.set('groups', JSON.stringify(groups));
  return params.toString();
}
