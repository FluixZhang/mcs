import React from 'react';
import { AlertCircle, Broom, Download, FileSearch, Loader2, Package, Plus, PowerOff, RefreshCw } from 'lucide-react';
import { operationKindLabel, operationStatusMeta, type Operation } from '../operationsTypes';
import { upgradePhases, type Upgrade } from '../upgrades/upgradeApi';
import {
  isActiveTask,
  taskKindLabel,
  type Mod,
  type ModsInformation,
  type ModTask,
  type TerrainTrip,
  type UnifiedTaskItem,
} from './modsTypes';

export interface ModsHeaderProps {
  data: ModsInformation | null;
  writable: boolean;
  recoveryNeeded: boolean;
  terrainTrip?: TerrainTrip;
  terrainNotice: string;
  onBackToWorld?: () => void;
  upgradeCreating: boolean;
  upgradeView: Upgrade | null;
  upgradeOpen: boolean;
  upgradeLocked: boolean;
  upgradeStatusError: string;
  liveUpgrade: boolean;
  seenUpgrade: string | null;
  onOpenCreatingUpgrade: () => void;
  onOpenUpgradeView: () => void;
  onRefreshUpgrade: () => void;
  candidatesCount: number;
  disableClientsReason: string;
  onFetchPreview: () => void;
  additionsOpen: boolean;
  additionTask?: UnifiedTaskItem;
  pendingAddition: boolean;
  addDisabled: boolean;
  addTitle?: string;
  onOpenAddition: () => void;
  diagnosisTask?: ModTask;
  syncTask?: ModTask;
  working: boolean;
  busy: boolean;
  onOpenLog: (task: { id: string; log_id?: string | null }) => void;
  onDiagnose: () => void;
  onSync: () => void;
  otherActionableTasks: UnifiedTaskItem[];
  log: string | null;
  logMinimized: boolean;
  logHasActionEntry: boolean;
  onShowLog: () => void;
  metadataMutation?: Operation;
  onOpenMetadataAction: () => void;
  unboundMutations: Operation[];
  selectedMutationId: string | null;
  mutationMinimized: boolean;
  mutationOperations: Operation[];
  onOpenMutation: (id: string) => void;
  error: string;
  readError: string;
  statusError: string;
  mutationsError: string;
}

