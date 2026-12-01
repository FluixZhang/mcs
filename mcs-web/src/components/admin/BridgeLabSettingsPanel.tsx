import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertTriangle,
  CheckCircle2,
  ChevronRight,
  Database,
  HardDrive,
  Loader2,
  RefreshCw,
  Save,
  Settings,
  Trash2,
} from 'lucide-react';
import { WorkspaceDialog } from '../workspace/WorkspaceDialog';
import {
  DEFAULT_LAB_CONFIG,
  cleanupLabStorage,
  cleanupPolicyLabels,
  formatBytes,
  loaderName,
  readLabConfig,
  readLabStorage,
  updateLabConfig,
  type CleanupRequest,
  type LabConfig,
  type LabStorage,
  type SeedCleanupPolicy,
} from './bridgeValidation';

function formatTime(ms: number | null | undefined): string {
  if (!ms || !Number.isFinite(ms)) return '—';
  return new Date(ms).toLocaleString('zh-CN', { hour12: false });
}

function ConfigSwitch({
  label,
  hint,
  checked,
  disabled,
  onChange,
}: {
  label: string;
  hint?: string;
  checked: boolean;
  disabled?: boolean;
  onChange: (next: boolean) => void;
}) {
  return (
    <div className="px-3 py-2.5 flex items-center justify-between gap-3">
      <div className="min-w-0">
        <div className="text-xs font-semibold text-[#e8ece1]">{label}</div>
        {hint && <div className="text-[11px] font-mono-code text-[#8e9988] mt-0.5">{hint}</div>}
      </div>
      <div className="flex items-center gap-2 shrink-0">
        <span className="text-[11px] font-mono-code text-[#a4ad9f]">{checked ? '已启用' : '已禁用'}</span>
        <button
          type="button"
          role="switch"
          aria-checked={checked}
          aria-label={label}
          disabled={disabled}
          onClick={() => onChange(!checked)}
          className={`relative w-12 h-6 border-2 border-black transition-colors ${
            checked ? 'bg-[#447a32]' : 'bg-[#2b3127]'
          } ${disabled ? 'opacity-50 cursor-not-allowed' : 'cursor-pointer hover:brightness-110'}`}
        >
          <span
            className={`absolute top-0.5 w-4 h-4 bg-[#e8ece1] border-2 border-black transition-all ${
              checked ? 'left-6' : 'left-0.5'
            }`}
          />
        </button>
      </div>
    </div>
  );
}

type ConfirmCleanup = {
  title: string;
  description: string;
  request: CleanupRequest;
};

