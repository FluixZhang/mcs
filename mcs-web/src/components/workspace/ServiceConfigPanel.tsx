import React, { useCallback, useEffect, useMemo, useState } from 'react';
import {
  AlertCircle,
  AlertTriangle,
  CheckCircle2,
  EyeOff,
  FileText,
  Filter,
  Info,
  ListTree,
  Loader2,
  Lock,
  RefreshCw,
  RotateCcw,
  RotateCw,
  Save,
  Settings,
  SlidersHorizontal,
  X,
} from 'lucide-react';

/**
 * Per-instance `server.properties` editor.
 *
 * Backend contract (being implemented in parallel):
 *   GET  /api/instances/:id/properties      → PropertiesResponse
 *   PUT  /api/instances/:id/properties      → PropertiesResponse (refresh from it)
 *   GET  /api/instances/:id/properties/raw  → RawProperties
 *   PUT  /api/instances/:id/properties/raw  → RawProperties (+ validated)
 *
 * The panel never fabricates values: it renders exactly the entries the server
 * returns, refreshes from the authoritative save response, and shows the raw
 * editor only as an explicitly-unvalidated escape hatch.
 */

type EntryType = 'bool' | 'int' | 'string' | 'enum';

interface Bounds {
  min: number | null;
  max: number | null;
}

interface SelectOption {
  value: string;
  label: string;
}

/** One schema entry from `GET /api/instances/:id/properties`. */
interface ConfigEntry {
  key: string;
  label: string;
  description: string;
  group: string;
  type: EntryType;
  /** Raw string value, or null when the key is absent from the file. */
  value: string | null;
  default: string | null;
  present: boolean;
  important: boolean;
  sensitive: boolean;
  supported: boolean;
  read_only: boolean;
  unsupported_reason: string | null;
  requires_restart: boolean;
  bounds: Bounds | null;
  options: SelectOption[] | null;
  /** Sensitive-only: whether a value is configured (value itself is never sent). */
  has_value: boolean;
}

interface WidgetSupport {
  supported: boolean;
  reason: string;
}

interface FileInfo {
  exists: boolean;
  size: number;
  modified_ms: number;
}

interface PropertiesResponse {
  instance_id: string;
  mc_version: string;
  widget_support: WidgetSupport;
  file: FileInfo;
  entries: ConfigEntry[];
  unknown_keys: string[];
}

interface RawProperties {
  content: string;
  size: number;
  modified_ms: number;
  line_count: number;
}

type SubTab = 'common' | 'all' | 'raw';

interface ServiceConfigPanelProps {
  /** Selected instance id; changing it reloads everything. */
  instanceId: string;
  /** Backend run state; a transition disables writes (backend also returns 409). */
  serverState?: string;
}

const ENTRY_TYPES: EntryType[] = ['bool', 'int', 'string', 'enum'];

const isEntryType = (value: unknown): value is EntryType =>
  typeof value === 'string' && (ENTRY_TYPES as string[]).includes(value);

/**
 * Chinese headings for the backend's `group` ids. The contract does not carry a
 * group label, so this is a best-effort display map; a group id that already
 * contains Chinese (or is unknown) is shown verbatim rather than mislabelled.
 */
const GROUP_LABELS: Record<string, string> = {
  general: '通用',
  server: '服务器',
  network: '网络',
  connection: '网络',
  world: '世界',
  worldgen: '世界生成',
  gameplay: '游戏玩法',
  game: '游戏玩法',
  performance: '性能',
  security: '安全',
  resource_pack: '资源包',
  resourcepack: '资源包',
  spawn: '出生点',
  player: '玩家',
  chat: '聊天',
  rcon: '远程控制 (RCON)',
  query: '查询 (Query)',
  whitelist: '白名单',
  pvp: 'PvP',
  difficulty: '难度',
  motd: '服务器信息',
  other: '其他',
  misc: '其他',
  advanced: '高级',
};

const hasCJK = (text: string): boolean => /[\u4e00-\u9fff]/.test(text);

function groupLabel(id: string): string {
  if (!id) return '其他';
  if (hasCJK(id)) return id;
  return GROUP_LABELS[id] ?? id;
}

/** Defensive coercion of a single options row (`{value,label}` or a plain string). */
function normalizeOption(raw: unknown): SelectOption | null {
  if (typeof raw === 'string') return { value: raw, label: raw };
  if (!raw || typeof raw !== 'object') return null;
  const record = raw as Record<string, unknown>;
  const value = record.value !== undefined && record.value !== null ? String(record.value) : '';
  if (!value) return null;
  const label = typeof record.label === 'string' && record.label ? record.label : value;
  return { value, label };
}

function normalizeBounds(raw: unknown): Bounds | null {
  if (!raw || typeof raw !== 'object') return null;
  const record = raw as Record<string, unknown>;
  const min = typeof record.min === 'number' && Number.isFinite(record.min) ? record.min : null;
  const max = typeof record.max === 'number' && Number.isFinite(record.max) ? record.max : null;
  if (min === null && max === null) return null;
  return { min, max };
}

