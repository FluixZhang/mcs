import React, { useCallback, useEffect, useMemo, useState } from 'react';
import {
  AlertCircle,
  CheckCircle2,
  EyeOff,
  Filter,
  Info,
  Lock,
  RefreshCw,
  RotateCw,
  Save,
  Settings,
} from 'lucide-react';

/**
 * Editor for the SYSTEM/GLOBAL configuration (`GET`/`PUT /api/config`).
 *
 * This is NOT the per-instance server config: the backend exposes the
 * application / auth / fetcher / installer component configuration here. The
 * panel renders exactly the entries the server returns (types, bounds, options,
 * read-only reasons) and never fabricates values. Writes go through a single
 * `PUT /api/config` and the view is refreshed from the authoritative response.
 */

type ConfigValueType = 'boolean' | 'integer' | 'float' | 'string' | 'enum' | 'secret' | 'path';
type ConfigSource = 'default' | 'override' | 'env';

interface ConfigBounds {
  min?: number | null;
  max?: number | null;
}

/** One configuration entry as returned by `GET /api/config`. */
interface ConfigEntry {
  key: string;
  label?: string;
  description?: string;
  /** Section heading inside the namespace. */
  group?: string;
  type?: ConfigValueType;
  value?: unknown;
  default?: unknown;
  source?: ConfigSource;
  mutable?: boolean;
  readonly_reason?: string | null;
  env_var?: string | null;
  requires_restart?: boolean;
  sensitive?: boolean;
  /** Exact display literals supplied for file-size settings; legacy values remain numeric. */
  size?: { unit: string; value: string; default: string; min?: string | null; max?: string | null } | null;
  bounds?: ConfigBounds | null;
  options?: string[] | null;
}

interface ConfigGroup {
  /** Namespace id (used as the write `namespace`). */
  id: string;
  label?: string;
  entries?: ConfigEntry[];
}

interface ConfigResponse {
  groups?: ConfigGroup[];
}

type LoadState = 'loading' | 'ready' | 'error';

/** A locally edited value not yet persisted (string for text/number, boolean for switches). */
interface DirtyValue {
  namespace: string;
  key: string;
  value: string | boolean;
}

interface RenderSection {
  heading: string;
  entries: ConfigEntry[];
}

interface RenderNamespace {
  id: string;
  label: string;
  sections: RenderSection[];
}

const dirtyKey = (namespace: string, key: string): string => `${namespace}\u0000${key}`;

const entryType = (entry: ConfigEntry): ConfigValueType => entry.type ?? 'string';

const isSecret = (entry: ConfigEntry): boolean => entryType(entry) === 'secret';

const isReadOnly = (entry: ConfigEntry): boolean => entry.mutable === false;

const isEditable = (entry: ConfigEntry): boolean => !isReadOnly(entry) && !isSecret(entry);

/** Current editor value: boolean for switches, string for everything else. */
function rawToEditValue(entry: ConfigEntry): string | boolean {
  if (entry.size) return entry.size.value;
  const value = entry.value;
  if (entryType(entry) === 'boolean') return value === true || value === 'true';
  if (value === null || value === undefined) return '';
  return String(value);
}

/** Coerce an editor value back to the JSON type the backend expects for this entry. */
function coerceForSave(entry: ConfigEntry, raw: string | boolean): unknown {
  const type = entryType(entry);
  if (type === 'boolean') return raw === true || raw === 'true';
  const text = typeof raw === 'boolean' ? String(raw) : raw;
  if (entry.size) return text.trim(); // the server parses size literals in the field's native unit
  if (type === 'integer' || type === 'float') {
    const trimmed = text.trim();
    if (trimmed === '') return text; // let the server reject an empty number honestly
    const parsed = Number(trimmed);
    return Number.isFinite(parsed) ? parsed : text;
  }
  return text;
}

