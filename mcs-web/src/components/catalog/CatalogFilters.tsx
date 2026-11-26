import { useId, useMemo, useState, type KeyboardEvent } from 'react';
import { catalogButton, catalogInput } from './CatalogUi';
import {
  MIN_SUPPORTED_MC_VERSION,
  isSupportedMcVersion,
  partitionMcVersions,
} from '../../utils/mc-version-policy';

export type FilterOption = { id: string; label: string };
export type FilterField = { id: string; label: string; options?: FilterOption[]; multiple?: boolean; max?: number; note?: string; disabled?: string; numeric?: boolean; tagInput?: boolean; supportsHistoricalToggle?: boolean };
export type FilterValues = Record<string, string[]>;

// Only the innermost open disclosure handles Escape; a closed one lets the dialog handle it.
function closeDisclosureOnEscape(event: KeyboardEvent<HTMLDetailsElement>) {
  if (event.key !== 'Escape' || !event.currentTarget.open) return;
  event.preventDefault();
  event.stopPropagation();
  event.currentTarget.open = false;
  event.currentTarget.querySelector('summary')?.focus();
}

export function CatalogFilterField({ field, value, onChange }: { field: FilterField; value: string[]; onChange: (value: string[]) => void }) {
  const id = useId();
  const [query, setQuery] = useState('');
  const [showHistorical, setShowHistorical] = useState(() =>
    Boolean(field.supportsHistoricalToggle && value.some((v) => !isSupportedMcVersion(v))),
  );

  const { scopedOptions, historicalCount } = useMemo(() => {
    const raw = field.options ?? [];
    if (!field.supportsHistoricalToggle || !raw.length) {
      return { scopedOptions: raw, historicalCount: 0 };
    }
    const { supported, historical } = partitionMcVersions(raw, (option) => option.id);
    if (showHistorical) {
      return { scopedOptions: raw, historicalCount: historical.length };
    }
    const visible = supported.slice();
    for (const selectedId of value) {
      if (!visible.some((option) => option.id === selectedId)) {
        const match = historical.find((option) => option.id === selectedId);
        if (match) visible.push(match);
      }
    }
    return { scopedOptions: visible, historicalCount: historical.length };
  }, [field.options, field.supportsHistoricalToggle, showHistorical, value]);

  if (field.tagInput) return <CatalogTagInput field={field} value={value} onChange={onChange} />;
  if (field.multiple && field.options) {
    const options = scopedOptions.filter(option => !query || `${option.label} ${option.id}`.toLowerCase().includes(query.toLowerCase()));
    return <div className="min-w-0"><details onKeyDown={closeDisclosureOnEscape} className="border border-black bg-[#121411] text-xs"><summary aria-label={`${field.label}，${value.length ? `已选 ${value.length} 项` : '不限'}`} className="cursor-pointer px-2 py-1.5 text-[#c8d6bf] focus-visible:outline focus-visible:outline-[#87cf69]"><span className="text-[#97a391]">{field.label}：</span>{value.length > 1 ? `已选 ${value.length} 项` : value.length ? field.options?.find(option => option.id === value[0])?.label || value[0] : '不限'}</summary><div className="border-t border-[#35402e] p-2"><input aria-label={`查找${field.label}`} className={catalogInput} value={query} onChange={event => setQuery(event.target.value)} placeholder="查找选项" />{field.supportsHistoricalToggle && historicalCount > 0 && <label className="mt-2 flex items-center gap-1.5 text-[11px] text-[#b4bdb0] cursor-pointer select-none" title={`默认仅显示 >= ${MIN_SUPPORTED_MC_VERSION} / 26.x+`}><input type="checkbox" className="accent-[#e5c158]" checked={showHistorical} onChange={event => setShowHistorical(event.target.checked)} /><span>显示历史版本</span>{!showHistorical && <span className="text-[10px] text-[#e5c158]">+{historicalCount}</span>}</label>}{field.max && <p className="mt-2 text-[11px] text-[#8e9988]">已选 {value.length} / {field.max}</p>}<div className="mc-scrollbar mt-2 max-h-44 overflow-auto">{options.map(option => <label key={option.id} className="flex items-start gap-2 py-1.5"><input type="checkbox" className="mt-0.5 accent-[#87cf69]" checked={value.includes(option.id)} disabled={!!field.disabled || (!value.includes(option.id) && !!field.max && value.length >= field.max)} onChange={event => onChange(event.target.checked ? [...value, option.id] : value.filter(item => item !== option.id))} /><span className="break-words">{option.label}{field.supportsHistoricalToggle && !isSupportedMcVersion(option.id) && <span className="ml-1 text-[10px] text-[#e5c158]">[历史]</span>}</span></label>)}</div>{!options.length && <p className="p-2 text-[#8e9988]">没有匹配选项</p>}<button type="button" className={`${catalogButton} mt-2`} disabled={!value.length && !query} onClick={() => { setQuery(''); onChange([]); }}>清除此项</button><FieldNote field={field} /></div></details>{field.disabled && <p className="mt-1 text-[11px] text-[#d6b893]">{field.disabled}</p>}</div>;
  }
  return <div className="min-w-0"><div className="flex flex-wrap items-center gap-2"><label htmlFor={id} className="shrink-0 text-xs text-[#97a391]">{field.label}</label>{field.options ? <select id={id} title={field.note} disabled={!!field.disabled} className={`${catalogInput} flex-1`} value={value[0] || ''} onChange={event => onChange(event.target.value ? [event.target.value] : [])}><option value="">默认</option>{scopedOptions.map(option => <option key={option.id} value={option.id}>{option.label}{field.supportsHistoricalToggle && !isSupportedMcVersion(option.id) ? ' [历史]' : ''}</option>)}</select> : <input id={id} title={field.note} disabled={!!field.disabled} inputMode={field.numeric ? 'numeric' : undefined} className={catalogInput} value={value[0] || ''} maxLength={128} onChange={event => onChange(event.target.value ? [event.target.value] : [])} />}{field.supportsHistoricalToggle && field.options && historicalCount > 0 && <label className="flex shrink-0 items-center gap-1 border border-[#2b3327] bg-[#121411] px-1.5 py-1 text-[11px] text-[#b4bdb0] cursor-pointer select-none" title={`默认仅显示 >= ${MIN_SUPPORTED_MC_VERSION} / 26.x+`}><input type="checkbox" className="accent-[#e5c158]" checked={showHistorical} onChange={event => setShowHistorical(event.target.checked)} /><span>历史版本</span>{!showHistorical && <span className="text-[10px] text-[#e5c158]">+{historicalCount}</span>}</label>}</div>{field.disabled ? <FieldNote field={field} /> : !['sort', 'game_versions', 'loaders', 'categories'].includes(field.id) && <FieldNote field={field} />}</div>;
}