/** One schema entry, coerced from the wire shape; null when unusable. */
function normalizeEntry(raw: unknown): ConfigEntry | null {
  if (!raw || typeof raw !== 'object') return null;
  const record = raw as Record<string, unknown>;
  const key = typeof record.key === 'string' ? record.key : '';
  if (!key) return null;
  const options = Array.isArray(record.options)
    ? record.options.map(normalizeOption).filter((option): option is SelectOption => option !== null)
    : null;
  return {
    key,
    label: typeof record.label === 'string' ? record.label : key,
    description: typeof record.description === 'string' ? record.description : '',
    group: typeof record.group === 'string' ? record.group : '',
    type: isEntryType(record.type) ? record.type : 'string',
    value: record.value === null || record.value === undefined ? null : String(record.value),
    default: record.default === null || record.default === undefined ? null : String(record.default),
    present: record.present === true,
    important: record.important === true,
    sensitive: record.sensitive === true,
    supported: record.supported !== false,
    read_only: record.read_only === true || key === 'level-name',
    unsupported_reason:
      typeof record.unsupported_reason === 'string' && record.unsupported_reason
        ? record.unsupported_reason
        : null,
    requires_restart: record.requires_restart === true,
    bounds: normalizeBounds(record.bounds),
    options: options && options.length > 0 ? options : null,
    has_value: record.has_value === true,
  };
}

/** Coerces the `GET`/`PUT` properties response; null when it does not match. */
function normalizeResponse(raw: unknown): PropertiesResponse | null {
  if (!raw || typeof raw !== 'object') return null;
  const record = raw as Record<string, unknown>;
  if (!Array.isArray(record.entries)) return null;
  const support = (record.widget_support ?? {}) as Record<string, unknown>;
  const file = (record.file ?? {}) as Record<string, unknown>;
  const entries = record.entries
    .map(normalizeEntry)
    .filter((entry): entry is ConfigEntry => entry !== null);
  return {
    instance_id: typeof record.instance_id === 'string' ? record.instance_id : '',
    mc_version: typeof record.mc_version === 'string' ? record.mc_version : '',
    widget_support: {
      supported: support.supported === true,
      reason: typeof support.reason === 'string' ? support.reason : '',
    },
    file: {
      exists: file.exists === true,
      size: typeof file.size === 'number' && Number.isFinite(file.size) ? file.size : 0,
      modified_ms:
        typeof file.modified_ms === 'number' && Number.isFinite(file.modified_ms) ? file.modified_ms : 0,
    },
    entries,
    unknown_keys: Array.isArray(record.unknown_keys)
      ? record.unknown_keys.filter((key): key is string => typeof key === 'string')
      : [],
  };
}

function normalizeRaw(raw: unknown): RawProperties | null {
  if (!raw || typeof raw !== 'object') return null;
  const record = raw as Record<string, unknown>;
  if (typeof record.content !== 'string') return null;
  const content = record.content;
  return {
    content,
    size:
      typeof record.size === 'number' && Number.isFinite(record.size)
        ? record.size
        : new TextEncoder().encode(content).length,
    modified_ms:
      typeof record.modified_ms === 'number' && Number.isFinite(record.modified_ms) ? record.modified_ms : 0,
    line_count:
      typeof record.line_count === 'number' && Number.isFinite(record.line_count)
        ? record.line_count
        : content.split('\n').length,
  };
}

function readMessage(body: unknown): string | null {
  if (body && typeof body === 'object') {
    const record = body as Record<string, unknown>;
    if (typeof record.message === 'string' && record.message.trim()) return record.message;
    if (typeof record.error === 'string' && record.error.trim()) return record.error;
    if (typeof record.detail === 'string' && record.detail.trim()) return record.detail;
  }
  return null;
}

/**
 * Best-effort extraction of per-key error messages from a 400 body. Accepts the
 * common shapes the backend may use: `errors: [{key,message}]`, `errors: {key:msg}`
 * or a single top-level `{key,message}`.
 */
function readEntryErrors(body: unknown): Map<string, string> {
  const errors = new Map<string, string>();
  if (!body || typeof body !== 'object') return errors;
  const record = body as Record<string, unknown>;
  const add = (key: unknown, message: unknown) => {
    if (typeof key !== 'string' || !key) return;
    const text = typeof message === 'string' && message.trim() ? message : '服务端拒绝该值';
    errors.set(key, text);
  };
  const list = record.errors ?? record.details;
  if (Array.isArray(list)) {
    for (const item of list) {
      if (item && typeof item === 'object') {
        const entry = item as Record<string, unknown>;
        add(entry.key, entry.message ?? entry.error ?? entry.reason);
      }
    }
  } else if (list && typeof list === 'object') {
    for (const [key, value] of Object.entries(list as Record<string, unknown>)) {
      add(key, value);
    }
  }
  if (typeof record.key === 'string') add(record.key, record.message);
  return errors;
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return '—';
  if (bytes < 1024) return `${bytes} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${kb.toFixed(1)} KB`;
  return `${(kb / 1024).toFixed(2)} MB`;
}

function formatTime(ms: number): string {
  if (!ms) return '未知';
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) return '未知';
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(
    date.getHours(),
  )}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

interface BadgeProps {
  tone: string;
  title?: string;
  children: React.ReactNode;
}

const Badge: React.FC<BadgeProps> = ({ tone, title, children }) => (
  <span
    title={title}
    className={`inline-flex items-center gap-1 px-1.5 py-0.5 border text-[9px] font-mono-code leading-none ${tone}`}
  >
    {children}
  </span>
);

type LoadState = 'loading' | 'ready' | 'error';