/** True when an editor value still equals the value loaded from the server. */
function sameAsOriginal(entry: ConfigEntry, raw: string | boolean): boolean {
  if (entry.size) return entry.size.value === raw;
  const value = entry.value;
  if (entryType(entry) === 'boolean') {
    return (value === true || value === 'true') === (raw === true || raw === 'true');
  }
  if (value === null || value === undefined) return raw === '' || raw === false;
  return String(value) === String(raw);
}

/**
 * Secrets never expose a value. The server omits the value, so a secret is
 * considered configured when a value is present or when it comes from an
 * explicit override / environment source rather than the schema default.
 */
function isSecretConfigured(entry: ConfigEntry): boolean {
  const value = entry.value;
  if (value !== null && value !== undefined && value !== '') return true;
  return entry.source === 'override' || entry.source === 'env';
}

function readMessage(body: unknown): string | null {
  if (body && typeof body === 'object') {
    const record = body as Record<string, unknown>;
    if (typeof record.message === 'string' && record.message.trim()) return record.message;
    if (typeof record.error === 'string' && record.error.trim()) return record.error;
  }
  return null;
}

/** Best-effort extraction of per-entry error messages keyed by entry key. */
function readEntryErrors(body: unknown): Map<string, string> {
  const errors = new Map<string, string>();
  if (!body || typeof body !== 'object') return errors;
  const record = body as Record<string, unknown>;
  const add = (key: unknown, message: unknown) => {
    if (typeof key !== 'string' || !key) return;
    const text = typeof message === 'string' && message.trim() ? message : '服务端拒绝该值';
    errors.set(key, text);
  };
  if (Array.isArray(record.errors)) {
    for (const item of record.errors) {
      if (item && typeof item === 'object') {
        const entry = item as Record<string, unknown>;
        add(entry.key, entry.message);
      }
    }
  }
  if (typeof record.key === 'string') add(record.key, record.message);
  return errors;
}

interface BadgeProps {
  tone: string;
  title?: string;
  children: React.ReactNode;
}

const Badge: React.FC<BadgeProps> = ({ tone, title, children }) => (
  <span
    title={title}
    className={`inline-flex items-center gap-1 px-1.5 py-0.5 border text-xs font-mono-code leading-snug break-all ${tone}`}
  >
    {children}
  </span>
);