export const ModsHeader: React.FC<ModsHeaderProps> = ({
  data,
  writable,
  recoveryNeeded,
  terrainTrip,
  terrainNotice,
  onBackToWorld,
  upgradeCreating,
  upgradeView,
  upgradeOpen,
  upgradeLocked,
  upgradeStatusError,
  liveUpgrade,
  seenUpgrade,
  onOpenCreatingUpgrade,
  onOpenUpgradeView,
  onRefreshUpgrade,
  candidatesCount,
  disableClientsReason,
  onFetchPreview,
  additionsOpen,
  additionTask,
  pendingAddition,
  addDisabled,
  addTitle,
  onOpenAddition,
  diagnosisTask,
  syncTask,
  working,
  busy,
  onOpenLog,
  onDiagnose,
  onSync,
  otherActionableTasks,
  log,
  logMinimized,
  logHasActionEntry,
  onShowLog,
  metadataMutation,
  onOpenMetadataAction,
  unboundMutations,
  selectedMutationId,
  mutationMinimized,
  mutationOperations,
  onOpenMutation,
  error,
  readError,
  statusError,
  mutationsError,
}) => (
  <>
    <header className="ui-page-header -mx-4 -mt-4 sm:-mx-5 sm:-mt-5">
      <div className="flex min-w-0 items-center gap-3">
        <h2 className="ui-panel-title">
          <Package size={18} aria-hidden="true" />
          模组管理
        </h2>
        <div className="hidden sm:flex items-center gap-2 text-xs text-[#8e9988]">
          <span className="mc-pill mc-pill-neutral">{data?.counts.total ?? '—'} 个文件</span>
          {(data?.counts.pending || 0) > 0 && (
            <span className="mc-pill mc-pill-warning">待完善 {data!.counts.pending}</span>
          )}
          {!writable && (
            <span
              className="mc-pill mc-pill-warning"
              title={recoveryNeeded ? '需先解决实例恢复状态' : '实例运行中，文件修改已锁定'}
            >
              {recoveryNeeded ? '待恢复' : '运行锁定'}
            </span>
          )}
        </div>
      </div>
      <div className="flex flex-wrap items-center gap-1.5">
        {terrainTrip && (
          <>
            {terrainNotice && (
              <small role="status" className="text-xs text-[#e5c158]">
                {terrainNotice}
              </small>
            )}
            <button type="button" className="ui-btn ui-btn-sm" onClick={onBackToWorld}>
              返回地形地图
            </button>
          </>
        )}
        {upgradeCreating && (
          <button type="button" className="ui-btn ui-btn-sm mc-btn-cyan" onClick={onOpenCreatingUpgrade}>
            <Loader2 size={14} className="animate-spin" />
            正在创建升级
          </button>
        )}
        {!upgradeCreating && upgradeView && (liveUpgrade || seenUpgrade === upgradeView.id || upgradeOpen) && (
          <button type="button" className="ui-btn ui-btn-sm mc-btn-cyan" onClick={onOpenUpgradeView}>
            <Download size={14} aria-hidden="true" />
            {liveUpgrade ? '继续升级' : '升级结果'} ·{' '}
            {data?.mods.find((m: Mod) => m.file === upgradeView.file)?.name || upgradeView.file} ·{' '}
            {upgradePhases[upgradeView.phase]}
          </button>
        )}
        {candidatesCount > 0 && (
          <button
            type="button"
            className="ui-btn ui-btn-sm"
            disabled={!!disableClientsReason}
            title={disableClientsReason || `预览 ${candidatesCount} 个已启用客户端模组及受影响的依赖方`}
            onClick={onFetchPreview}
          >
            <PowerOff size={14} aria-hidden="true" />
            禁用客户端模组
          </button>
        )}
        {/* Single "新增模组" button */}
        <button
          type="button"
          className="mc-btn ui-btn ui-btn-sm mc-btn-green"
          disabled={upgradeLocked || (!additionsOpen && !additionTask && !pendingAddition && addDisabled)}
          title={
            upgradeStatusError ||
            (liveUpgrade ? '请先结束模组升级' : undefined) ||
            (additionsOpen || additionTask || pendingAddition ? '重新打开模组任务' : addTitle)
          }
          onClick={onOpenAddition}
        >
          <Plus size={14} aria-hidden="true" />
          添加模组
          {additionsOpen
            ? ' · 继续'
            : additionTask
            ? isActiveTask(additionTask)
              ? ' · 进行中'
              : ' · 待处理'
            : pendingAddition
            ? ' · 待核实'
            : ''}
        </button>

        <button
          type="button"
          className="ui-btn ui-btn-sm mc-btn-cyan"
          disabled={!diagnosisTask && (working || busy)}
          title={
            diagnosisTask
              ? '重新打开模组信息分析日志'
              : working || busy
              ? '请等待当前任务完成'
              : '自动补齐平台信息，仅检查已安装文件对应的 Modrinth 发布依赖；不改动模组文件'
          }
          onClick={() => (diagnosisTask ? onOpenLog(diagnosisTask) : onDiagnose())}
        >
          <FileSearch size={14} aria-hidden="true" />
          模组信息分析{diagnosisTask ? ' · 进行中' : ''}
        </button>
        <button
          type="button"
          className={`ui-btn ui-btn-sm ${syncTask ? 'mc-btn-cyan' : ''}`}
          disabled={!syncTask && (working || busy)}
          title={
            syncTask
              ? '重新打开模组信息更新日志'
              : working || busy
              ? '请等待当前任务完成'
              : '仅更新模组信息，不改动模组文件'
          }
          onClick={() => (syncTask ? onOpenLog(syncTask) : onSync())}
        >
          <RefreshCw size={14} aria-hidden="true" className={syncTask ? 'animate-spin' : ''} />
          更新模组信息{syncTask ? ' · 进行中' : ''}
        </button>
        {otherActionableTasks.map(task => (
          <button key={task.id} type="button" className="ui-btn ui-btn-sm" onClick={() => onOpenLog(task)}>
            {taskKindLabel(task.kind)} · 待处理
          </button>
        ))}
        {log && logMinimized && !logHasActionEntry && (
          <button type="button" className="ui-btn ui-btn-sm" onClick={onShowLog}>
            查看模组操作日志
          </button>
        )}
        <button
          type="button"
          className="ui-btn ui-btn-sm"
          disabled={!metadataMutation && (working || busy)}
          title={
            metadataMutation
              ? '查看正在执行的缓存清理'
              : working || busy
              ? '请等待当前任务完成（不删除模组文件）'
              : '清除识别缓存，不删除模组文件；通常无需手动清理'
          }
          onClick={onOpenMetadataAction}
        >
          <Broom size={14} aria-hidden="true" />
          清除缓存{metadataMutation ? ` · ${operationStatusMeta(metadataMutation.status).label}` : ''}
        </button>
        {unboundMutations.map(operation => (
          <button
            key={operation.id}
            type="button"
            className="ui-btn ui-btn-sm"
            onClick={() => onOpenMutation(operation.id)}
          >
            {operationKindLabel(operation.kind)} · {operationStatusMeta(operation.status).label}
          </button>
        ))}
        {selectedMutationId &&
          mutationMinimized &&
          !mutationOperations.some(operation => operation.id === selectedMutationId) && (
            <button type="button" className="ui-btn ui-btn-sm" onClick={() => onOpenMutation(selectedMutationId)}>
              查看模组写操作结果
            </button>
          )}
      </div>
    </header>

    {!writable && (
      <div className="sm:hidden text-xs text-[#e8c252]">
        {recoveryNeeded ? '需先解决实例恢复状态' : '实例运行中，文件修改已锁定'}
      </div>
    )}
    {(error || readError) && (
      <div role="alert" className="flex items-start gap-2 border-2 border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a]">
        <AlertCircle size={15} className="shrink-0" />
        {error || readError}
      </div>
    )}
    {statusError && (
      <p role="alert" className="text-xs text-[#edb49a]">
        {statusError}。已保留上次任务状态，状态核实前不会提交新任务。
      </p>
    )}
    {upgradeStatusError && (
      <p role="alert" className="flex flex-wrap items-center gap-2 text-xs text-[#edb49a]">
        {upgradeStatusError}
        <button className="ui-btn ui-btn-sm" onClick={onRefreshUpgrade}>
          重新核对
        </button>
      </p>
    )}
    {mutationsError && (
      <p role="alert" className="text-xs text-[#edb49a]">
        模组写操作状态读取失败：{mutationsError}。状态核实前不会提交新操作。
      </p>
    )}
  </>
);
