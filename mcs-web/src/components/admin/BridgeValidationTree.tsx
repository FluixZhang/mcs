import { useMemo, useState, type ReactNode } from 'react';
import {
  ChevronDown,
  ChevronRight,
  Folder,
  FolderOpen,
  Plus,
  Search,
  X,
} from 'lucide-react';
import { FileContextMenu } from '../workspace/files/FileContextMenu';
import '../workspace/files/files.css';
import '../workspace/files/tree-menu.css';
import type { AutoMatchPreset } from './AutoMatchConfigDialog';
import {
  LOADER_IDS,
  loaderName,
  newest,
  type CatalogTarget,
  type LoaderId,
  type Run,
  type Target,
} from './bridgeValidation';

export type TreeSelection =
  | { kind: 'mc'; mc_version: string }
  | { kind: 'line'; mc_version: string; loader: string }
  | { kind: 'build'; mc_version: string; loader: string; loader_version: string };

type Action = { label: string; run: () => void; disabled: boolean };
type StatusFilter = 'all' | 'direct' | 'optimistic' | 'untested';

function targetStatus(target: CatalogTarget, latestRun?: Run): 'direct' | 'optimistic' | 'failed' | 'partial' | 'untested' {
  if ((target.verified_artifact_ids?.length ?? 0) > 0) return 'direct';
  if ((target.optimistic_artifact_ids?.length ?? 0) > 0 || (target.optimistic_evidence?.length ?? 0) > 0) {
    return 'optimistic';
  }
  if (latestRun?.status === 'failed') return 'failed';
  if (latestRun?.status === 'partial') return 'partial';
  return 'untested';
}

function optimisticTooltip(target: CatalogTarget): string {
  const ev = target.optimistic_evidence?.[0];
  if (ev) return `乐观兼容 (${ev.artifact_id}) · 依据边界 ${ev.low} ↔ ${ev.high}`;
  const id = target.optimistic_artifact_ids?.[0];
  return id ? `乐观兼容 (${id}) · 同系列边界实测一致` : '同系列边界实测一致推断';
}

