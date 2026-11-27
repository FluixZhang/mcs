import React from 'react';
import { BookOpen, Play, PowerOff, Search, Trash2 } from 'lucide-react';
import { AnalysisFindings } from '../AnalysisFindings';
import { analyzeMod, installedVersion } from '../modAnalysis';
import { operationKindLabel, operationStatusMeta, type Operation } from '../operationsTypes';
import { ModEnvironment, ModIcon } from './ModVisuals';
import { BUTTON_CLASS, type Mod, type ModsInformation } from './modsTypes';

export interface ModsTableProps {
  data: ModsInformation | null;
  query: string;
  onQueryChange: (query: string) => void;
  filter: string;
  onFilterChange: (filter: string) => void;
  hasDiagnostic: boolean;
  rowsCount: number;
  visible: Mod[];
  page: number;
  pages: number;
  onPageChange: (updater: (value: number) => number) => void;
  analysis: Map<string, ReturnType<typeof analyzeMod>>;
  working: boolean;
  busy: boolean;
  writable: boolean;
  recoveryNeeded: boolean;
  mutationForFile: (file: string, kinds: string[]) => Operation | undefined;
  onSelectMod: (file: string) => void;
  onOpenMutation: (id: string) => void;
  onOpenModAction: (mod: Mod, kind: 'enable' | 'disable' | 'delete') => void;
}