export const ConfigSection: React.FC<{ initialFilter?: string }> = ({ initialFilter = '' }) => {
  const [state, setState] = useState<LoadState>('loading');
  const [groups, setGroups] = useState<ConfigGroup[]>([]);
  const [error, setError] = useState('');
  const [filter, setFilter] = useState(initialFilter);
  const [selectedNamespace, setSelectedNamespace] = useState<string>('all');
  const [showReadonly, setShowReadonly] = useState(true);
  const [onlyModified, setOnlyModified] = useState(false);
  const [dirty, setDirty] = useState<Map<string, DirtyValue>>(new Map());
  const [entryErrors, setEntryErrors] = useState<Map<string, string>>(new Map());
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState('');
  const [saveNotice, setSaveNotice] = useState('');

  const load = useCallback(async () => {
    setState('loading');
    setError('');
    try {
      const response = await fetch('/api/config', {
        method: 'GET',
        headers: { Accept: 'application/json' },
        credentials: 'include',
      });
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      const data: ConfigResponse = await response.json();
      const list = Array.isArray(data?.groups) ? data.groups : [];
      setGroups(list);
      setDirty(new Map());
      setEntryErrors(new Map());
      setSaveError('');
      setSaveNotice('');
      setState('ready');
    } catch (err) {
      setGroups([]);
      setError(err instanceof Error ? err.message : '无法获取系统配置');
      setState('error');
    }
  }, []);

  // Load the authoritative config once when the section mounts.
  useEffect(() => {
    void load();
  }, [load]);

  const updateEntry = useCallback((namespace: string, entry: ConfigEntry, raw: string | boolean) => {
    setDirty((prev) => {
      const next = new Map(prev);
      const key = dirtyKey(namespace, entry.key);
      if (sameAsOriginal(entry, raw)) next.delete(key);
      else next.set(key, { namespace, key: entry.key, value: raw });
      return next;
    });
    setEntryErrors((prev) => {
      if (!prev.has(entry.key)) return prev;
      const next = new Map(prev);
      next.delete(entry.key);
      return next;
    });
  }, []);

  const save = useCallback(async () => {
    if (saving || dirty.size === 0) return;
    const updates: Array<{ namespace: string; key: string; value: unknown }> = [];
    for (const group of groups) {
      for (const entry of group.entries ?? []) {
        const change = dirty.get(dirtyKey(group.id, entry.key));
        if (!change || !isEditable(entry)) continue;
        updates.push({ namespace: group.id, key: entry.key, value: coerceForSave(entry, change.value) });
      }
    }
    if (updates.length === 0) return;

    setSaving(true);
    setSaveError('');
    setSaveNotice('');
    setEntryErrors(new Map());
    try {
      const response = await fetch('/api/config', {
        method: 'PUT',
        headers: {
          'Content-Type': 'application/json',
          Origin: window.location.origin,
          'X-MCS-Request': '1',
        },
        credentials: 'include',
        body: JSON.stringify({ updates }),
      });

      if (response.ok) {
        // Only trust the authoritative view returned by the server.
        const body: unknown = await response.json().catch(() => null);
        const nextGroups = body && typeof body === 'object' ? (body as ConfigResponse).groups : undefined;
        if (Array.isArray(nextGroups)) {
          setGroups(nextGroups);
          setDirty(new Map());
          setEntryErrors(new Map());
        } else {
          await load();
        }
        setSaveNotice(`已保存 ${updates.length} 项配置。`);
        return;
      }

      const body: unknown = await response.json().catch(() => null);
      const message = readMessage(body);
      const perEntry = readEntryErrors(body);
      if (perEntry.size > 0) setEntryErrors(perEntry);
      if (response.status === 409) {
        setSaveError(message || '部分配置项为只读，服务端拒绝写入。');
      } else if (response.status === 400) {
        setSaveError(message || '存在无效的配置值，服务端拒绝写入。');
      } else if (response.status === 503) {
        setSaveError(message || '配置存储暂不可用，请稍后重试。');
      } else {
        setSaveError(message || `保存失败 (HTTP ${response.status})。`);
      }
      // Failure keeps the dirty state so nothing the user typed is lost.
    } catch (err) {
      setSaveError(err instanceof Error ? `网络异常：${err.message}` : '网络异常，保存未完成。');
    } finally {
      setSaving(false);
    }
  }, [dirty, groups, load, saving]);

  const sections = useMemo<RenderNamespace[]>(() => {
    const query = filter.trim().toLowerCase();
    const result: RenderNamespace[] = [];
    for (const group of groups) {
      if (selectedNamespace !== 'all' && group.id !== selectedNamespace) continue;
      const namespaceLabel = group.label || group.id;
      const byHeading = new Map<string, ConfigEntry[]>();
      for (const entry of group.entries ?? []) {
        if (!showReadonly && isReadOnly(entry)) continue;
        if (onlyModified) {
          const isDirty = dirty.has(dirtyKey(group.id, entry.key));
          if (!isDirty && entry.source !== 'override') continue;
        }
        if (query) {
          const haystack = `${group.id} ${namespaceLabel} ${entry.group ?? ''} ${entry.key} ${entry.label ?? ''} ${entry.description ?? ''}`.toLowerCase();
          if (!haystack.includes(query)) continue;
        }
        const heading = entry.group || namespaceLabel;
        const list = byHeading.get(heading);
        if (list) list.push(entry);
        else byHeading.set(heading, [entry]);
      }
      if (byHeading.size > 0) {
        result.push({
          id: group.id,
          label: namespaceLabel,
          sections: Array.from(byHeading, ([heading, entries]) => ({ heading, entries })),
        });
      }
    }
    return result;
  }, [groups, filter, showReadonly, selectedNamespace, onlyModified, dirty]);

  const restartPending = useMemo(
    () =>
      groups.some((group) =>
        (group.entries ?? []).some(
          (entry) => entry.requires_restart === true && entry.source === 'override',
        ),
      ),
    [groups],
  );

  const dirtyCount = dirty.size;

  const renderControl = (namespace: string, entry: ConfigEntry) => {
    const type = entryType(entry);
    const editable = isEditable(entry);
    const disabled = !editable || saving;
    const current = dirty.get(dirtyKey(namespace, entry.key))?.value ?? rawToEditValue(entry);
    const textValue = typeof current === 'boolean' ? '' : current;

    if (type === 'secret') {
      const configured = isSecretConfigured(entry);
      return (
        <div className="mc-input w-full !py-1 flex items-center gap-2 text-[#e5c158]">
          <EyeOff size={12} className="shrink-0" />
          <span className="font-mono-code tracking-widest">{configured ? '••••••••••' : '（未设置）'}</span>
        </div>
      );
    }

    if (type === 'boolean') {
      const checked = current === true || current === 'true';
      return (
        <div className="flex items-center justify-end gap-2">
          <span className="text-xs font-mono-code text-[#a4ad9f]">{checked ? '已启用' : '已禁用'}</span>
          <button
            type="button"
            role="switch"
            aria-label={`${checked ? '禁用' : '启用'} ${entry.key}`}
            aria-checked={checked}
            disabled={disabled}
            onClick={() => updateEntry(namespace, entry, !checked)}
            className={`relative w-14 h-7 border-2 border-black transition-colors ${
              checked ? 'bg-[#447a32]' : 'bg-[#2b3127]'
            } ${disabled ? 'opacity-50 cursor-not-allowed' : 'cursor-pointer hover:brightness-110'}`}
          >
            <span
              className={`absolute top-0.5 w-5 h-5 bg-[#e8ece1] border-2 border-black transition-all ${
                checked ? 'left-7' : 'left-0.5'
              }`}
            />
          </button>
        </div>
      );
    }

    if (entry.size) {
      const { unit, default: defaultSize, min, max } = entry.size;
      return (
        <div className="space-y-1">
          <input
            type="text"
            aria-label={entry.label || entry.key}
            spellCheck={false}
            className="mc-input w-full !py-1 text-right"
            value={textValue}
            disabled={disabled}
            onChange={(event) => updateEntry(namespace, entry, event.target.value)}
          />
          <div className="text-right text-xs font-mono-code text-[#a4ad9f]">
            默认 {defaultSize}{(min != null || max != null) && ` · 范围 ${min ?? '−∞'} ~ ${max ?? '+∞'}`}
            {!disabled && ` · 支持 KB/MB/GB（无单位按 ${unit}）`}
          </div>
        </div>
      );
    }

    if (type === 'integer' || type === 'float') {
      const min = entry.bounds?.min;
      const max = entry.bounds?.max;
      const details = [
        typeof entry.default === 'number' && `默认 ${entry.default}`,
        (min != null || max != null) && `范围 ${min ?? '−∞'} ~ ${max ?? '+∞'}`,
      ].filter(Boolean).join(' · ');
      return (
        <div className="space-y-1">
          <input
            type="number"
            inputMode="decimal"
            aria-label={entry.label || entry.key}
            className="mc-input w-full !py-1 text-right"
            value={textValue}
            min={min ?? undefined}
            max={max ?? undefined}
            step={type === 'integer' ? 1 : 'any'}
            disabled={disabled}
            onChange={(event) => updateEntry(namespace, entry, event.target.value)}
          />
          {details && (
            <div className="text-right text-xs font-mono-code text-[#a4ad9f]">
              {details}
            </div>
          )}
        </div>
      );
    }

    if (type === 'enum') {
      const options = entry.options ?? [];
      return (
        <select
          className="mc-select w-full !py-1"
          value={textValue}
          disabled={disabled}
          onChange={(event) => updateEntry(namespace, entry, event.target.value)}
        >
          {textValue !== '' && !options.includes(textValue) && <option value={textValue}>{textValue}</option>}
          {options.map((option) => (
            <option key={option} value={option}>
              {option}
            </option>
          ))}
        </select>
      );
    }

    // string / path
    return (
      <input
        type="text"
        spellCheck={false}
        className="mc-input w-full !py-1 font-mono-code"
        value={textValue}
        disabled={disabled}
        onChange={(event) => updateEntry(namespace, entry, event.target.value)}
      />
    );
  };

  const renderEntry = (namespace: string, entry: ConfigEntry) => {
    const type = entryType(entry);
    const readOnly = isReadOnly(entry);
    const secret = type === 'secret';
    const change = dirty.get(dirtyKey(namespace, entry.key));
    const entryError = entryErrors.get(entry.key);
    const source = entry.source;

    return (
      <div key={entry.key} className="px-3 py-3 flex flex-col gap-2">
        <div className="flex flex-col md:flex-row md:items-start md:justify-between gap-3">
          <div className="min-w-0 md:flex-1">
            <div className="flex items-center gap-2 flex-wrap">
              <span className="text-[13px] text-[#e8ece1]">{entry.label || entry.key}</span>
              <span className="font-mono-code text-xs text-[#8fdf76] break-all">{entry.key}</span>
            </div>
            {entry.description && (
              <div className="mt-0.5 text-xs leading-relaxed text-[#8e9988]">{entry.description}</div>
            )}
            <div className="mt-1.5 flex items-center gap-1.5 flex-wrap">
              {readOnly && (
                <Badge
                  tone="border-[#5a4a1e] bg-[#241f10] text-[#e5c158]"
                  title={entry.readonly_reason ?? '该配置项为只读'}
                >
                  <Lock size={9} /> 只读
                </Badge>
              )}
              {entry.requires_restart && (
                <Badge tone="border-[#5a4a1e] bg-[#241f10] text-[#e5c158]">
                  <RotateCw size={9} /> 需重启
                </Badge>
              )}
              {entry.env_var && (
                <Badge tone="border-[#2b4a6b] bg-[#121a24] text-[#7fb2e5]">环境变量: {entry.env_var}</Badge>
              )}
              {source === 'override' && (
                <Badge tone="border-[#2d5a2b] bg-[#142614] text-[#7be068]">已修改</Badge>
              )}
              {secret && (
                <Badge
                  tone={
                    isSecretConfigured(entry)
                      ? 'border-[#2d5a2b] bg-[#142614] text-[#7be068]'
                      : 'border-[#3b4238] bg-[#1b1f19] text-[#8e9988]'
                  }
                >
                  {isSecretConfigured(entry) ? '已配置' : '未配置'}
                </Badge>
              )}
              {change && (
                <Badge tone="border-[#6a5320] bg-[#2a2410] text-[#f0d27a]">未保存</Badge>
              )}
            </div>
            {readOnly && entry.readonly_reason && (
              <div className="mt-1 text-xs text-[#e5c158]">只读原因：{entry.readonly_reason}</div>
            )}
          </div>
          <div className="md:w-[45%] md:shrink-0">{renderControl(namespace, entry)}</div>
        </div>
        {entryError && (
          <div className="text-xs text-[#f0b0b0] border border-[#6b2b2b] bg-[#241717] px-2 py-1">
            {entryError}
          </div>
        )}
      </div>
    );
  };

  return (
    <div className="flex flex-col bg-[#242823] text-[#e8ece1]">
        <div className="mc-section-header px-4 py-3">
          <div className="flex items-center gap-2 min-w-0">
            <div className="min-w-0">
              <h2 className="ui-panel-title"><Settings />系统配置</h2>
              <div className="mt-0.5 text-xs font-mono-code text-[#8e9988]">
                全局服务端配置
              </div>
            </div>
          </div>
          <button
            type="button"
            onClick={() => void load()}
            disabled={saving || state === 'loading'}
            className="mc-btn mc-btn-gray ui-btn ui-btn-icon"
            title={saving ? '正在保存配置' : state === 'loading' ? '正在读取配置' : '重新读取配置'}
          >
            <RefreshCw size={14} className={state === 'loading' ? 'animate-spin' : ''} />
          </button>
        </div>

        <div className="mc-toolbar border-t-0 border-x-0 border-b-2 border-black flex-wrap gap-2">
          <div className="relative flex-1 min-w-[200px]">
            <Filter size={12} className="absolute left-2 top-1/2 -translate-y-1/2 text-[#717d6b]" />
            <input
              type="text"
              value={filter}
              onChange={(event) => setFilter(event.target.value)}
              placeholder="过滤配置项（分组 / 键 / 名称 / 描述）…"
              spellCheck={false}
              className="mc-input w-full !pl-7 !py-1"
            />
          </div>
          <label className="flex items-center gap-1.5 text-xs font-mono-code text-[#a4ad9f] cursor-pointer select-none">
            <input
              type="checkbox"
              checked={showReadonly}
              onChange={(event) => setShowReadonly(event.target.checked)}
              className="accent-[#5fd4f0]"
            />
            显示只读项
          </label>
          <label className="flex items-center gap-1.5 text-xs font-mono-code text-[#a4ad9f] cursor-pointer select-none">
            <input
              type="checkbox"
              checked={onlyModified}
              onChange={(event) => setOnlyModified(event.target.checked)}
              className="accent-[#5fd4f0]"
            />
            仅看已修改
          </label>
        </div>

        {/* Namespace Quick Jump Bar */}
        {state === 'ready' && groups.length > 1 && (
          <div className="px-4 py-2 bg-[#1b1f19] border-b-2 border-black flex flex-wrap items-center gap-1.5">
            <button
              type="button"
              onClick={() => setSelectedNamespace('all')}
              className={`px-2.5 py-1 border text-xs font-mono-code transition-colors ${
                selectedNamespace === 'all'
                  ? 'border-[#5fd4f0] bg-[#0f232b] text-[#5fd4f0]'
                  : 'border-black bg-[#14170f] text-[#a4ad9f] hover:text-white'
              }`}
            >
              全部分组（{groups.length}）
            </button>
            {groups.map((g) => (
              <button
                key={g.id}
                type="button"
                onClick={() => setSelectedNamespace(g.id)}
                className={`px-2.5 py-1 border text-xs font-mono-code transition-colors ${
                  selectedNamespace === g.id
                    ? 'border-[#5fd4f0] bg-[#0f232b] text-[#5fd4f0]'
                    : 'border-black bg-[#14170f] text-[#a4ad9f] hover:text-white'
                }`}
              >
                {g.label || g.id}
              </button>
            ))}
          </div>
        )}

        <div className="p-4 space-y-4">
          {state === 'loading' && (
            <div className="flex items-center justify-center gap-2 py-12 text-[13px] font-mono-code text-[#a4ad9f]">
              <RefreshCw size={16} className="animate-spin" /> 正在读取系统配置…
            </div>
          )}

          {state === 'error' && (
            <div className="flex items-start gap-2 border-2 border-[#6b2b2b] bg-[#241717] p-4 text-xs text-[#f0b0b0]">
              <AlertCircle size={16} className="shrink-0 mt-0.5 text-[#ff6b6b]" />
              <div>
                <div>无法读取系统配置：{error}</div>
                <div className="mt-1 text-xs text-[#c79090]">配置接口不可用或尚未接入，未展示任何推测值。</div>
              </div>
            </div>
          )}

          {state === 'ready' && groups.length === 0 && (
            <div className="mc-empty-state py-12">
              后端未返回任何配置分组。
            </div>
          )}

          {state === 'ready' && groups.length > 0 && sections.length === 0 && (
            <div className="mc-empty-state py-12">
              没有匹配的配置项（可能被过滤条件或“显示只读项”开关隐藏）。
            </div>
          )}

          {state === 'ready' &&
            sections.map((namespace) => (
              <section key={namespace.id} className="border-2 border-black bg-[#1b1f19]">
                <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black flex items-center gap-2">
                  <span className="w-2 h-2 bg-[#e5c158] inline-block shrink-0" />
                  <span className="font-semibold text-[13px] text-[#f0f4ea]">{namespace.label}</span>
                  <span className="text-xs font-mono-code text-[#717d6b]">{namespace.id}</span>
                </div>
                {namespace.sections.map((section) => (
                  <div key={section.heading}>
                    <div className="bg-[#14170f] px-3 py-1 border-b border-[#2a3124] font-semibold text-[13px] text-[#e5c158]">
                      {section.heading}
                    </div>
                    <div className="divide-y divide-[#2a3124]">
                      {section.entries.map((entry) => renderEntry(namespace.id, entry))}
                    </div>
                  </div>
                ))}
              </section>
            ))}
        </div>

        <div className="sticky bottom-0 z-10 border-t-2 border-black bg-[#171a15] px-4 py-2.5 space-y-2 shadow-[0_-4px_12px_rgba(0,0,0,0.45)]">
          {restartPending && (
            <div className="flex items-center gap-2 border border-[#5a4a1e] bg-[#241f10] px-2 py-1.5 text-xs text-[#e5c158]">
              <Info size={12} className="shrink-0" />
              部分配置需要重启服务后生效。
            </div>
          )}

          {saveError && (
            <div className="flex items-start gap-2 border border-[#6b2b2b] bg-[#241717] px-2 py-1.5 text-xs text-[#f0b0b0]">
              <AlertCircle size={12} className="shrink-0 mt-0.5 text-[#ff6b6b]" />
              <span>{saveError}</span>
            </div>
          )}

          {saveNotice && !saveError && (
            <div className="flex items-center gap-2 border border-[#2d5a2b] bg-[#142614] px-2 py-1.5 text-xs text-[#7be068]">
              <CheckCircle2 size={12} className="shrink-0" />
              {saveNotice}
            </div>
          )}

          <div className="flex items-center justify-between gap-2">
            <div className="text-xs font-mono-code text-[#8e9988]">
              {dirtyCount > 0 ? `已修改 ${dirtyCount} 项（未保存）` : '没有未保存的修改'}
            </div>
            <div className="flex items-center gap-2">
              <button
                type="button"
                onClick={() => {
                  setDirty(new Map());
                  setEntryErrors(new Map());
                  setSaveError('');
                }}
                disabled={dirtyCount === 0 || saving}
                title={saving ? '正在保存中' : dirtyCount === 0 ? '没有未保存的修改' : '撤销所有未保存的修改'}
                className="mc-btn mc-btn-gray ui-btn"
              >
                撤销
              </button>
              <button
                type="button"
                onClick={() => void save()}
                disabled={dirtyCount === 0 || saving}
                title={saving ? '正在保存中' : dirtyCount === 0 ? '没有未保存的修改' : `保存 ${dirtyCount} 项配置修改`}
                className="mc-btn mc-btn-green ui-btn"
              >
                {saving ? <RefreshCw size={12} className="animate-spin" /> : <Save size={12} />}
                {saving ? '保存中…' : '保存'}
              </button>
            </div>
          </div>
        </div>
    </div>
  );
};