function Branch({
  title,
  badges,
  actions = [],
  children,
  initialOpen = false,
  selected = false,
  onSelect,
}: {
  title: string;
  badges?: ReactNode;
  actions?: Action[];
  children: ReactNode;
  initialOpen?: boolean;
  selected?: boolean;
  onSelect?: () => void;
}) {
  const [open, setOpen] = useState(initialOpen);
  const [menu, setMenu] = useState<{ x: number; y: number; trigger: HTMLElement } | null>(null);
  const Icon = open ? FolderOpen : Folder;

  return (
    <li>
      <div
        className="flex items-center group"
        onContextMenu={e => {
          if (!actions.length) return;
          e.preventDefault();
          const btn = e.currentTarget.querySelector('button');
          if (btn) setMenu({ x: e.clientX, y: e.clientY, trigger: btn });
        }}
      >
        <button
          type="button"
          className={`file-tree-row ${selected ? 'is-selected' : ''}`}
          aria-expanded={open}
          onClick={() => {
            setOpen(v => !v);
            onSelect?.();
          }}
        >
          {open ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
          <Icon size={14} className="file-tree-folder" />
          <span className="file-tree-name" title={title}>{title}</span>
          {badges && <span className="flex items-center gap-1 shrink-0">{badges}</span>}
        </button>
      </div>
      {open && <div className="ml-3 border-l border-[#2a3325] pl-1">{children}</div>}
      {menu && actions.length > 0 && (
        <FileContextMenu
          open
          x={menu.x}
          y={menu.y}
          title={title}
          items={actions.map(action => ({
            type: 'action',
            key: action.label,
            label: action.label,
            disabled: action.disabled,
            onSelect: action.run,
          }))}
          onClose={restore => {
            if (restore) menu.trigger.focus();
            setMenu(null);
          }}
        />
      )}
    </li>
  );
}

function BuildLeaf({
  target,
  status,
  selected,
  actions,
  onSelect,
}: {
  target: CatalogTarget;
  status: 'direct' | 'optimistic' | 'failed' | 'partial' | 'untested';
  selected: boolean;
  actions: Action[];
  onSelect: () => void;
}) {
  const [menu, setMenu] = useState<{ x: number; y: number; trigger: HTMLElement } | null>(null);
  const directCount = target.verified_artifact_ids?.length ?? 0;

  return (
    <li>
      <div
        className="flex items-center"
        onContextMenu={e => {
          if (!actions.length) return;
          e.preventDefault();
          const btn = e.currentTarget.querySelector('button');
          if (btn) setMenu({ x: e.clientX, y: e.clientY, trigger: btn });
        }}
      >
        <button
          type="button"
          aria-pressed={selected}
          className={`file-tree-row ${selected ? 'is-selected' : ''}`}
          onClick={onSelect}
        >
          <span className="w-3 shrink-0" />
          <span className="file-tree-name" title={target.loader_version}>
            {target.loader_version}
          </span>
          <span className="flex items-center gap-1 shrink-0">
            {!target.available && (
              <span className="border border-[#3b4238] bg-[#1a1e18] px-1 text-[10px] leading-[15px] text-[#8e9988]">
                已撤回
              </span>
            )}
            {status === 'direct' && (
              <span
                title={`已实测兼容：${target.verified_artifact_ids?.join('、')}`}
                className="inline-flex items-center gap-0.5 border border-[#2d5a2b] bg-[#142614] px-1 text-[10px] leading-[15px] text-[#7be068]"
              >
                ✓ 实测{directCount > 1 ? ` ${directCount}` : ''}
              </span>
            )}
            {status === 'optimistic' && (
              <span
                title={optimisticTooltip(target)}
                className="inline-flex items-center gap-0.5 border border-dashed border-[#2b6a82] bg-[#10232b] px-1 text-[10px] leading-[15px] text-[#6cdbf0]"
              >
                ≈ 乐观
              </span>
            )}
            {status === 'failed' && (
              <span className="border border-[#6b2b2b] bg-[#2a1717] px-1 text-[10px] leading-[15px] text-[#ff8585]">
                ✗ 失败
              </span>
            )}
            {status === 'partial' && (
              <span className="border border-[#6b5620] bg-[#2a2312] px-1 text-[10px] leading-[15px] text-[#e5c158]">
                △ 部分
              </span>
            )}
          </span>
        </button>
      </div>
      {menu && actions.length > 0 && (
        <FileContextMenu
          open
          x={menu.x}
          y={menu.y}
          title={`MC ${target.mc_version} · ${loaderName(target.loader)} ${target.loader_version}`}
          items={actions.map(action => ({
            type: 'action',
            key: action.label,
            label: action.label,
            disabled: action.disabled,
            onSelect: action.run,
          }))}
          onClose={restore => {
            if (restore) menu.trigger.focus();
            setMenu(null);
          }}
        />
      )}
    </li>
  );
}

export function BridgeValidationTree({
  mcVersions,
  targets,
  runs,
  selected,
  busy,
  matching,
  verifying = false,
  syncing,
  onSelect,
  onSyncMc,
  onVerify,
  onAutoMatch,
  onOpenManualTrial,
}: {
  mcVersions: string[];
  targets: CatalogTarget[];
  runs: Run[];
  selected: TreeSelection | null;
  busy: boolean;
  matching: boolean;
  verifying?: boolean;
  syncing: boolean;
  onSelect: (selection: TreeSelection) => void;
  onSyncMc: (mcVersion: string) => void;
  onVerify: (target: Target) => void;
  onAutoMatch: (preset: AutoMatchPreset) => void;
  onOpenManualTrial: () => void;
}) {
  const [query, setQuery] = useState('');
  const [loaderFilter, setLoaderFilter] = useState<'all' | LoaderId>('all');
  const [statusFilter, setStatusFilter] = useState<StatusFilter>('all');

  const latestRunByTarget = useMemo(() => {
    const map = new Map<string, Run>();
    for (const r of runs) {
      const key = `${r.mc_version}\u0000${r.loader}\u0000${r.loader_version}`;
      if (!map.has(key)) map.set(key, r);
    }
    return map;
  }, [runs]);

  const targetsByMc = useMemo(() => {
    const map = new Map<string, CatalogTarget[]>();
    for (const t of targets) {
      const list = map.get(t.mc_version);
      if (list) list.push(t);
      else map.set(t.mc_version, [t]);
    }
    return map;
  }, [targets]);

  const normalizedQuery = query.trim().toLowerCase();
  const visibleLoaders = loaderFilter === 'all' ? LOADER_IDS : [loaderFilter];

  const treeData = useMemo(() => {
    return mcVersions
      .map(mc => {
        const mcTargets = targetsByMc.get(mc) ?? [];
        const mcMatchesQuery = !normalizedQuery || mc.toLowerCase().includes(normalizedQuery) || `mc ${mc}`.includes(normalizedQuery);
        let mcDirect = 0;
        let mcOptimistic = 0;
        let mcTotal = 0;

        const loaderBranches = visibleLoaders.map(loader => {
          const allForLoader = mcTargets.filter(t => t.loader === loader);
          const builds = allForLoader
            .map(t => {
              const latest = latestRunByTarget.get(`${t.mc_version}\u0000${t.loader}\u0000${t.loader_version}`);
              const status = targetStatus(t, latest);
              return { target: t, status };
            })
            .sort((a, b) => newest(a.target.loader_version, b.target.loader_version));

          const directCount = builds.filter(b => b.status === 'direct').length;
          const optimisticCount = builds.filter(b => b.status === 'optimistic').length;
          mcDirect += directCount;
          mcOptimistic += optimisticCount;
          mcTotal += builds.length;

          const loaderMatchesQuery = mcMatchesQuery || loader.includes(normalizedQuery) || loaderName(loader).toLowerCase().includes(normalizedQuery);
          const filteredBuilds = builds.filter(({ target, status }) => {
            if (statusFilter === 'direct' && status !== 'direct') return false;
            if (statusFilter === 'optimistic' && status !== 'optimistic') return false;
            if (statusFilter === 'untested' && status !== 'untested') return false;
            if (!loaderMatchesQuery && !target.loader_version.toLowerCase().includes(normalizedQuery)) return false;
            return true;
          });

          return {
            loader,
            builds: filteredBuilds,
            hasAvailable: allForLoader.some(t => t.available),
            total: builds.length,
            directCount,
            optimisticCount,
          };
        });

        const hasMatchingBuilds = loaderBranches.some(lb => lb.builds.length > 0);
        const keepMc =
          statusFilter !== 'all'
            ? hasMatchingBuilds
            : normalizedQuery
              ? mcMatchesQuery || hasMatchingBuilds
              : true;

        return keepMc
          ? { mc, loaderBranches, mcDirect, mcOptimistic, mcTotal, hasAvailable: mcTargets.some(t => t.available) }
          : null;
      })
      .filter((item): item is NonNullable<typeof item> => item !== null);
  }, [mcVersions, targetsByMc, normalizedQuery, visibleLoaders, latestRunByTarget, statusFilter]);

  const filterKey = `${normalizedQuery}:${loaderFilter}:${statusFilter}`;

  return (
    <section
      aria-label="目标目录"
      className="min-w-0 flex flex-col border-2 border-black bg-[#1b1f19]"
    >
      {/* Header */}
      <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black flex items-center justify-between gap-2">
        <div className="flex items-center gap-2 min-w-0">
          <h3 className="ui-panel-title">目标目录</h3>
        </div>
        <button
          type="button"
          className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
          disabled={busy || !mcVersions.length}
          onClick={onOpenManualTrial}
          title="手动输入未列出的加载器版本并验证"
        >
          <Plus size={12} />
          <span>手动目标</span>
        </button>
      </div>

      {/* Filter Bar */}
      <div className="p-2.5 border-b border-[#2a3124] bg-[#161914] space-y-2">
        <div className="relative">
          <Search size={12} className="absolute left-2.5 top-1/2 -translate-y-1/2 text-[#717d6b]" />
          <input
            type="text"
            aria-label="过滤验证目录"
            value={query}
            onChange={e => setQuery(e.target.value)}
            placeholder="过滤 MC 版本 / 加载器 / 构建号…"
            className="mc-input w-full !pl-7 !pr-7 !py-1 text-xs"
          />
          {query && (
            <button
              type="button"
              aria-label="清除搜索"
              onClick={() => setQuery('')}
              className="absolute right-2 top-1/2 -translate-y-1/2 text-[#717d6b] hover:text-white"
            >
              <X size={12} />
            </button>
          )}
        </div>

        <div className="flex flex-wrap items-center justify-between gap-1.5 text-[11px] font-mono-code">
          <div className="flex flex-wrap items-center gap-1" role="group" aria-label="按加载器筛选">
            {(['all', ...LOADER_IDS] as const).map(id => (
              <button
                key={id}
                type="button"
                aria-pressed={loaderFilter === id}
                onClick={() => setLoaderFilter(id)}
                className={`border px-2 py-0.5 transition-colors ${
                  loaderFilter === id
                    ? 'border-[#5fd4f0] bg-[#0f232b] text-[#5fd4f0]'
                    : 'border-black bg-[#121510] text-[#9aa694] hover:text-white'
                }`}
              >
                {id === 'all' ? '全部' : loaderName(id)}
              </button>
            ))}
          </div>

          <div className="flex flex-wrap items-center gap-1" role="group" aria-label="按兼容状态筛选">
            {([
              ['all', '全部'],
              ['direct', '实测'],
              ['optimistic', '乐观'],
              ['untested', '未测'],
            ] as const).map(([key, label]) => (
              <button
                key={key}
                type="button"
                aria-pressed={statusFilter === key}
                onClick={() => setStatusFilter(key)}
                className={`border px-1.5 py-0.5 transition-colors ${
                  statusFilter === key
                    ? key === 'direct'
                      ? 'border-[#7be068] bg-[#142614] text-[#7be068]'
                      : 'border-[#5fd4f0] bg-[#0f232b] text-[#5fd4f0]'
                    : 'border-black bg-[#121510] text-[#8e9988] hover:text-white'
                }`}
              >
                {label}
              </button>
            ))}
          </div>
        </div>
      </div>

      {/* Unified All-MC Tree */}
      {treeData.length === 0 ? (
        <div className="mc-empty-state py-10">
          {mcVersions.length === 0 ? '暂无受支持的 MC 版本（≥ 1.20）' : '当前筛选条件下无匹配目标'}
        </div>
      ) : (
        <ul
          key={filterKey}
          aria-label="Bridge 验证目录"
          className="file-tree-group file-tree-container max-h-[68vh] min-h-[280px] overflow-y-auto mc-scrollbar"
        >
          {treeData.map((mcNode, idx) => {
            const autoOpenMc =
              idx === 0 ||
              Boolean(normalizedQuery) ||
              statusFilter !== 'all' ||
              selected?.mc_version === mcNode.mc;
            const mcSelected = selected?.kind === 'mc' && selected.mc_version === mcNode.mc;

            const mcMatched = mcNode.mcDirect + mcNode.mcOptimistic;
            const mcCountClass =
              mcNode.mcTotal > 0 && mcMatched === mcNode.mcTotal
                ? 'text-[#7be068]'
                : mcMatched > 0
                  ? 'text-[#cad8c2]'
                  : 'text-[#717d6b]';

            return (
              <Branch
                key={mcNode.mc}
                title={`MC ${mcNode.mc}`}
                initialOpen={autoOpenMc}
                selected={mcSelected}
                onSelect={() => onSelect({ kind: 'mc', mc_version: mcNode.mc })}
                badges={
                  <span
                    title={`已匹配 ${mcMatched} / ${mcNode.mcTotal}（实测 ${mcNode.mcDirect} · 乐观 ${mcNode.mcOptimistic}）`}
                    className={`text-[10px] tabular-nums ${mcCountClass}`}
                  >
                    {mcMatched}/{mcNode.mcTotal}
                  </span>
                }
                actions={[
                  {
                    label: `同步 MC ${mcNode.mc} 目录`,
                    disabled: busy || syncing,
                    run: () => onSyncMc(mcNode.mc),
                  },
                  {
                    label: '自动匹配此 MC',
                    disabled: busy || matching,
                    run: () => onAutoMatch({ scope: 'mc', mc_version: mcNode.mc }),
                  },
                ]}
              >
                <ul>
                  {mcNode.loaderBranches.map(lb => {
                    const lineSelected =
                      selected?.kind === 'line' &&
                      selected.mc_version === mcNode.mc &&
                      selected.loader === lb.loader;
                    const autoOpenLoader =
                      Boolean(normalizedQuery) ||
                      statusFilter !== 'all' ||
                      (selected?.mc_version === mcNode.mc &&
                        (selected.kind === 'line' || selected.kind === 'build') &&
                        selected.loader === lb.loader);

                    const lbMatched = lb.directCount + lb.optimisticCount;
                    const lbCountClass =
                      lb.total > 0 && lbMatched === lb.total
                        ? 'text-[#7be068]'
                        : lbMatched > 0
                          ? 'text-[#cad8c2]'
                          : 'text-[#717d6b]';

                    return (
                      <Branch
                        key={lb.loader}
                        title={loaderName(lb.loader)}
                        initialOpen={autoOpenLoader}
                        selected={lineSelected}
                        onSelect={() => onSelect({ kind: 'line', mc_version: mcNode.mc, loader: lb.loader })}
                        badges={
                          <span
                            title={`已匹配 ${lbMatched} / ${lb.total}（实测 ${lb.directCount} · 乐观 ${lb.optimisticCount}）`}
                            className={`text-[10px] tabular-nums ${lbCountClass}`}
                          >
                            {lbMatched}/{lb.total}
                          </span>
                        }
                        actions={[
                          {
                            label: '自动匹配 Bridge',
                            disabled: busy || matching || !lb.hasAvailable,
                            run: () =>
                              onAutoMatch({
                                scope: 'line',
                                mc_version: mcNode.mc,
                                loader: lb.loader,
                              }),
                          },
                        ]}
                      >
                        {!lb.builds.length ? (
                          <p className="file-tree-status">
                            {lb.total ? '无符合筛选的版本' : '暂无加载器版本'}
                          </p>
                        ) : (
                          <ul>
                            {lb.builds.map(({ target, status }) => {
                              const buildSelected =
                                selected?.kind === 'build' &&
                                selected.mc_version === target.mc_version &&
                                selected.loader === target.loader &&
                                selected.loader_version === target.loader_version;
                              const leafActions: Action[] = target.available
                                ? [
                                    {
                                      label: status === 'optimistic' ? '直接实测确认' : '验证 Bridge 文件',
                                      disabled: busy || verifying || matching,
                                      run: () =>
                                        onVerify({
                                          mc_version: target.mc_version,
                                          loader: target.loader,
                                          loader_version: target.loader_version,
                                        }),
                                    },
                                    {
                                      label: '自动匹配 Bridge',
                                      disabled: busy || matching || verifying,
                                      run: () =>
                                        onAutoMatch({
                                          scope: 'build',
                                          mc_version: target.mc_version,
                                          loader: target.loader,
                                          loader_version: target.loader_version,
                                        }),
                                    },
                                  ]
                                : [];
                              return (
                                <BuildLeaf
                                  key={target.loader_version}
                                  target={target}
                                  status={status}
                                  selected={buildSelected}
                                  actions={leafActions}
                                  onSelect={() =>
                                    onSelect({
                                      kind: 'build',
                                      mc_version: target.mc_version,
                                      loader: target.loader,
                                      loader_version: target.loader_version,
                                    })
                                  }
                                />
                              );
                            })}
                          </ul>
                        )}
                      </Branch>
                    );
                  })}
                </ul>
              </Branch>
            );
          })}
        </ul>
      )}
    </section>
  );
}