function CatalogTagInput({ field, value, onChange }: { field: FilterField; value: string[]; onChange: (value: string[]) => void }) {
  const [draft, setDraft] = useState('');
  const [error, setError] = useState('');
  const add = () => {
    const next = draft.trim();
    if (!next) return;
    if (!/^[A-Za-z0-9_.+-]{1,128}$/.test(next)) { setError('请输入单个官方标签标识，仅允许字母、数字、短横线、下划线、点和加号。'); return; }
    if (value.includes(next)) { setError('此标签已添加。'); return; }
    onChange([...value, next]); setDraft(''); setError('');
  };
  return <div><label className="text-xs text-[#a8b99d]">{field.label}<input className={`${catalogInput} mt-2`} value={draft} placeholder="添加官方披露标识" maxLength={128} onChange={event => { setDraft(event.target.value); setError(''); }} onKeyDown={event => { if (event.key === 'Enter') { event.preventDefault(); add(); } }} /></label><button type="button" className={`${catalogButton} mt-2`} disabled={!draft.trim()} onClick={add}>添加标签</button><div className="mt-2 flex flex-wrap gap-2">{value.map(item => <button type="button" className="break-all border border-[#46543b] bg-[#25321e] px-2 py-1 text-[11px] text-[#c8edb6]" key={item} onClick={() => onChange(value.filter(other => other !== item))} aria-label={`移除披露标签 ${item}`}>{item === 'archived' ? '已归档 · archived' : item} ×</button>)}</div>{error && <p role="alert" className="mt-2 text-xs text-[#edb49a]">{error}</p>}<FieldNote field={field} /></div>;
}

function FieldNote({ field }: { field: FilterField }) {
  return field.disabled ? <p className="mt-1 text-[11px] leading-5 text-[#d6b893]">{field.disabled}</p> : field.note ? <details onKeyDown={closeDisclosureOnEscape} className="mt-1 text-[11px] text-[#829577]"><summary className="w-fit cursor-pointer focus-visible:outline focus-visible:outline-[#87cf69]">筛选说明</summary><p className="py-1 leading-5">{field.note}</p></details> : null;
}

export function CatalogFilterChips({ fields, values, keyword, remove, clearKeyword, reset, hasGroups = false }: { fields: FilterField[]; values: FilterValues; keyword: string; remove: (field: string, value: string) => void; clearKeyword: () => void; reset: () => void; hasGroups?: boolean }) {
  const present = Object.entries(values).flatMap(([key, items]) => items.map(value => ({ key, value, field: fields.find(field => field.id === key) })));
  if (!keyword && !present.length && !hasGroups) return null;
  return <div className="mt-4 flex flex-wrap items-center gap-2 text-[11px]"><span className="text-[#8e9988]">当前条件：</span>{keyword && <button type="button" className="border border-[#46543b] bg-[#25321e] px-2 py-1 text-[#c8edb6]" aria-label="清除关键词" onClick={clearKeyword}>关键词：{keyword} ×</button>}{present.map(({ key, value, field }) => <button type="button" key={`${key}:${value}`} className="max-w-full break-words border border-[#46543b] bg-[#25321e] px-2 py-1 text-[#c8edb6]" aria-label={`清除${field?.label || key} ${value}`} onClick={() => remove(key, value)}>{field?.label || key}：{field?.options?.find(option => option.id === value)?.label || value} ×</button>)}<button type="button" className={`${catalogButton} ml-auto`} onClick={reset}>重置筛选</button></div>;
}