export function BridgeLabSettingsPanel({
  onChanged,
  onOpenCache,
  hasLiveJob = false,
}: {
  onChanged?: () => void;
  onOpenCache?: () => void;
  hasLiveJob?: boolean;
}) {
  const [config, setConfig] = useState<LabConfig | null>(null);
  const [draft, setDraft] = useState<LabConfig>(DEFAULT_LAB_CONFIG);
  const [storage, setStorage] = useState<LabStorage | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [cleaning, setCleaning] = useState(false);
  const [confirm, setConfirm] = useState<ConfirmCleanup | null>(null);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [storageTab, setStorageTab] = useState<'work_dirs' | 'seeds' | 'runtimes'>('seeds');
  const abortRef = useRef<AbortController | null>(null);

  const loadAll = useCallback(async () => {
    abortRef.current?.abort();
    const ctrl = new AbortController();
    abortRef.current = ctrl;
    setLoading(true);
    setError('');
    try {
      const [cfg, stor] = await Promise.all([
        readLabConfig(ctrl.signal),
        readLabStorage(ctrl.signal),
      ]);
      if (ctrl.signal.aborted) return;
      setConfig(cfg);
      setDraft(cfg);
      setStorage(stor);
    } catch (e) {
      if (!ctrl.signal.aborted) setError((e as Error).message || '读取验证环境信息失败');
    } finally {
      if (!ctrl.signal.aborted) setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadAll();
    return () => abortRef.current?.abort();
  }, [loadAll]);

  const dirty = useMemo(() => {
    if (!config) return false;
    return (Object.keys(DEFAULT_LAB_CONFIG) as (keyof LabConfig)[]).some(
      key => config[key] !== draft[key],
    );
  }, [config, draft]);

  const handleSave = async () => {
    if (!dirty || saving) return;
    setSaving(true);
    setError('');
    setNotice('');
    try {
      const updated = await updateLabConfig(draft);
      setConfig(updated);
      setDraft(updated);
      setNotice('已保存验证环境默认配置。');
      onChanged?.();
    } catch (e) {
      setError(`保存配置失败：${(e as Error).message}`);
    } finally {
      setSaving(false);
    }
  };

  const handleConfirmCleanup = async () => {
    if (!confirm || cleaning) return;
    setCleaning(true);
    setError('');
    setNotice('');
    try {
      const result = await cleanupLabStorage(confirm.request);
      setStorage(result.storage);
      setConfirm(null);
      const parts = [
        result.removed_seeds > 0 && `${result.removed_seeds} 个 Seed`,
        result.removed_work_dirs > 0 && `${result.removed_work_dirs} 个工作目录`,
        result.removed_runtimes > 0 && `${result.removed_runtimes} 个 Java 运行时`,
      ].filter(Boolean);
      setNotice(
        `清理完成${parts.length ? `：移除 ${parts.join('、')}` : ''}，释放 ${formatBytes(result.freed_bytes)}。`,
      );
      onChanged?.();
    } catch (e) {
      setError(`清理失败：${(e as Error).message}`);
    } finally {
      setCleaning(false);
    }
  };

  const disabled = loading || saving || cleaning;
  const cleanupDisabledReason = hasLiveJob
    ? '存在进行中的验证或自动匹配任务，请等待完成后清理'
    : disabled
      ? '正在执行操作，请稍候'
      : '';

  return (
    <div className="p-4 space-y-4" data-testid="bridge-lab-settings">
      {/* Top Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2 text-xs font-mono-code text-[#a4ad9f]">
          <HardDrive size={14} className="text-[#5fd4f0]" />
          <span>测试实例与验证存储管理</span>
          {storage && (
            <span className="text-[#717d6b]">
              · 磁盘可用 {formatBytes(storage.filesystem.available_bytes)} / {formatBytes(storage.filesystem.total_bytes)}
            </span>
          )}
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {onOpenCache && (
            <button
              type="button"
              className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
              onClick={onOpenCache}
            >
              <Database size={12} /> 基础缓存
            </button>
          )}
          <button
            type="button"
            className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
            disabled={disabled}
            title={disabled ? '正在加载或执行操作，请稍候' : '刷新配置与存储统计'}
            onClick={() => void loadAll()}
          >
            <RefreshCw size={12} className={loading ? 'animate-spin' : ''} /> 刷新
          </button>
          <button
            type="button"
            className="mc-btn mc-btn-red ui-btn ui-btn-sm"
            disabled={disabled || hasLiveJob || !storage || storage.total_lab_unique_bytes === 0}
            title={
              cleanupDisabledReason ||
              (!storage || storage.total_lab_unique_bytes === 0 ? '当前没有可清理的验证环境数据' : '清空全部验证环境测试实例与缓存')
            }
            onClick={() =>
              setConfirm({
                title: '清空全部验证环境？',
                description: `将移除全部 Seed (${storage?.seeds.count ?? 0})、临时工作目录 (${storage?.work_dirs.count ?? 0}) 与 Lab Java 运行时 (${storage?.runtimes.count ?? 0})，预计释放 ${formatBytes(storage?.total_lab_unique_bytes)}。不影响已验证兼容性记录与游戏实例。`,
                request: { scope: 'all_lab' },
              })
            }
          >
            <Trash2 size={12} /> 清空全部测试实例
          </button>
        </div>
      </div>

      {notice && (
        <div role="status" className="border-2 border-black bg-[#142614] px-3 py-2 flex items-center gap-2 text-xs font-mono-code text-[#7be068]">
          <CheckCircle2 size={14} className="shrink-0 text-[#7be068]" />
          <span>{notice}</span>
        </div>
      )}
      {error && !confirm && (
        <div role="alert" className="border-2 border-[#6b2828] bg-[#2a1414] px-3 py-2 flex items-center gap-2 text-xs font-mono-code text-[#ff7373]">
          <AlertTriangle size={14} className="shrink-0 text-[#ff7373]" />
          <span>{error}</span>
        </div>
      )}

      {loading && !storage ? (
        <div className="flex items-center justify-center gap-2 py-12 text-xs font-mono-code text-[#8e9988]">
          <Loader2 size={15} className="animate-spin text-[#5fd4f0]" /> 正在读取验证环境配置与磁盘占用…
        </div>
      ) : (
        <>
          {/* KPI Strip matching FoundationCacheSection */}
          {storage && (
            <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-3">
              <div className="border-2 border-black bg-[#1b1f19] p-3">
                <div className="text-[11px] font-mono-code text-[#8e9988]">验证环境独占占用</div>
                <div className="mt-1 text-lg font-bold font-mono-code text-[#e8ece1] tabular-nums">
                  {formatBytes(storage.total_lab_unique_bytes)}
                </div>
                <div className="mt-0.5 text-[11px] font-mono-code text-[#7f8a78]">
                  日志索引 {formatBytes(storage.journal_bytes)} · 候选库 {storage.candidates.count} 个
                </div>
              </div>
              <div className="border-2 border-black bg-[#1b1f19] p-3">
                <div className="text-[11px] font-mono-code text-[#8e9988]">Seed 测试实例</div>
                <div className="mt-1 text-lg font-bold font-mono-code text-[#e8ece1] tabular-nums">
                  {storage.seeds.count} 个
                </div>
                <div className="mt-0.5 text-[11px] font-mono-code text-[#7f8a78]">
                  独占 {formatBytes(storage.seeds.unique_bytes)} · 共享 {formatBytes(storage.seeds.shared_bytes)}
                </div>
              </div>
              <div className="border-2 border-black bg-[#1b1f19] p-3">
                <div className="text-[11px] font-mono-code text-[#8e9988]">临时工作目录</div>
                <div className="mt-1 text-lg font-bold font-mono-code text-[#e5c158] tabular-nums">
                  {storage.work_dirs.count} 个 · {formatBytes(storage.work_dirs.total_bytes)}
                </div>
                <div className="mt-0.5 text-[11px] font-mono-code text-[#7f8a78]">
                  失败保留 {storage.work_dirs.retained_count} · 孤立 {storage.work_dirs.orphaned_count}
                </div>
              </div>
              <div className="border-2 border-black bg-[#1b1f19] p-3">
                <div className="text-[11px] font-mono-code text-[#8e9988]">Lab Java 运行时</div>
                <div className="mt-1 text-lg font-bold font-mono-code text-[#6cdbf0] tabular-nums">
                  {storage.runtimes.count} 个 · {formatBytes(storage.runtimes.total_bytes)}
                </div>
                <div className="mt-0.5 text-[11px] font-mono-code text-[#7f8a78]">
                  策略：{cleanupPolicyLabels[draft.seed_cleanup_policy]}
                </div>
              </div>
            </div>
          )}

          {/* Lab Default Config Card */}
          <section aria-label="验证环境默认配置" className="border-2 border-black bg-[#1b1f19]">
            <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2">
                <Settings size={14} className="text-[#e5c158]" />
                <h3 className="ui-panel-title">验证与清理策略</h3>
              </div>
              <div className="flex items-center gap-2">
                {dirty && (
                  <button
                    type="button"
                    className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                    disabled={disabled}
                    onClick={() => config && setDraft(config)}
                  >
                    撤销
                  </button>
                )}
                <button
                  type="button"
                  className="mc-btn mc-btn-green ui-btn ui-btn-sm"
                  disabled={!dirty || disabled}
                  title={disabled ? '正在执行操作，请稍候' : !dirty ? '当前配置未修改' : '保存验证环境默认配置'}
                  onClick={() => void handleSave()}
                >
                  {saving ? <Loader2 size={12} className="animate-spin" /> : <Save size={12} />}
                  <span>{saving ? '保存中…' : '保存配置'}</span>
                </button>
              </div>
            </div>

            <div className="divide-y divide-[#242b20]">
              <ConfigSwitch
                label="默认启用小版本乐观匹配"
                hint="自动匹配按小版本系列仅实测首尾构建，一致时中间版本记为乐观兼容"
                checked={Boolean(draft.ultra_optimistic_match_default) || draft.optimistic_minor_match_default}
                disabled={disabled || Boolean(draft.ultra_optimistic_match_default)}
                onChange={v => setDraft(prev => ({ ...prev, optimistic_minor_match_default: v }))}
              />
              <ConfigSwitch
                label="默认启用更乐观匹配"
                hint="整条线路仅用最新版 JAR 实测最新与最旧版本，通过后替换中间已有通过关联为最新版乐观关联（失败与未验证除外）"
                checked={Boolean(draft.ultra_optimistic_match_default)}
                disabled={disabled}
                onChange={v =>
                  setDraft(prev => ({
                    ...prev,
                    ultra_optimistic_match_default: v,
                    optimistic_minor_match_default: v ? true : prev.optimistic_minor_match_default,
                  }))
                }
              />
              <ConfigSwitch
                label="默认遇未匹配版本时停止当前线路"
                hint="降低全量批量验证无效尝试"
                checked={draft.stop_on_unmatched_default}
                disabled={disabled}
                onChange={v => setDraft(prev => ({ ...prev, stop_on_unmatched_default: v }))}
              />
              <ConfigSwitch
                label="验证失败时保留临时工作目录"
                hint="便于排查崩溃现场（受下方最大保留数限制）"
                checked={draft.retain_failed_work_dir}
                disabled={disabled}
                onChange={v => setDraft(prev => ({ ...prev, retain_failed_work_dir: v }))}
              />

              <details className="mc-disclosure">
                <summary className="px-3 py-2 text-xs font-mono-code text-[#a4ad9f] hover:text-[#e8ece1] bg-[#171a15]">
                  <ChevronRight size={13} className="mc-disclosure-chevron" />
                  <span>高级策略阈值</span>
                  <span className="ml-auto text-[11px] text-[#7f8a78]">
                    {cleanupPolicyLabels[draft.seed_cleanup_policy]} · 候选 {draft.default_max_candidates} · 保留目录 {draft.max_retained_work_dirs} · Seed {draft.max_retained_seeds === 0 ? '不限' : draft.max_retained_seeds}
                  </span>
                </summary>
                <div className="p-3 grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-3 font-mono-code text-xs border-t border-[#242b20]">
                  <label className="flex flex-col gap-1">
                    <span className="text-[#a4ad9f]">Seed 清理策略</span>
                    <select
                      aria-label="Seed 清理策略"
                      className="mc-select !py-1"
                      value={draft.seed_cleanup_policy}
                      disabled={disabled}
                      onChange={e =>
                        setDraft(prev => ({ ...prev, seed_cleanup_policy: e.target.value as SeedCleanupPolicy }))
                      }
                    >
                      {(['after_target', 'after_job', 'retain'] as const).map(p => (
                        <option key={p} value={p}>{cleanupPolicyLabels[p]}</option>
                      ))}
                    </select>
                  </label>

                  <label className="flex flex-col gap-1">
                    <span className="text-[#a4ad9f]">默认最大候选数 (1–10)</span>
                    <input
                      type="number"
                      min={1}
                      max={10}
                      className="mc-input !py-1 text-right"
                      value={draft.default_max_candidates}
                      disabled={disabled}
                      onChange={e => {
                        const n = Number(e.target.value);
                        if (Number.isFinite(n)) setDraft(prev => ({ ...prev, default_max_candidates: Math.max(1, Math.min(10, Math.round(n))) }));
                      }}
                    />
                  </label>

                  <label className="flex flex-col gap-1">
                    <span className="text-[#a4ad9f]">最大保留失败目录 (0–50)</span>
                    <input
                      type="number"
                      min={0}
                      max={50}
                      className="mc-input !py-1 text-right"
                      value={draft.max_retained_work_dirs}
                      disabled={disabled}
                      onChange={e => {
                        const n = Number(e.target.value);
                        if (Number.isFinite(n)) setDraft(prev => ({ ...prev, max_retained_work_dirs: Math.max(0, Math.min(50, Math.round(n))) }));
                      }}
                    />
                  </label>

                  <label className="flex flex-col gap-1">
                    <span className="text-[#a4ad9f]">最大保留 Seed (0=不限)</span>
                    <input
                      type="number"
                      min={0}
                      max={500}
                      className="mc-input !py-1 text-right"
                      value={draft.max_retained_seeds}
                      disabled={disabled}
                      onChange={e => {
                        const n = Number(e.target.value);
                        if (Number.isFinite(n)) setDraft(prev => ({ ...prev, max_retained_seeds: Math.max(0, Math.min(500, Math.round(n))) }));
                      }}
                    />
                  </label>
                </div>
              </details>
            </div>
          </section>

          {/* Storage Breakdown Table */}
          {storage && (
            <section aria-label="测试实例与缓存明细" className="border-2 border-black bg-[#1b1f19]">
              <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-1.5 font-mono-code text-xs" role="tablist">
                  {([
                    ['seeds', `Seed 实例 (${storage.seeds.count})`],
                    ['work_dirs', `临时目录 (${storage.work_dirs.count})`],
                    ['runtimes', `Java 运行时 (${storage.runtimes.count})`],
                  ] as const).map(([key, label]) => (
                    <button
                      key={key}
                      type="button"
                      role="tab"
                      aria-selected={storageTab === key}
                      onClick={() => setStorageTab(key)}
                      className={`border px-2.5 py-1 transition-colors ${
                        storageTab === key
                          ? 'border-[#e5c158] bg-[#242016] text-[#e5c158]'
                          : 'border-black bg-[#121510] text-[#a4ad9f] hover:text-white'
                      }`}
                    >
                      {label}
                    </button>
                  ))}
                </div>

                <div className="flex items-center gap-2">
                  {storageTab === 'seeds' && (
                    <button
                      type="button"
                      className="mc-btn mc-btn-red ui-btn ui-btn-sm"
                      disabled={disabled || hasLiveJob || storage.seeds.count === 0}
                      title={cleanupDisabledReason || (storage.seeds.count === 0 ? '当前没有可清理的 Seed 实例' : '清理全部 Seed 测试实例')}
                      onClick={() =>
                        setConfirm({
                          title: '清理全部 Seed 测试实例？',
                          description: `将删除 ${storage.seeds.count} 个 Seed 目录（独占 ${formatBytes(storage.seeds.unique_bytes)}），共享依赖保留在基础缓存中。`,
                          request: { scope: 'seeds' },
                        })
                      }
                    >
                      <Trash2 size={11} /> 清理全部 Seed
                    </button>
                  )}
                  {storageTab === 'work_dirs' && (
                    <button
                      type="button"
                      className="mc-btn mc-btn-red ui-btn ui-btn-sm"
                      disabled={disabled || hasLiveJob || storage.work_dirs.count === 0}
                      title={cleanupDisabledReason || (storage.work_dirs.count === 0 ? '当前没有可清理的临时工作目录' : '清理全部临时工作目录')}
                      onClick={() =>
                        setConfirm({
                          title: '清理全部临时工作目录？',
                          description: `将删除 ${storage.work_dirs.count} 个临时目录，释放约 ${formatBytes(storage.work_dirs.total_bytes)}。`,
                          request: { scope: 'work_dirs' },
                        })
                      }
                    >
                      <Trash2 size={11} /> 清理全部临时目录
                    </button>
                  )}
                  {storageTab === 'runtimes' && (
                    <button
                      type="button"
                      className="mc-btn mc-btn-red ui-btn ui-btn-sm"
                      disabled={disabled || hasLiveJob || storage.runtimes.count === 0}
                      title={cleanupDisabledReason || (storage.runtimes.count === 0 ? '当前没有可清理的 Lab Java 运行时' : '清理全部 Lab Java 运行时')}
                      onClick={() =>
                        setConfirm({
                          title: '清理 Lab Java 运行时？',
                          description: `将删除 ${storage.runtimes.count} 个验证专用 Java 运行时，释放约 ${formatBytes(storage.runtimes.total_bytes)}。下次验证将按需重新下载。`,
                          request: { scope: 'runtimes' },
                        })
                      }
                    >
                      <Trash2 size={11} /> 清理全部运行时
                    </button>
                  )}
                </div>
              </div>

              <div className="overflow-x-auto">
                {storageTab === 'seeds' && (
                  storage.seeds.items.length ? (
                    <table className="w-full text-left text-xs font-mono-code">
                      <thead className="bg-[#14170f] text-[#a4ad9f] border-b border-[#2a3124]">
                        <tr>
                          <th className="px-3 py-2">目标版本</th>
                          <th className="px-3 py-2 text-right">独占占用</th>
                          <th className="px-3 py-2 text-right">逻辑大小</th>
                          <th className="px-3 py-2 text-right">更新时间</th>
                          <th className="px-3 py-2 text-right">操作</th>
                        </tr>
                      </thead>
                      <tbody className="divide-y divide-[#242b20]">
                        {storage.seeds.items.map(seed => (
                          <tr key={`${seed.mc_version}:${seed.loader}:${seed.loader_version}`} className="hover:bg-[#20261e]">
                            <td className="px-3 py-2 text-[#e8ece1]">
                              MC {seed.mc_version} · {loaderName(seed.loader)} {seed.loader_version}
                            </td>
                            <td className="px-3 py-2 text-right text-[#cad8c2] tabular-nums">
                              {formatBytes(seed.unique_bytes)}
                            </td>
                            <td className="px-3 py-2 text-right text-[#8e9988] tabular-nums">
                              {formatBytes(seed.logical_bytes)}
                            </td>
                            <td className="px-3 py-2 text-right text-[#8e9988] tabular-nums">
                              {formatTime(seed.modified_at_ms)}
                            </td>
                            <td className="px-3 py-2 text-right">
                              <button
                                type="button"
                                disabled={disabled || hasLiveJob}
                                title={cleanupDisabledReason || '删除此 Seed 测试实例'}
                                className="mc-btn mc-btn-red ui-btn ui-btn-sm"
                                onClick={() =>
                                  setConfirm({
                                    title: '删除该 Seed 测试实例？',
                                    description: `MC ${seed.mc_version} · ${loaderName(seed.loader)} ${seed.loader_version}（独占 ${formatBytes(seed.unique_bytes)}）`,
                                    request: {
                                      scope: 'selected_seeds',
                                      targets: [{
                                        mc_version: seed.mc_version,
                                        loader: seed.loader,
                                        loader_version: seed.loader_version,
                                      }],
                                    },
                                  })
                                }
                              >
                                <Trash2 size={11} /> 删除
                              </button>
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  ) : (
                    <div className="mc-empty-state py-8">当前无残留 Seed 测试实例。</div>
                  )
                )}

                {storageTab === 'work_dirs' && (
                  storage.work_dirs.items.length ? (
                    <table className="w-full text-left text-xs font-mono-code">
                      <thead className="bg-[#14170f] text-[#a4ad9f] border-b border-[#2a3124]">
                        <tr>
                          <th className="px-3 py-2">目录 / 目标</th>
                          <th className="px-3 py-2">状态</th>
                          <th className="px-3 py-2 text-right">占用</th>
                          <th className="px-3 py-2 text-right">更新时间</th>
                          <th className="px-3 py-2 text-right">操作</th>
                        </tr>
                      </thead>
                      <tbody className="divide-y divide-[#242b20]">
                        {storage.work_dirs.items.map(dir => (
                          <tr key={dir.name} className="hover:bg-[#20261e]">
                            <td className="px-3 py-2">
                              <div className="text-[#e8ece1] break-all">{dir.name}</div>
                              {dir.mc_version && (
                                <div className="text-[11px] text-[#8e9988]">
                                  MC {dir.mc_version} · {loaderName(dir.loader ?? '')} {dir.loader_version ?? ''}
                                  {dir.run_id ? ` · ${dir.run_id}` : ''}
                                </div>
                              )}
                            </td>
                            <td className="px-3 py-2">
                              <span
                                className={`border px-1.5 py-0.5 text-[10px] ${
                                  dir.retained
                                    ? 'border-[#6b5620] bg-[#2a2312] text-[#e5c158]'
                                    : 'border-[#6b2b2b] bg-[#2a1717] text-[#ff8585]'
                                }`}
                              >
                                {dir.retained ? '失败保留' : '孤立残留'}
                              </span>
                            </td>
                            <td className="px-3 py-2 text-right text-[#cad8c2] tabular-nums">
                              {formatBytes(dir.bytes)}
                            </td>
                            <td className="px-3 py-2 text-right text-[#8e9988] tabular-nums">
                              {formatTime(dir.modified_at_ms)}
                            </td>
                            <td className="px-3 py-2 text-right">
                              <button
                                type="button"
                                disabled={disabled || hasLiveJob}
                                title={cleanupDisabledReason || '删除此临时工作目录'}
                                className="mc-btn mc-btn-red ui-btn ui-btn-sm"
                                onClick={() =>
                                  setConfirm({
                                    title: '删除该临时工作目录？',
                                    description: `${dir.name}（${formatBytes(dir.bytes)}）`,
                                    request: { scope: 'selected_work_dirs', work_dir_names: [dir.name] },
                                  })
                                }
                              >
                                <Trash2 size={11} /> 删除
                              </button>
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  ) : (
                    <div className="mc-empty-state py-8">当前无残留临时工作目录。</div>
                  )
                )}

                {storageTab === 'runtimes' && (
                  storage.runtimes.items.length ? (
                    <table className="w-full text-left text-xs font-mono-code">
                      <thead className="bg-[#14170f] text-[#a4ad9f] border-b border-[#2a3124]">
                        <tr>
                          <th className="px-3 py-2">运行时目录</th>
                          <th className="px-3 py-2 text-right">占用</th>
                        </tr>
                      </thead>
                      <tbody className="divide-y divide-[#242b20]">
                        {storage.runtimes.items.map(rt => (
                          <tr key={rt.name} className="hover:bg-[#20261e]">
                            <td className="px-3 py-2 text-[#e8ece1]">{rt.name}</td>
                            <td className="px-3 py-2 text-right text-[#6cdbf0] tabular-nums">
                              {formatBytes(rt.bytes)}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  ) : (
                    <div className="mc-empty-state py-8">暂无 Lab 专用 Java 运行时。</div>
                  )
                )}
              </div>
            </section>
          )}
        </>
      )}

      {confirm && (
        <WorkspaceDialog
          compact
          danger
          title={confirm.title}
          onClose={() => { if (!cleaning) setConfirm(null); }}
          footer={
            <>
              <button
                type="button"
                className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                disabled={cleaning}
                onClick={() => setConfirm(null)}
              >
                取消
              </button>
              <button
                type="button"
                className="mc-btn mc-btn-red ui-btn ui-btn-sm"
                disabled={cleaning}
                onClick={() => void handleConfirmCleanup()}
              >
                {cleaning ? <Loader2 size={12} className="animate-spin" /> : <Trash2 size={12} />}
                <span>{cleaning ? '清理中…' : '确认清理'}</span>
              </button>
            </>
          }
        >
          <p className="text-xs font-mono-code text-[#c7cec2] leading-relaxed">{confirm.description}</p>
          {error && (
            <p role="alert" className="mt-2 text-xs font-mono-code text-[#ff8585]">{error}</p>
          )}
        </WorkspaceDialog>
      )}
    </div>
  );
}
