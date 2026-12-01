import { useState } from 'react';
import { ExternalLink, Play } from 'lucide-react';
import { WorkspaceDialog } from '../workspace/WorkspaceDialog';
import {
  DEFAULT_LAB_CONFIG,
  LOADER_IDS,
  cleanupPolicyLabels,
  loaderName,
  scopeLabels,
  type AutoMatchRequest,
  type AutoMatchScope,
  type CatalogTarget,
  type LabConfig,
  type LoaderId,
  type SeedCleanupPolicy,
} from './bridgeValidation';

export type AutoMatchPreset = {
  scope: AutoMatchScope;
  mc_version?: string;
  loader?: string;
  loader_version?: string;
};

function SwitchRow({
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
    <div className="flex items-center justify-between gap-3 border border-[#2a3124] bg-[#151813] px-3 py-2">
      <div className="min-w-0">
        <div className="text-xs font-semibold text-[#e8ece1]">{label}</div>
        {hint && <div className="text-[11px] text-[#8e9988] mt-0.5">{hint}</div>}
      </div>
      <button
        type="button"
        role="switch"
        aria-checked={checked}
        aria-label={label}
        disabled={disabled}
        onClick={() => onChange(!checked)}
        className={`relative shrink-0 w-12 h-6 border-2 border-black transition-colors ${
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
  );
}

export function AutoMatchConfigDialog({
  preset,
  mcVersions,
  targets,
  labConfig,
  busy,
  error,
  onClose,
  onSubmit,
}: {
  preset: AutoMatchPreset;
  mcVersions: string[];
  targets?: CatalogTarget[];
  labConfig?: LabConfig;
  busy: boolean;
  error: string;
  onClose: () => void;
  onSubmit: (request: AutoMatchRequest) => void;
}) {
  const defaults = labConfig ?? DEFAULT_LAB_CONFIG;
  const allowScopeChange = preset.scope === 'all' || preset.scope === 'mc';

  const initialMc = preset.mc_version ?? mcVersions[0] ?? '';
  const initialLoaders: LoaderId[] =
    preset.loader && LOADER_IDS.includes(preset.loader as LoaderId)
      ? [preset.loader as LoaderId]
      : [...LOADER_IDS];

  const hasSyncedTargets = (
    targetScope: AutoMatchScope,
    targetMc: string,
    loaderList: readonly string[],
  ) => {
    if (!targets) return true;
    if (targetScope === 'all') return targets.some(t => t.available);
    if (targetScope === 'mc') {
      return targets.some(
        t => t.available && t.mc_version === targetMc && loaderList.includes(t.loader),
      );
    }
    if (targetScope === 'line') {
      return targets.some(
        t => t.available && t.mc_version === targetMc && t.loader === preset.loader,
      );
    }
    return true;
  };

  const [scope, setScope] = useState<AutoMatchScope>(preset.scope);
  const [mcVersion, setMcVersion] = useState(initialMc);
  const [selectedLoaders, setSelectedLoaders] = useState<LoaderId[]>(initialLoaders);
  const [optimisticMinor, setOptimisticMinor] = useState(defaults.optimistic_minor_match_default);
  const [ultraOptimistic, setUltraOptimistic] = useState(Boolean(defaults.ultra_optimistic_match_default));
  const [stopOnUnmatched, setStopOnUnmatched] = useState(defaults.stop_on_unmatched_default);
  const [reverifyOptimistic, setReverifyOptimistic] = useState(false);
  const [syncCatalogFirst, setSyncCatalogFirst] = useState(
    () =>
      preset.scope === 'all' ||
      !hasSyncedTargets(preset.scope, initialMc, initialLoaders),
  );
  const [cleanupPolicy, setCleanupPolicy] = useState<SeedCleanupPolicy>(defaults.seed_cleanup_policy);
  const [maxCandidates, setMaxCandidates] = useState(defaults.default_max_candidates);

  const isBuild = scope === 'build';
  const isMultiLoader = scope === 'all' || scope === 'mc';
  const missingCatalogForSelection =
    !isBuild && !hasSyncedTargets(scope, preset.mc_version ?? mcVersion, selectedLoaders);

  const handleScopeChange = (nextScope: AutoMatchScope) => {
    setScope(nextScope);
    if (
      nextScope === 'all' ||
      !hasSyncedTargets(nextScope, mcVersion, selectedLoaders)
    ) {
      setSyncCatalogFirst(true);
    }
  };

  const handleMcChange = (nextMc: string) => {
    setMcVersion(nextMc);
    if (!hasSyncedTargets(scope, nextMc, selectedLoaders)) {
      setSyncCatalogFirst(true);
    }
  };

  const toggleLoader = (id: LoaderId) => {
    setSelectedLoaders(prev => {
      const next = prev.includes(id)
        ? prev.length > 1
          ? prev.filter(item => item !== id)
          : prev
        : [...prev, id];
      if (!hasSyncedTargets(scope, mcVersion, next)) {
        setSyncCatalogFirst(true);
      }
      return next;
    });
  };

  const canSubmit =
    !busy &&
    (scope === 'all' || Boolean(mcVersion)) &&
    (!isMultiLoader || selectedLoaders.length > 0);

  const handleLaunch = () => {
    if (!canSubmit) return;
    if (scope === 'build') {
      onSubmit({
        scope: 'build',
        mc_version: preset.mc_version ?? mcVersion,
        loader: preset.loader,
        loader_version: preset.loader_version,
        max_candidates: maxCandidates,
        seed_cleanup_policy: cleanupPolicy,
      });
      return;
    }
    if (scope === 'line') {
      onSubmit({
        scope: 'line',
        mc_version: preset.mc_version ?? mcVersion,
        loader: preset.loader,
        stop_on_unmatched: stopOnUnmatched,
        optimistic_minor_match: ultraOptimistic || optimisticMinor,
        ultra_optimistic_match: ultraOptimistic,
        reverify_optimistic: reverifyOptimistic,
        sync_catalog_first: syncCatalogFirst,
        max_candidates: maxCandidates,
        seed_cleanup_policy: cleanupPolicy,
      });
      return;
    }
    const loaderPatch =
      selectedLoaders.length === LOADER_IDS.length
        ? {}
        : { loaders: selectedLoaders };
    if (scope === 'mc') {
      onSubmit({
        scope: 'mc',
        mc_version: mcVersion,
        ...loaderPatch,
        stop_on_unmatched: stopOnUnmatched,
        optimistic_minor_match: ultraOptimistic || optimisticMinor,
        ultra_optimistic_match: ultraOptimistic,
        reverify_optimistic: reverifyOptimistic,
        sync_catalog_first: syncCatalogFirst,
        max_candidates: maxCandidates,
        seed_cleanup_policy: cleanupPolicy,
      });
      return;
    }
    onSubmit({
      scope: 'all',
      ...loaderPatch,
      stop_on_unmatched: stopOnUnmatched,
      optimistic_minor_match: ultraOptimistic || optimisticMinor,
      ultra_optimistic_match: ultraOptimistic,
      reverify_optimistic: reverifyOptimistic,
      sync_catalog_first: syncCatalogFirst,
      max_candidates: maxCandidates,
      seed_cleanup_policy: cleanupPolicy,
    });
  };

  const targetSummary =
    scope === 'all'
      ? `全部受支持 MC (≥ 1.20 · 共 ${mcVersions.length} 个)`
      : scope === 'mc'
        ? `MC ${mcVersion}`
        : scope === 'line'
          ? `MC ${preset.mc_version ?? mcVersion} · ${loaderName(preset.loader ?? '')}`
          : `MC ${preset.mc_version ?? mcVersion} · ${loaderName(preset.loader ?? '')} ${preset.loader_version ?? ''}`;

  return (
    <WorkspaceDialog
      title="自动匹配 Bridge"
      onClose={() => { if (!busy) onClose(); }}
      footer={
        <>
          <button type="button" className="mc-btn mc-btn-gray ui-btn" disabled={busy} onClick={onClose}>
            取消
          </button>
          <button
            type="button"
            className="mc-btn mc-btn-green ui-btn"
            disabled={!canSubmit}
            onClick={handleLaunch}
          >
            <Play size={13} />
            <span>{busy ? '正在提交…' : '开始匹配'}</span>
          </button>
        </>
      }
    >
      <div className="space-y-3 font-mono-code text-xs">
        {/* Target / Scope Summary */}
        <div className="border border-black bg-[#151813] p-3 space-y-2.5">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="text-[#8e9988]">匹配范围</span>
            <span className="border border-[#356329] bg-[#1a2b16] px-2 py-0.5 text-[#8fdf76] font-semibold">
              {targetSummary}
            </span>
          </div>

          {allowScopeChange && (
            <div className="flex flex-wrap items-center gap-1.5">
              {(['all', 'mc'] as const).map(item => (
                <button
                  key={item}
                  type="button"
                  disabled={busy}
                  onClick={() => handleScopeChange(item)}
                  className={`border px-2.5 py-1 text-xs transition-colors ${
                    scope === item
                      ? 'border-[#5fd4f0] bg-[#0f232b] text-[#5fd4f0]'
                      : 'border-black bg-[#11140f] text-[#a4ad9f] hover:text-white'
                  }`}
                >
                  {scopeLabels[item]}
                </button>
              ))}
              {scope === 'mc' && (
                <select
                  aria-label="目标 MC 版本"
                  className="mc-select !py-1 min-w-[128px]"
                  value={mcVersion}
                  disabled={busy || !mcVersions.length}
                  onChange={e => handleMcChange(e.target.value)}
                >
                  {mcVersions.map(v => (
                    <option key={v} value={v}>MC {v}</option>
                  ))}
                </select>
              )}
            </div>
          )}

          {isMultiLoader && (
            <div className="flex flex-wrap items-center gap-2 pt-1 border-t border-[#242b20]">
              <span className="text-[#8e9988]">加载器</span>
              {LOADER_IDS.map(id => {
                const active = selectedLoaders.includes(id);
                return (
                  <button
                    key={id}
                    type="button"
                    aria-pressed={active}
                    disabled={busy}
                    onClick={() => toggleLoader(id)}
                    className={`border px-2 py-0.5 text-[11px] transition-colors ${
                      active
                        ? 'border-[#5fd4f0] bg-[#0f232b] text-[#5fd4f0]'
                        : 'border-[#2a3124] bg-[#11140f] text-[#7f8a78] hover:text-white'
                    }`}
                  >
                    {loaderName(id)}
                  </button>
                );
              })}
            </div>
          )}
        </div>

        {/* Execution Switches */}
        {!isBuild && (
          <div className="space-y-2">
            <SwitchRow
              label="小版本乐观匹配"
              hint="仅实测每系列首尾构建；一致时中间补丁版标记为乐观兼容"
              checked={ultraOptimistic || optimisticMinor}
              disabled={busy || ultraOptimistic}
              onChange={setOptimisticMinor}
            />
            <SwitchRow
              label="更乐观匹配（整条线路首尾验证 + 替换中间已有关联）"
              hint="仅用最新版 JAR 实测线路最新与最旧版本；双端通过时将中间所有已有通过关联替换为最新版乐观关联（失败与未验证除外）；任一端失败时按二分重试"
              checked={ultraOptimistic}
              disabled={busy}
              onChange={next => {
                setUltraOptimistic(next);
                if (next) setOptimisticMinor(true);
              }}
            />
            <SwitchRow
              label="遇未匹配版本时停止当前线路"
              hint="取消后将继续尝试该线路下更早的加载器版本"
              checked={stopOnUnmatched}
              disabled={busy}
              onChange={setStopOnUnmatched}
            />
            <SwitchRow
              label="重新实测已乐观匹配版本"
              hint="对已有乐观推断的目标执行真实启动验证并升级为直接实测"
              checked={reverifyOptimistic}
              disabled={busy}
              onChange={setReverifyOptimistic}
            />
            <SwitchRow
              label="运行前先同步目标目录"
              hint={
                missingCatalogForSelection
                  ? '当前所选版本尚未同步到本地验证目录，启动时将自动先同步目录后再匹配'
                  : '自动拉取最新受支持版本列表后再开始匹配'
              }
              checked={syncCatalogFirst}
              disabled={busy}
              onChange={setSyncCatalogFirst}
            />
          </div>
        )}

        {/* Cleanup Policy & Max Candidates */}
        <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5 border border-[#2a3124] bg-[#151813] p-3">
          <label className="flex flex-col gap-1">
            <span className="text-[#a4ad9f]">测试实例清理策略</span>
            <select
              aria-label="测试实例清理策略"
              className="mc-select !py-1"
              value={cleanupPolicy}
              disabled={busy}
              onChange={e => setCleanupPolicy(e.target.value as SeedCleanupPolicy)}
            >
              {(['after_target', 'after_job', 'retain'] as const).map(policy => (
                <option key={policy} value={policy}>
                  {cleanupPolicyLabels[policy]}
                </option>
              ))}
            </select>
          </label>
          <label className="flex flex-col gap-1">
            <span className="text-[#a4ad9f]">单目标最大候选数 (1–10)</span>
            <input
              type="number"
              min={1}
              max={10}
              step={1}
              aria-label="单目标最大候选数"
              className="mc-input !py-1 text-right"
              value={maxCandidates}
              disabled={busy}
              onChange={e => {
                const parsed = Number(e.target.value);
                if (Number.isFinite(parsed)) setMaxCandidates(Math.max(1, Math.min(10, Math.round(parsed))));
              }}
            />
          </label>
        </div>

        {/* Concise EULA Line */}
        <div className="flex flex-wrap items-center justify-between gap-2 text-[11px] text-[#8e9988] px-1">
          <span>任务持久化在服务端运行，关闭页面不中断。</span>
          <a
            href="https://aka.ms/MinecraftEULA"
            target="_blank"
            rel="noreferrer"
            className="inline-flex items-center gap-1 text-[#a4ad9f] hover:text-white underline"
          >
            临时服自动应用 <code>eula=true</code>
            <ExternalLink size={10} />
          </a>
        </div>

        {error && (
          <div role="alert" className="border border-[#6b2b2b] bg-[#2a1717] px-3 py-2 text-[#ff8585]">
            {error}
          </div>
        )}
      </div>
    </WorkspaceDialog>
  );
}
