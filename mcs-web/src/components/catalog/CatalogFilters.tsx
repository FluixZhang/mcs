import { useId, useState } from 'react';
import { catalogButton, catalogInput } from './CatalogUi';

export type FilterOption = { id: string; label: string };
export type FilterField = { id: string; label: string; options?: FilterOption[]; multiple?: boolean; max?: number; note?: string; disabled?: string; numeric?: boolean; tagInput?: boolean };
export type FilterValues = Record<string, string[]>;

export function CatalogFilterField({ field, value, onChange }: { field: FilterField; value: string[]; onChange: (value: string[]) => void }) {
  const id = useId();
  const [query, setQuery] = useState('');
  if (field.tagInput) return <CatalogTagInput field={field} value={value} onChange={onChange} />;
  if (field.multiple && field.options) {
    const options = field.options.filter(option => !query || `${option.label} ${option.id}`.toLowerCase().includes(query.toLowerCase()));
    return <div className="min-w-0"><span className="text-xs text-[#a8b99d]">{field.label}</span><details className="mt-2 border-2 border-[#46543b] bg-[#12170f] text-xs"><summary className="cursor-pointer p-2">{value.length ? `已选 ${value.length} 项` : '不限'}{field.max ? ` · 最多 ${field.max}` : ''}</summary><div className="border-t border-[#46543b] p-2"><input aria-label={`查找${field.label}`} className={catalogInput} value={query} onChange={event => setQuery(event.target.value)} placeholder="查找选项" /><div className="mc-scrollbar mt-2 max-h-44 overflow-auto">{options.map(option => <label key={option.id} className="flex items-start gap-2 py-1.5"><input type="checkbox" className="mt-0.5 accent-[#87cf69]" checked={value.includes(option.id)} disabled={!!field.disabled || (!value.includes(option.id) && !!field.max && value.length >= field.max)} onChange={event => onChange(event.target.checked ? [...value, option.id] : value.filter(item => item !== option.id))} /><span className="break-words">{option.label}{option.id !== option.label && <span className="text-[#809274]"> · {option.id}</span>}</span></label>)}</div>{!options.length && <p className="p-2 text-[#8e9988]">没有符合的字典项</p>}<button type="button" className={`${catalogButton} mt-2`} disabled={!value.length} onClick={() => onChange([])}>清除此项</button></div></details><FieldNote field={field} /></div>;
  }
  return <div className="min-w-0"><label htmlFor={id} className="text-xs text-[#a8b99d]">{field.label}</label>{field.options ? <select id={id} disabled={!!field.disabled} className={`${catalogInput} mt-2`} value={value[0] || ''} onChange={event => onChange(event.target.value ? [event.target.value] : [])}><option value="">不限 / 平台默认</option>{field.options.map(option => <option key={option.id} value={option.id}>{option.label}{option.id !== option.label ? ` · ${option.id}` : ''}</option>)}</select> : <input id={id} disabled={!!field.disabled} inputMode={field.numeric ? 'numeric' : undefined} className={`${catalogInput} mt-2`} value={value[0] || ''} maxLength={128} onChange={event => onChange(event.target.value ? [event.target.value] : [])} />}<FieldNote field={field} /></div>;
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
  return field.disabled || field.note ? <p className={`mt-1 text-[11px] leading-5 ${field.disabled ? 'text-[#d6b893]' : 'text-[#829577]'}`}>{field.disabled || field.note}</p> : null;
}

export function CatalogFilterChips({ fields, values, keyword, remove, clearKeyword, reset }: { fields: FilterField[]; values: FilterValues; keyword: string; remove: (field: string, value: string) => void; clearKeyword: () => void; reset: () => void }) {
  const present = Object.entries(values).flatMap(([key, items]) => items.map(value => ({ key, value, field: fields.find(field => field.id === key) })));
  return <div className="mt-4 flex flex-wrap items-center gap-2 text-[11px]"><span className="text-[#8e9988]">当前条件：</span>{keyword && <button type="button" className="border border-[#46543b] bg-[#25321e] px-2 py-1 text-[#c8edb6]" aria-label="清除关键词" onClick={clearKeyword}>关键词：{keyword} ×</button>}{present.map(({ key, value, field }) => <button type="button" key={`${key}:${value}`} className="max-w-full break-words border border-[#46543b] bg-[#25321e] px-2 py-1 text-[#c8edb6]" aria-label={`清除${field?.label || key} ${value}`} onClick={() => remove(key, value)}>{field?.label || key}：{field?.options?.find(option => option.id === value)?.label || value} ×</button>)}{!keyword && !present.length && <span className="text-[#829577]">不限，按平台默认排序</span>}<button type="button" className={`${catalogButton} ml-auto`} onClick={reset}>重置当前平台条件</button></div>;
}