export const ServiceConfigPanel: React.FC<ServiceConfigPanelProps> = ({ instanceId, serverState }) => {
  const [state, setState] = useState<LoadState>('loading');
  const [data, setData] = useState<PropertiesResponse | null>(null);
  const [error, setError] = useState('');
  const [tab, setTab] = useState<SubTab>('common');
  const [filter, setFilter] = useState('');
  const [dirty, setDirty] = useState<Map<string, string>>(new Map());
  const [entryErrors, setEntryErrors] = useState<Map<string, string>>(new Map());
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState('');
  const [saveNotice, setSaveNotice] = useState('');

  const [raw, setRaw] = useState<RawProperties | null>(null);
  const [rawContent, setRawContent] = useState('');
  const [rawLoading, setRawLoading] = useState(false);
  const [rawError, setRawError] = useState('');
  const [rawNotice, setRawNotice] = useState('');
  const [rawSaveError, setRawSaveError] = useState('');
  const [rawSaving, setRawSaving] = useState(false);
  const [confirmRawSave, setConfirmRawSave] = useState(false);

  const transitioning = serverState === 'STARTING' || serverState === 'STOPPING';
  const widgetSupported = data?.widget_support.supported ?? false;

  // Reset all state whenever the instance changes.
  useEffect(() => {
    setState('loading');
    setData(null);
    setError('');
    setTab('common');
    setFilter('');
    setDirty(new Map());
    setEntryErrors(new Map());
    setSaving(false);
    setSaveError('');
    setSaveNotice('');
    setRaw(null);
    setRawContent('');
    setRawLoading(false);
    setRawError('');
    setRawNotice('');
    setRawSaveError('');
    setRawSaving(false);
    setConfirmRawSave(false);
  }, [instanceId]);

  const load = useCallback(
    async (options?: { keepTab?: boolean }) => {
      if (!instanceId) return;
      setState('loading');
      setError('');
      try {
        const response = await fetch(`/api/instances/${encodeURIComponent(instanceId)}/properties`, {
          method: 'GET',
          headers: { Accept: 'application/json' },
          credentials: 'include',
        });
        if (!response.ok) {
          const body = await response.json().catch(() => null);
          throw new Error(readMessage(body) || `HTTP ${response.status}`);
        }
        const body: unknown = await response.json().catch(() => null);
        const parsed = normalizeResponse(body);
        if (!parsed) throw new Error('服务端返回的配置数据格式无法识别');
        setData(parsed);
        setDirty(new Map());
        setEntryErrors(new Map());
        setSaveError('');
        setSaveNotice('');
        if (!options?.keepTab) setTab(parsed.widget_support.supported ? 'common' : 'raw');
        setState('ready');
      } catch (err) {
        setData(null);
        setError(err instanceof Error ? err.message : '无法获取实例服务配置');
        setState('error');
      }
    },
    [instanceId],
  );

  useEffect(() => {
    void load();
  }, [load]);

  const loadRaw = useCallback(async () => {
    if (!instanceId) return;
    setRawLoading(true);
    setRawError('');
    setRawNotice('');
    try {
      const response = await fetch(
        `/api/instances/${encodeURIComponent(instanceId)}/properties/raw`,
        { method: 'GET', headers: { Accept: 'application/json' }, credentials: 'include' },
      );
      if (!response.ok) {
        const body = await response.json().catch(() => null);
        throw new Error(readMessage(body) || `HTTP ${response.status}`);
      }
      const body: unknown = await response.json().catch(() => null);
      const parsed = normalizeRaw(body);
      if (!parsed) throw new Error('服务端返回的原始文件格式无法识别');
      setRaw(parsed);
      setRawContent(parsed.content);
    } catch (err) {
      setRawError(err instanceof Error ? err.message : '无法读取 server.properties');
    } finally {
      setRawLoading(false);
    }
  }, [instanceId]);

  // Lazily fetch the raw file the first time the 原始文件 tab is shown.
  useEffect(() => {
    if (tab === 'raw' && state === 'ready' && raw === null && !rawLoading && !rawError) {
      void loadRaw();
    }
  }, [tab, state, raw, rawLoading, rawError, loadRaw]);

  const entryByKey = useMemo(() => {
    const map = new Map<string, ConfigEntry>();
    for (const entry of data?.entries ?? []) map.set(entry.key, entry);
    return map;
  }, [data]);

  const commonEntries = useMemo(
    () => (data?.entries ?? []).filter((entry) => entry.important),
    [data],
  );

  const groups = useMemo(() => {
    const query = filter.trim().toLowerCase();
    const byGroup = new Map<string, ConfigEntry[]>();
    for (const entry of data?.entries ?? []) {
      if (query) {
        const haystack = `${entry.key} ${entry.label} ${entry.description}`.toLowerCase();
        if (!haystack.includes(query)) continue;
      }
      const group = entry.group || 'other';
      const list = byGroup.get(group);
      if (list) list.push(entry);
      else byGroup.set(group, [entry]);
    }
    return Array.from(byGroup, ([id, entries]) => ({ id, label: groupLabel(id), entries }));
  }, [data, filter]);

  const updateEntry = useCallback((entry: ConfigEntry, rawValue: string) => {
    setDirty((prev) => {
      const next = new Map(prev);
      const unchanged = entry.sensitive
        ? rawValue === ''
        : entry.value === null
          ? rawValue === ''
          : String(entry.value) === rawValue;
      if (unchanged) next.delete(entry.key);
      else next.set(entry.key, rawValue);
      return next;
    });
    setEntryErrors((prev) => {
      if (!prev.has(entry.key)) return prev;
      const next = new Map(prev);
      next.delete(entry.key);
      return next;
    });
  }, []);

  const resetDirty = useCallback(() => {
    setDirty(new Map());
    setEntryErrors(new Map());
    setSaveError('');
  }, []);

  const save = useCallback(async () => {
    if (saving || dirty.size === 0) return;
    const updates: Record<string, string> = {};
    for (const [key, value] of dirty) {
      const entry = entryByKey.get(key);
      if (!entry || !entry.supported || entry.read_only) continue;
      updates[key] = value;
    }
    const count = Object.keys(updates).length;
    if (count === 0) return;

    setSaving(true);
    setSaveError('');
    setSaveNotice('');
    setEntryErrors(new Map());
    try {
      const response = await fetch(`/api/instances/${encodeURIComponent(instanceId)}/properties`, {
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
        // Never assume the write took effect: refresh from the authoritative body.
        const body: unknown = await response.json().catch(() => null);
        const parsed = normalizeResponse(body);
        if (parsed) {
          setData(parsed);
          setDirty(new Map());
          setEntryErrors(new Map());
        } else {
          await load({ keepTab: true });
        }
        setSaveNotice(`已保存 ${count} 项配置。`);
        return;
      }

      const body: unknown = await response.json().catch(() => null);
      const message = readMessage(body);
      const perEntry = readEntryErrors(body);
      if (perEntry.size > 0) setEntryErrors(perEntry);
      if (response.status === 409) {
        setSaveError(message || '实例正在启动或停止，暂时无法保存配置，请稍后重试。');
      } else if (response.status === 400) {
        setSaveError(message || '存在无效的配置值，服务端已拒绝写入（详见下方各行提示）。');
      } else {
        setSaveError(message || `保存失败（HTTP ${response.status}）。`);
      }
      // Failure keeps the dirty state so nothing typed is lost.
    } catch (err) {
      setSaveError(err instanceof Error ? `网络异常：${err.message}` : '网络异常，保存未完成。');
    } finally {
      setSaving(false);
    }
  }, [dirty, entryByKey, instanceId, load, saving]);

  const saveRaw = useCallback(async () => {
    if (rawSaving) return;
    setRawSaving(true);
    setRawSaveError('');
    try {
      const response = await fetch(
        `/api/instances/${encodeURIComponent(instanceId)}/properties/raw`,
        {
          method: 'PUT',
          headers: {
            'Content-Type': 'application/json',
            Origin: window.location.origin,
            'X-MCS-Request': '1',
          },
          credentials: 'include',
          body: JSON.stringify({ content: rawContent }),
        },
      );

      if (response.ok) {
        const body: unknown = await response.json().catch(() => null);
        const parsed = normalizeRaw(body);
        if (parsed) {
          setRaw(parsed);
          setRawContent(parsed.content);
        } else {
          await loadRaw();
        }
        const validated = body && typeof body === 'object' ? (body as Record<string, unknown>).validated : undefined;
        setConfirmRawSave(false);
        setRawNotice(
          validated === false
            ? '已写入 server.properties（已检查格式和固定世界名称；其他已知字段将在启动前校验）。'
            : '已保存 server.properties。',
        );
        return;
      }

      const body: unknown = await response.json().catch(() => null);
      const message = readMessage(body);
      if (response.status === 409) {
        setRawSaveError(message || '实例正在启动或停止，暂时无法写入文件，请稍后重试。');
      } else if (response.status === 400) {
        setRawSaveError(message || '文件内容无效，服务端已拒绝写入。');
      } else {
        setRawSaveError(message || `保存失败（HTTP ${response.status}）。`);
      }
    } catch (err) {
      setRawSaveError(err instanceof Error ? `网络异常：${err.message}` : '网络异常，保存未完成。');
    } finally {
      setRawSaving(false);
    }
  }, [instanceId, loadRaw, rawContent, rawSaving]);

  const restartPending = useMemo(
    () => Array.from(dirty.keys()).some((key) => entryByKey.get(key)?.requires_restart === true),
    [dirty, entryByKey],
  );

  const renderControl = (entry: ConfigEntry) => {
    const editable = entry.supported && !entry.read_only && !saving && !transitioning;
    const value = dirty.get(entry.key) ?? (entry.value ?? '');

    if (entry.sensitive) {
      return (
        <div className="space-y-1">
          <div className="mc-input w-full !py-1 flex items-center gap-2 text-[11px] text-[#e5c158]">
            <EyeOff size={12} className="shrink-0" />
            <span className="font-mono-code tracking-widest">
              {entry.has_value ? '••••••••••' : '（未设置）'}
            </span>
          </div>
          <input
            type="password"
            autoComplete="new-password"
            spellCheck={false}
            placeholder="输入新值（留空则不修改）"
            className="mc-input w-full !py-1 text-[11px] font-mono-code"
            value={value}
            disabled={!editable}
            onChange={(event) => updateEntry(entry, event.target.value)}
          />
        </div>
      );
    }

    if (entry.type === 'bool') {
      const checked = value === 'true';
      return (
        <div className="flex items-center justify-end gap-2">
          <span className="text-[10px] font-mono-code text-[#a4ad9f]">{checked ? '已启用' : '已禁用'}</span>
          <button
            type="button"
            role="switch"
            aria-checked={checked}
            aria-label={entry.label || entry.key}
            disabled={!editable}
            onClick={() => updateEntry(entry, checked ? 'false' : 'true')}
            className={`relative w-14 h-7 border-2 border-black transition-colors ${
              checked ? 'bg-[#447a32]' : 'bg-[#2b3127]'
            } ${!editable ? 'opacity-50 cursor-not-allowed' : 'cursor-pointer hover:brightness-110'}`}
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

    if (entry.type === 'int') {
      const min = entry.bounds?.min ?? undefined;
      const max = entry.bounds?.max ?? undefined;
      return (
        <div className="space-y-1">
          <input
            type="number"
            inputMode="numeric"
            className="mc-input w-full !py-1 text-[11px] text-right"
            value={value}
            min={min}
            max={max}
            step={1}
            disabled={!editable}
            onChange={(event) => updateEntry(entry, event.target.value)}
          />
          {(min !== undefined || max !== undefined) && (
            <div className="text-right text-[9px] font-mono-code text-[#717d6b]">
              范围 {min ?? '−∞'} ~ {max ?? '+∞'}
            </div>
          )}
        </div>
      );
    }

    if (entry.type === 'enum') {
      const options = entry.options ?? [];
      const known = options.some((option) => option.value === value);
      return (
        <select
          className="mc-select w-full !py-1 text-[11px]"
          value={value}
          disabled={!editable}
          onChange={(event) => updateEntry(entry, event.target.value)}
        >
          {!known && <option value={value}>{value || '（未设置）'}</option>}
          {options.map((option) => (
            <option key={option.value} value={option.value}>
              {option.label}
            </option>
          ))}
        </select>
      );
    }

    return (
      <input
        type="text"
        spellCheck={false}
        className="mc-input w-full !py-1 text-[11px] font-mono-code"
        value={value}
        disabled={!editable}
        onChange={(event) => updateEntry(entry, event.target.value)}
      />
    );
  };

  const renderEntry = (entry: ConfigEntry) => {
    const changed = dirty.has(entry.key);
    const entryError = entryErrors.get(entry.key);
    const value = dirty.get(entry.key) ?? (entry.value ?? '');
    const equalsDefault =
      entry.default !== null && entry.default !== undefined && value === String(entry.default);
    const controlWidth = entry.key === 'motd' ? 'md:w-[68%]' : 'md:w-[45%]';

    return (
      <div
        key={entry.key}
        className={`px-3 py-3 flex flex-col gap-2 border-l-4 ${
          entry.supported ? 'border-transparent' : 'border-[#5a4a1e] bg-[#1c1c15]'
        }`}
      >
        <div className="flex flex-col md:flex-row md:items-start md:justify-between gap-3">
          <div className="min-w-0 md:flex-1">
            <div className="flex items-center gap-2 flex-wrap">
              <span className={`text-[12px] ${entry.supported ? 'text-[#e8ece1]' : 'text-[#8e9988]'}`}>
                {entry.label || entry.key}
              </span>
              <span className="font-mono-code text-[10px] text-[#8fdf76] break-all">{entry.key}</span>
              {entry.requires_restart && !entry.read_only && (
                <Badge tone="border-[#5a4a1e] bg-[#241f10] text-[#e5c158]" title="修改后需重启服务生效">
                  <RotateCw size={9} /> 需重启
                </Badge>
              )}
              {equalsDefault && (
                <Badge tone="border-[#3b4238] bg-[#1b1f19] text-[#8e9988]" title="当前值与默认值相同">
                  默认值
                </Badge>
              )}
              {changed && <Badge tone="border-[#6a5320] bg-[#2a2410] text-[#f0d27a]">未保存</Badge>}
              {entry.sensitive && (
                <Badge tone="border-[#5a4a1e] bg-[#241f10] text-[#e5c158]">敏感</Badge>
              )}
              {(!entry.supported || entry.read_only) && (
                <Badge tone="border-[#5a4a1e] bg-[#241f10] text-[#e5c158]">
                  <Lock size={9} /> {entry.read_only ? '固定值' : '不可编辑'}
                </Badge>
              )}
            </div>
            {entry.description && (
              <div className="mt-0.5 text-[10px] leading-relaxed text-[#8e9988]">{entry.description}</div>
            )}
            {!entry.supported && entry.unsupported_reason && (
              <div className="mt-1 flex items-center gap-1 text-[10px] text-[#e5c158]">
                <Lock size={10} className="shrink-0" />
                <span>{entry.unsupported_reason}</span>
              </div>
            )}
            {!entry.present && (
              <div className="mt-1 text-[10px] italic text-[#a4ad9f]">文件中未包含（使用默认值）</div>
            )}
            {entry.sensitive && (
              <div className="mt-1 text-[10px] text-[#8e9988]">
                敏感项：当前值不会明文显示，留空表示保持文件中的现有值。
              </div>
            )}
          </div>
          <div className={`md:shrink-0 ${controlWidth}`}>{renderControl(entry)}</div>
        </div>
        {entryError && (
          <div className="text-[10px] text-[#f0b0b0] border border-[#6b2b2b] bg-[#241717] px-2 py-1">
            {entryError}
          </div>
        )}
      </div>
    );
  };

  const subTabs: Array<{ id: SubTab; label: string; icon: typeof Settings }> = [
    { id: 'common', label: '常用配置', icon: SlidersHorizontal },
    { id: 'all', label: '全部配置', icon: ListTree },
    { id: 'raw', label: '原始文件', icon: FileText },
  ];

  const rawLineCount = rawContent ? rawContent.split('\n').length : 0;
  const rawByteCount = new TextEncoder().encode(rawContent).length;
  const rawDirty = raw !== null && rawContent !== raw.content;

  return (
    <div className="mc-panel flex flex-col w-full" data-testid="service-config-panel">
      {/* Header */}
      <div className="mc-section-header px-4 py-3 flex-wrap">
        <div className="flex items-center gap-2 min-w-0">
          <Settings size={16} className="shrink-0 text-[#e5c158]" />
          <div className="min-w-0">
            <div className="mc-section-title text-xs">服务配置 · server.properties</div>
            <div className="text-[10px] font-mono-code text-[#8e9988] flex items-center gap-2 flex-wrap">
              {data ? (
                <>
                  <span>MC 版本 {data.mc_version || '未知'}</span>
                  <span>·</span>
                  <span>
                    {data.file.exists
                      ? `${formatBytes(data.file.size)} · 修改于 ${formatTime(data.file.modified_ms)}`
                      : '文件不存在（保存后创建）'}
                  </span>
                </>
              ) : (
                <span>实例级服务端配置（非系统配置）</span>
              )}
            </div>
          </div>
        </div>
        <button
          type="button"
          onClick={() => {
            void load({ keepTab: true });
            if (tab === 'raw') void loadRaw();
          }}
          disabled={state === 'loading' || saving || rawLoading}
          className="mc-btn mc-btn-gray shrink-0 !p-1.5 disabled:opacity-50 disabled:cursor-not-allowed"
          title="重新从服务端读取"
        >
          <RefreshCw size={14} className={state === 'loading' ? 'animate-spin' : ''} />
        </button>
      </div>

      {/* Sub-tab bar */}
      <div className="border-b-2 border-black bg-[#1b1f19] px-3 flex gap-1 overflow-x-auto mc-scrollbar shrink-0">
        {subTabs.map((subTab) => {
          const Icon = subTab.icon;
          const disabled = state !== 'ready' || (!widgetSupported && subTab.id !== 'raw');
          const isActive = tab === subTab.id;
          return (
            <button
              key={subTab.id}
              type="button"
              disabled={disabled}
              title={disabled && !widgetSupported && subTab.id !== 'raw' ? '当前 MC 版本不支持可视化配置' : undefined}
              onClick={() => {
                if (disabled) return;
                setTab(subTab.id);
              }}
              className={`px-4 py-2 text-[11px] font-mono-code flex items-center gap-2 border-b-2 transition-all whitespace-nowrap ${
                disabled
                  ? 'border-transparent text-[#5f6958] cursor-not-allowed'
                  : isActive
                    ? 'border-[#55ff55] bg-[#242823] text-white font-bold cursor-pointer'
                    : 'border-transparent text-[#8e9988] hover:text-[#d3d9ce] hover:bg-[#20241e] cursor-pointer'
              }`}
            >
              <Icon size={13} className={isActive && !disabled ? 'text-[#e5c158]' : 'text-[#7d8679]'} />
              <span>{subTab.label}</span>
            </button>
          );
        })}
      </div>

      <div className="p-4 space-y-4">
        {state === 'loading' && (
          <div className="flex items-center justify-center gap-2 py-12 text-[11px] font-mono-code text-[#a4ad9f]">
            <RefreshCw size={16} className="animate-spin" /> 正在读取实例服务配置…
          </div>
        )}

        {state === 'error' && (
          <div className="flex items-start gap-2 border-2 border-[#6b2b2b] bg-[#241717] p-4 text-xs text-[#f0b0b0]">
            <AlertCircle size={16} className="shrink-0 mt-0.5 text-[#ff6b6b]" />
            <div>
              <div>无法读取实例服务配置：{error}</div>
              <div className="mt-1 text-[10px] text-[#c79090]">
                配置接口不可用或尚未接入，未展示任何推测值。
              </div>
              <button
                type="button"
                onClick={() => void load()}
                className="mc-btn mc-btn-gray !text-[10px] !px-3 !py-1.5 mt-2"
              >
                重试
              </button>
            </div>
          </div>
        )}

        {state === 'ready' && data && (
          <>
            {/* Unsupported-version banner */}
            {!widgetSupported && (
              <div className="border-2 border-black bg-[#241f10] p-3 flex items-start gap-2 text-[11px] text-[#e5c158]">
                <AlertTriangle size={15} className="shrink-0 mt-0.5" />
                <div>
                  <div className="font-pixel text-[10px] mb-1">当前实例不支持可视化配置</div>
                  <div className="font-mono-code leading-relaxed text-[10px]">
                    按配置项编辑仅支持 Minecraft 1.7.10 及以上版本；当前实例版本为{' '}
                    <span className="text-[#f0d27a]">{data.mc_version || '未知'}</span>。
                    {data.widget_support.reason ? ` 原因：${data.widget_support.reason}` : ''}
                  </div>
                  <div className="mt-1 text-[10px] text-[#a4ad9f]">
                    请在「原始文件」标签页直接编辑 server.properties。
                  </div>
                </div>
              </div>
            )}

            {/* 常用配置 */}
            {tab === 'common' && widgetSupported && (
              <section className="border-2 border-black bg-[#1b1f19]">
                <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black flex items-center gap-2">
                  <SlidersHorizontal size={13} className="text-[#55ff55]" />
                  <span className="font-pixel text-[11px] text-[#f0f4ea]">常用配置</span>
                  <span className="text-[9px] font-mono-code text-[#717d6b]">
                    共 {commonEntries.length} 项重要配置
                  </span>
                </div>
                {commonEntries.length > 0 ? (
                  <div className="divide-y divide-[#2a3124]">{commonEntries.map(renderEntry)}</div>
                ) : (
                  <div className="px-3 py-8 text-center text-[11px] font-mono-code italic text-[#717d6b]">
                    该版本没有标记为常用的配置项，请在「全部配置」中查看。
                  </div>
                )}
              </section>
            )}

            {/* 全部配置 */}
            {tab === 'all' && widgetSupported && (
              <>
                <div className="mc-toolbar border-2 border-black">
                  <div className="relative flex-1 min-w-[200px]">
                    <Filter size={12} className="absolute left-2 top-1/2 -translate-y-1/2 text-[#717d6b]" />
                    <input
                      type="text"
                      value={filter}
                      onChange={(event) => setFilter(event.target.value)}
                      placeholder="过滤配置项（键 / 名称 / 描述）…"
                      spellCheck={false}
                      className="mc-input w-full !pl-7 !py-1 text-[11px]"
                    />
                  </div>
                  <span className="text-[10px] font-mono-code text-[#8e9988]">
                    共 {data.entries.length} 项 · 显示 {groups.reduce((sum, group) => sum + group.entries.length, 0)} 项
                  </span>
                </div>

                {groups.length > 0 ? (
                  groups.map((group) => (
                    <section key={group.id} className="border-2 border-black bg-[#1b1f19]">
                      <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black flex items-center gap-2">
                        <span className="w-2 h-2 bg-[#55ff55] inline-block shrink-0" />
                        <span className="font-pixel text-[11px] text-[#f0f4ea]">{group.label}</span>
                        <span className="text-[9px] font-mono-code text-[#717d6b]">
                          {group.entries.length} 项
                        </span>
                      </div>
                      <div className="divide-y divide-[#2a3124]">{group.entries.map(renderEntry)}</div>
                    </section>
                  ))
                ) : (
                  <div className="py-12 text-center text-[11px] font-mono-code italic text-[#717d6b]">
                    没有匹配的配置项（可能被过滤条件隐藏）。
                  </div>
                )}

                {/* Unknown keys */}
                {data.unknown_keys.length > 0 && (
                  <section className="border-2 border-black bg-[#1b1f19]">
                    <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black flex items-center gap-2">
                      <span className="w-2 h-2 bg-[#e5c158] inline-block shrink-0" />
                      <span className="font-pixel text-[11px] text-[#e5c158]">未知配置项</span>
                      <span className="text-[9px] font-mono-code text-[#717d6b]">
                        {data.unknown_keys.length} 项
                      </span>
                    </div>
                    <div className="px-3 py-3">
                      <p className="text-[10px] font-mono-code leading-relaxed text-[#8e9988] mb-2">
                        这些选项暂不支持表单编辑，请切换到「原始文件」。
                      </p>
                      <div className="flex flex-wrap gap-1.5">
                        {data.unknown_keys.map((key) => (
                          <span
                            key={key}
                            className="font-mono-code text-[10px] border border-[#3b4238] bg-[#121411] text-[#cdd6c6] px-1.5 py-0.5"
                          >
                            {key}
                          </span>
                        ))}
                      </div>
                    </div>
                  </section>
                )}
              </>
            )}

            {/* 原始文件 */}
            {tab === 'raw' && (
              <section className="border-2 border-black bg-[#1b1f19]">
                <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black flex items-center justify-between gap-2 flex-wrap">
                  <div className="flex items-center gap-2">
                    <FileText size={13} className="text-[#55ff55]" />
                    <span className="font-pixel text-[11px] text-[#f0f4ea]">原始文件</span>
                    <span className="text-[9px] font-mono-code text-[#717d6b]">server.properties</span>
                  </div>
                  <div className="flex items-center gap-2">
                    <span className="text-[10px] font-mono-code text-[#8e9988]">
                      {rawLineCount} 行 · {formatBytes(rawByteCount)}
                      {raw && rawContent !== raw.content ? ' · 已修改' : ''}
                    </span>
                    <button
                      type="button"
                      onClick={() => void loadRaw()}
                      disabled={rawLoading || rawSaving}
                      className="mc-btn mc-btn-gray !text-[9px] !px-2.5 !py-1 flex items-center gap-1.5 disabled:opacity-50"
                    >
                      {rawLoading ? <Loader2 size={11} className="animate-spin" /> : <RefreshCw size={11} />}
                      重新加载
                    </button>
                    <button
                      type="button"
                      onClick={() => {
                        setRawSaveError('');
                        setConfirmRawSave(true);
                      }}
                      disabled={rawLoading || rawSaving || transitioning}
                      className="mc-btn mc-btn-green !text-[9px] !px-2.5 !py-1 flex items-center gap-1.5 disabled:opacity-50"
                    >
                      {rawSaving ? <Loader2 size={11} className="animate-spin" /> : <Save size={11} />}
                      保存
                    </button>
                  </div>
                </div>

                <div className="px-3 py-2 border-b border-[#2a3124] text-[10px] font-mono-code text-[#e5c158] flex items-start gap-1.5">
                  <AlertTriangle size={12} className="shrink-0 mt-0.5" />
                  <span>
                    原始编辑仅检查基本格式和固定的 level-name=world；其他已知字段在启动前检查类型和范围，未收录的模组配置项允许保留。
                  </span>
                </div>

                {rawNotice && (
                  <div className="mx-3 mt-2 flex items-center gap-2 border border-[#2f5623] bg-[#16220f] px-2 py-1.5 text-[10px] text-[#55ff55]">
                    <CheckCircle2 size={12} className="shrink-0" />
                    {rawNotice}
                  </div>
                )}

                {rawError ? (
                  <div className="px-3 py-4 text-[11px] font-mono-code text-[#f0b0b0] flex items-center gap-2">
                    <AlertCircle size={14} className="text-[#ff6b6b]" /> 读取失败：{rawError}
                  </div>
                ) : rawLoading && raw === null ? (
                  <div className="px-3 py-8 flex items-center justify-center gap-2 text-[11px] font-mono-code text-[#8e9988]">
                    <Loader2 size={14} className="animate-spin" /> 正在读取 server.properties…
                  </div>
                ) : (
                  <textarea
                    value={rawContent}
                    onChange={(event) => setRawContent(event.target.value)}
                    spellCheck={false}
                    wrap="off"
                    className="mc-input mc-scrollbar w-full font-mono-code text-[12px] leading-relaxed resize-y min-h-[50vh]"
                    aria-label="server.properties 原始内容"
                  />
                )}
              </section>
            )}
          </>
        )}
      </div>

      {/* Widget footer: dirty tracking + save/reset (widget tabs only) */}
      {state === 'ready' && widgetSupported && tab !== 'raw' && (
        <div className="border-t-2 border-black bg-[#171a15] px-3 py-2 space-y-2">
          {transitioning && (
            <div className="flex items-center gap-2 border border-[#5a4a1e] bg-[#241f10] px-2 py-1.5 text-[10px] text-[#e5c158]">
              <Info size={12} className="shrink-0" />
              实例正在{serverState === 'STARTING' ? '启动' : '停止'}中，配置暂不可写入。
            </div>
          )}
          {restartPending && (
            <div className="flex items-center gap-2 border border-[#5a4a1e] bg-[#241f10] px-2 py-1.5 text-[10px] text-[#e5c158]">
              <Info size={12} className="shrink-0" />
              部分修改需要重启服务后生效。
            </div>
          )}
          {saveError && (
            <div className="flex items-start gap-2 border border-[#6b2b2b] bg-[#241717] px-2 py-1.5 text-[10px] text-[#f0b0b0]">
              <AlertCircle size={12} className="shrink-0 mt-0.5 text-[#ff6b6b]" />
              <span>{saveError}</span>
            </div>
          )}
          {saveNotice && !saveError && (
            <div className="flex items-center gap-2 border border-[#2f5623] bg-[#16220f] px-2 py-1.5 text-[10px] text-[#55ff55]">
              <CheckCircle2 size={12} className="shrink-0" />
              {saveNotice}
            </div>
          )}
          <div className="flex items-center justify-between gap-2">
            <div className="text-[10px] font-mono-code text-[#8e9988]">
              {dirty.size > 0 ? `已修改 ${dirty.size} 项（未保存）` : '没有未保存的修改'}
            </div>
            <div className="flex items-center gap-2">
              <button
                type="button"
                onClick={resetDirty}
                disabled={dirty.size === 0 || saving}
                className="mc-btn mc-btn-gray !text-[10px] !px-3 !py-1.5 flex items-center gap-1.5"
              >
                <RotateCcw size={12} /> 重置
              </button>
              <button
                type="button"
                onClick={() => void save()}
                disabled={dirty.size === 0 || saving || transitioning}
                className="mc-btn mc-btn-green !text-[10px] !px-3 !py-1.5 flex items-center gap-1.5"
              >
                {saving ? <Loader2 size={12} className="animate-spin" /> : <Save size={12} />}
                {saving ? '保存中…' : '保存'}
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Raw-save confirmation */}
      {confirmRawSave && (
        <div className="mc-dialog-overlay">
          <div
            role="dialog"
            aria-modal="true"
            aria-label="确认保存原始文件"
            onClick={(event) => event.stopPropagation()}
            className="mc-dialog-surface mc-dialog-compact"
          >
            <div className="mc-dialog-header">
              <div className="flex items-center gap-2 min-w-0">
                <AlertTriangle size={16} className="text-[#e5c158] shrink-0" />
                <span className="mc-dialog-title">确认保存原始文件？</span>
              </div>
              <button
                type="button"
                onClick={() => setConfirmRawSave(false)}
                disabled={rawSaving}
                aria-label="关闭"
                className="mc-btn mc-btn-gray shrink-0 !p-1.5 disabled:opacity-50"
              >
                <X size={16} />
              </button>
            </div>
            <div className="mc-dialog-body space-y-3">
              <p className="text-xs text-[#b8c2b3] font-mono-code leading-relaxed">
                原始编辑不进行完整 schema 校验，但 level-name 只能缺省或为 world。其他已知配置会在启动前校验，请确认后再写入。
              </p>
              {!rawDirty && (
                <div className="text-[10px] text-[#e5c158] border border-[#5a4a1e] bg-[#241f10] px-2 py-1">
                  内容与当前文件相同（未修改），仍会覆盖写入。
                </div>
              )}
              {rawSaveError && (
                <div className="flex items-start gap-2 border border-[#6b2b2b] bg-[#241717] px-2 py-1.5 text-[10px] text-[#f0b0b0]">
                  <AlertCircle size={12} className="shrink-0 mt-0.5 text-[#ff6b6b]" />
                  <span>{rawSaveError}</span>
                </div>
              )}
            </div>
            <div className="mc-dialog-footer">
              <button
                type="button"
                onClick={() => setConfirmRawSave(false)}
                disabled={rawSaving}
                className="mc-btn mc-btn-gray py-2 px-4 text-xs"
              >
                取消
              </button>
              <button
                type="button"
                onClick={() => void saveRaw()}
                disabled={rawSaving}
                className="mc-btn mc-btn-red py-2 px-4 text-xs"
              >
                {rawSaving ? '保存中…' : '确认保存'}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
};