export const ModsTable: React.FC<ModsTableProps> = ({
  data,
  query,
  onQueryChange,
  filter,
  onFilterChange,
  hasDiagnostic,
  rowsCount,
  visible,
  page,
  pages,
  onPageChange,
  analysis,
  working,
  busy,
  writable,
  recoveryNeeded,
  mutationForFile,
  onSelectMod,
  onOpenMutation,
  onOpenModAction,
}) => (
  <>
    <div className="flex flex-wrap items-center gap-2">
      <label className="mc-input flex flex-1 min-w-[200px] items-center gap-2 !py-1.5 !px-2.5 text-[#87997b]">
        <Search size={14} className="shrink-0" />
        <input
          aria-label="搜索模组"
          value={query}
          onChange={event => onQueryChange(event.target.value)}
          placeholder="搜索名称、文件或 ID"
          className="w-full bg-transparent text-xs text-[#e8ece1] outline-none placeholder-[#6f7b69]"
        />
      </label>
      <select
        aria-label="筛选模组"
        value={filter}
        onChange={event => onFilterChange(event.target.value)}
        className="mc-select !py-1.5"
      >
        <option value="all">全部 ({data?.counts.total ?? 0})</option>
        <option value="enabled">已启用</option>
        <option value="disabled">已停用</option>
        <option value="problems">模组信息分析问题</option>
      </select>
      {!hasDiagnostic && (
        <span className="mc-pill mc-pill-neutral" title="点击上方“模组信息分析”检查依赖和冲突">
          尚未分析
        </span>
      )}
    </div>

    {!data ? (
      <div className="mc-empty-state">正在读取…</div>
    ) : !rowsCount ? (
      <div className="mc-empty-state border-2 border-dashed border-[#343d30]">
        {data.counts.pending ? '等待更新模组信息' : data.counts.total ? '没有匹配的模组' : '暂无模组文件'}
      </div>
    ) : (
      <div className="overflow-x-auto border-2 border-black">
        <table className="w-full min-w-[58rem] table-auto text-left text-xs">
          <colgroup>
            <col className="w-[26%]" />
            <col className="w-20" />
            <col className="w-40" />
            <col />
            <col className="w-px" />
          </colgroup>
          <thead className="bg-[#1a1e18] text-[#8ea083]">
            <tr>
              <th className="px-3 py-2.5">模组</th>
              <th className="px-3 py-2.5">状态</th>
              <th className="px-3 py-2.5">环境</th>
              <th className="px-3 py-2.5">模组信息分析</th>
              <th className="px-3 py-2.5 text-right">操作</th>
            </tr>
          </thead>
          <tbody>
            {visible.map(mod => {
              const lockedReason =
                working || busy
                  ? '请等待当前任务完成'
                  : !writable
                  ? recoveryNeeded
                    ? '需先解决实例恢复状态'
                    : '需先停止实例'
                  : '';
              const toggleMutation = mutationForFile(mod.file, [
                'mod_enable',
                'mod_disable',
                'mod_impact_disable',
                'mod_disable_clients',
              ]);
              const deleteMutation = mutationForFile(mod.file, ['mod_delete', 'mod_impact_delete']);
              const toggleLabel = mod.enabled ? '停用' : '启用';
              return (
                <tr
                  key={mod.file}
                  className={`border-t border-black transition-colors ${
                    mod.enabled ? 'hover:bg-[#1f261c]' : 'bg-[#2a251d] hover:bg-[#352f24]'
                  }`}
                >
                  <td className="max-w-sm p-3">
                    <button
                      type="button"
                      className="group flex w-full items-center gap-3 text-left focus-visible:outline-2 focus-visible:outline-[#87cf69]"
                      aria-label={`查看 ${mod.name || mod.file} 的详细介绍与依赖分析`}
                      title="点击查看详细介绍与依赖分析"
                      onClick={() => onSelectMod(mod.file)}
                    >
                      <ModIcon mod={mod} />
                      <span className="min-w-0">
                        <span className="block truncate font-medium text-[#cad8c2] group-hover:text-[#d9edcf]">
                          {mod.name || mod.file}
                          {mod.is_bridge && (
                            <span className="ml-2 text-[10px] text-[#84b66d]">托管 Bridge</span>
                          )}
                          {mod.archive_kind === 'loader_library' && (
                            <span
                              className="ml-2 border border-[#35535c] bg-[#19262b] px-1.5 py-0.2 font-mono-code text-[10px] text-[#93d2df] cursor-help"
                              title="由归档内 FMLModType 声明识别，不是普通 mods.toml 模组"
                            >
                              加载器运行库
                            </span>
                          )}
                        </span>
                        <span className="mt-1 block truncate text-[10px] text-[#7b8a72]" title={mod.file}>
                          {mod.file}
                          {installedVersion(mod) ? ` · ${installedVersion(mod)}` : ''}
                        </span>
                      </span>
                    </button>
                  </td>
                  <td className="p-3">
                    <span className={mod.enabled ? 'text-[#94c77c]' : 'font-semibold text-[#e2c583]'}>
                      {mod.enabled ? '已启用' : '已停用'}
                    </span>
                  </td>
                  <td className="p-3 text-[#9cae91]">
                    <ModEnvironment mod={mod} />
                  </td>
                  <td className="p-3">
                    <AnalysisFindings {...analysis.get(mod.file)!} />
                  </td>
                  <td className="p-3">
                    <div className="flex w-max min-w-full flex-nowrap items-center justify-end gap-2 whitespace-nowrap [&>button]:shrink-0">
                      <button
                        type="button"
                        className="ui-btn ui-btn-sm"
                        title="详细介绍与依赖分析"
                        aria-label={`查看 ${mod.name || mod.file} 的详情`}
                        onClick={() => onSelectMod(mod.file)}
                      >
                        <BookOpen size={14} aria-hidden="true" />
                        详情
                      </button>
                      <button
                        type="button"
                        className="ui-btn ui-btn-sm"
                        title={
                          toggleMutation
                            ? '查看正在执行的模组写操作'
                            : lockedReason ||
                              (!mod.toggleable ? '此模组不支持切换启用状态' : `${toggleLabel} ${mod.name || mod.file}`)
                        }
                        disabled={!toggleMutation && (working || busy || !writable || !mod.toggleable)}
                        onClick={() =>
                          toggleMutation
                            ? onOpenMutation(toggleMutation.id)
                            : onOpenModAction(mod, mod.enabled ? 'disable' : 'enable')
                        }
                      >
                        {mod.enabled ? (
                          <PowerOff size={14} aria-hidden="true" />
                        ) : (
                          <Play size={14} aria-hidden="true" />
                        )}
                        {toggleMutation
                          ? `${operationKindLabel(toggleMutation.kind)} · ${operationStatusMeta(toggleMutation.status).label}`
                          : toggleLabel}
                      </button>
                      <button
                        type="button"
                        className="ui-btn ui-btn-sm ui-btn-icon ui-btn-danger"
                        aria-label={
                          deleteMutation
                            ? `查看 ${mod.name || mod.file} 的删除操作`
                            : `删除 ${mod.name || mod.file}`
                        }
                        title={
                          deleteMutation
                            ? '查看正在执行的删除操作'
                            : lockedReason || (!mod.deletable ? '此模组不允许删除' : `删除 ${mod.name || mod.file}`)
                        }
                        disabled={!deleteMutation && (working || busy || !writable || !mod.deletable)}
                        onClick={() =>
                          deleteMutation ? onOpenMutation(deleteMutation.id) : onOpenModAction(mod, 'delete')
                        }
                      >
                        <Trash2 size={14} aria-hidden="true" />
                        {deleteMutation && operationStatusMeta(deleteMutation.status).label}
                      </button>
                    </div>
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    )}

    {pages > 1 && (
      <div className="flex items-center justify-end gap-3 text-xs text-[#8ea181]">
        <button className={BUTTON_CLASS} disabled={page === 0} onClick={() => onPageChange(value => value - 1)}>
          上一页
        </button>
        <span>
          {Math.min(page + 1, pages)} / {pages}
        </span>
        <button
          className={BUTTON_CLASS}
          disabled={page >= pages - 1}
          onClick={() => onPageChange(value => value + 1)}
        >
          下一页
        </button>
      </div>
    )}
  </>
);
