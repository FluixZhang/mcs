import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { analyzeMod } from './modAnalysis';
import { WorkspaceDialog } from './WorkspaceDialog';
import { indexDuplicateGroups } from './ArchiveIdentities';
import { ModAdditionsDialog } from './ModAdditionsDialog';
import { ModImpactDialog } from './ModImpactDialog';
import { useUpgrade } from './upgrades/useUpgrade';
import { isLive } from './upgrades/upgradeApi';
import type { InstancePendingRequests } from './additions/useAdditionBatch';
import { OperationDetailView } from './OperationDetailView';
import { mutationFiles, useModMutationOperations } from './useModMutationOperations';
import { useModsStream } from './useModsStream';
import {
  isActiveTask,
  isMaintenanceTask,
  isTaskPlanReady,
  type Mod,
  type ModsPanelProps,
  type UnifiedTaskItem,
} from './mods/modsTypes';
import { useModsData } from './mods/useModsData';
import { useModActions } from './mods/useModActions';
import { useModAdditionsDialog } from './mods/useModAdditionsDialog';
import { ModsHeader } from './mods/ModsHeader';
import { TaskLogDialog } from './mods/TaskLogDialog';
import { ModsTable } from './mods/ModsTable';
import { DisableClientsPreviewDialog } from './mods/DisableClientsPreviewDialog';
import { ClearMetadataDialog, EnableModDialog } from './mods/ModActionDialogs';
import { ModDetailsDialog } from './mods/ModDetailsDialog';
import { ModsUpgradeDialogs } from './mods/ModsUpgradeDialogs';

export const ModsPanel: React.FC<ModsPanelProps> = props => {
  const { instanceId, externalPendingLocks, onExternalPendingLocksChange } = props;
  // Pending locks indexed by instanceId to strictly prevent cross-instance lock leakage
  const [pendingLocksByInstance, setPendingLocksByInstance] = useState<Record<string, InstancePendingRequests>>({});
  const instancePendingLocks = useMemo(
    () =>
      (externalPendingLocks?.instanceId && externalPendingLocks.instanceId !== instanceId
        ? undefined
        : externalPendingLocks) ||
      pendingLocksByInstance[instanceId] ||
      {},
    [externalPendingLocks, pendingLocksByInstance, instanceId]
  );
  const handlePendingLocksChange = useCallback(
    (locks: InstancePendingRequests) => {
      const scoped = { ...locks, instanceId };
      if (onExternalPendingLocksChange) {
        onExternalPendingLocksChange(scoped);
      } else {
        setPendingLocksByInstance(prev => ({ ...prev, [instanceId]: scoped }));
      }
    },
    [instanceId, onExternalPendingLocksChange]
  );
  // A previous instance’s files, dialog callbacks, and revision counters never
  // belong to the new scope. Only the per-instance submission receipts survive.
  return (
    <InstanceModsPanel
      key={instanceId}
      {...props}
      externalPendingLocks={instancePendingLocks}
      onExternalPendingLocksChange={handlePendingLocksChange}
    />
  );
};

const InstanceModsPanel: React.FC<ModsPanelProps> = ({
  visible: pageVisible = true,
  terrainTrip,
  onBackToWorld,
  instanceId,
  serverState,
  recoveryNeeded = false,
  externalPendingLocks: instancePendingLocks = {},
  onExternalPendingLocksChange: handlePendingLocksChange,
  onKeepMountedChange,
}) => {
  const base = `/api/instances/${encodeURIComponent(instanceId)}/mods`;
  const stream = useModsStream(instanceId, pageVisible);
  const mutations = useModMutationOperations(instanceId, stream);
  const upgrade = useUpgrade(instanceId, stream);

  const [upgradeSource, setUpgradeSource] = useState<Mod | null>(null);
  const [seenUpgrade, setSeenUpgrade] = useState<string | null>(null);
  const [awaitingCreate, setAwaitingCreate] = useState(false);
  const [additionsOpen, setAdditionsOpen] = useState(false);
  const [additionsInitialBatchId, setAdditionsInitialBatchId] = useState<string | undefined>(undefined);

  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState('all');
  const [page, setPage] = useState(0);
  const [selected, setSelected] = useState<string | null>(null);
  const [log, setLog] = useState<string | null>(null);
  const [logMinimized, setLogMinimized] = useState(true);
  const autoLog = useRef(true);
  const autoLogTarget = useRef<string | null>(null);

  const {
    data, setData, tasks, setAdditionsTasks, readError, statusError,
    setTaskRefresh, setSyncRefresh, invalidateInventory, nowMs,
    batchViews, setDialogBatch, onBatchSnapshot, ownedBatch,
    batchesVerified, batchesReady, allTasks, activeTasks, inventoryReady, statusReady,
  } = useModsData({
    instanceId, base, stream, additionsOpen, additionsInitialBatchId,
    mutationsRevision: mutations.revision,
    upgradeInventoryRevision: upgrade.inventoryRevision,
  });

  const openLog = (task: { id: string; log_id?: string | null }) => {
    mutations.minimize();
    autoLog.current = false;
    setLog(task.log_id || task.id);
    setLogMinimized(false);
  };

  const openMutation = (id: string) => {
    if (mutations.details[id]?.operation.logs.some(reference => reference.kind === 'scan' && reference.id === log)) {
      autoLog.current = false;
      setLog(null);
    }
    setLogMinimized(true);
    mutations.open(id);
  };

  const showMutationResult = (result?: { unified_operation_id?: string; log_id?: string; id?: string }) => {
    if (result?.unified_operation_id) {
      autoLog.current = false;
      setLog(null);
      openMutation(result.unified_operation_id);
    } else if (result?.log_id || result?.id) {
      openLog({ id: result.log_id || result.id! });
    }
    mutations.reload();
  };

  const writable = ['STOPPED', 'CRASHED'].includes(serverState || '') && !recoveryNeeded;
  const busy =
    !inventoryReady || upgrade.locked || !statusReady || Boolean(statusError) ||
    activeTasks.length > 0 || !mutations.checked || Boolean(mutations.error) || mutations.operations.length > 0;

  useEffect(() => {
    if (!autoLog.current) return;
    let preferred = allTasks.find(
      t => t.id === autoLogTarget.current || (t.log_id && t.log_id === autoLogTarget.current)
    );
    if (autoLogTarget.current && tasks.diagnosis?.depends_on === autoLogTarget.current) {
      preferred = tasks.diagnosis;
    } else if (!preferred && autoLogTarget.current === null) {
      preferred = allTasks.find(isActiveTask);
    }
    if (preferred) {
      autoLogTarget.current = preferred.log_id || preferred.id;
      setLog(autoLogTarget.current);
    }
  }, [tasks, allTasks]);

  const duplicateByFile = useMemo(
    () => indexDuplicateGroups(data?.diagnostic?.duplicate_groups),
    [data?.diagnostic]
  );
  const analysis = useMemo(
    () => new Map((data?.mods ?? []).map(mod => [mod.file, analyzeMod(mod, duplicateByFile.get(mod.file))])),
    [data, duplicateByFile]
  );
  const rows = useMemo(
    () =>
      (data?.mods || [])
        .filter(mod => {
          const text = `${mod.name || ''} ${mod.file} ${mod.mod_id || ''}`.toLowerCase();
          return (
            text.includes(query.toLowerCase()) &&
            (filter === 'all' ||
              (filter === 'enabled' && mod.enabled) ||
              (filter === 'disabled' && !mod.enabled) ||
              (filter === 'problems' &&
                (analysis.get(mod.file)?.attention ||
                  mod.diagnosis?.metadata_assessment?.auto_disable ||
                  mod.diagnosis?.metadata_assessment?.filter_deferred)))
          );
        })
        .sort((a, b) => (a.name || a.file).localeCompare(b.name || b.file)),
    [data, query, filter, analysis]
  );

  useEffect(() => { setPage(0); }, [query, filter]);

  const pages = Math.max(1, Math.ceil(rows.length / 50));
  const visible = rows.slice(Math.min(page, pages - 1) * 50, (Math.min(page, pages - 1) + 1) * 50);
  const detail = data?.mods.find(mod => mod.file === selected);
  const enabledFiles = useMemo(
    () => new Set(data?.mods.filter(mod => mod.enabled && !mod.is_bridge).map(mod => mod.file)),
    [data]
  );
  const candidates = useMemo(
    () => new Set(data?.mods.filter(mod => mod.verified_client_only && enabledFiles.has(mod.file)).map(mod => mod.file)),
    [data, enabledFiles]
  );

  const actions = useModActions({
    base, data, setData, selected, setSelected, setLog, setLogMinimized, autoLog, autoLogTarget,
    statusReady, statusError, upgradeLocked: upgrade.locked, busy, writable, readError,
    recoveryNeeded, candidates, enabledFiles, setTaskRefresh, setSyncRefresh,
    invalidateInventory, reloadMutations: mutations.reload, showMutationResult,
  });

  const selectedTask = allTasks.find(task => task.id === log || task.log_id === log);
  // Only real in-flight work or server-backed user decisions replace actions.
  // Failed/interrupted history and refresh warnings must not trap "添加模组".
  const needsAttention = (task: UnifiedTaskItem) =>
    isActiveTask(task) ||
    isTaskPlanReady(task, nowMs) ||
    Boolean(
      task.batch_id &&
        (batchesVerified || task.batch_id === ownedBatch) &&
        ['resolving_metadata', 'selection_ready', 'acquiring', 'awaiting_files', 'inspecting', 'final_review'].includes(
          batchViews[task.batch_id]?.phase ?? ''
        )
    ) ||
    Boolean(
      task.batch_id &&
        (instancePendingLocks.postBatchId === task.batch_id || instancePendingLocks.cancelBatchId === task.batch_id)
    ) ||
    (recoveryNeeded && task.phase === 'recovery_required');

  const actionableTasks = allTasks
    .filter(needsAttention)
    .sort((a, b) => Number(isActiveTask(b)) - Number(isActiveTask(a)))
    .filter((task, index, items) => !task.batch_id || items.findIndex(item => item.batch_id === task.batch_id) === index);

  const visibleTasks = selectedTask ? [selectedTask] : [];
  const diagnosisTask = tasks.diagnosis && isActiveTask(tasks.diagnosis) ? tasks.diagnosis : undefined;
  const syncTask = tasks.sync && isActiveTask(tasks.sync) ? tasks.sync : undefined;
  const additionTask = actionableTasks.find(
    task =>
      ['community_prepare', 'upload_inspect', 'community_batch', 'install'].includes(task.kind) &&
      task.phase !== 'recovery_required'
  );
  const pendingAddition = Boolean(instancePendingLocks.postRequestId || instancePendingLocks.cancelRequestId);
  const pendingAdditionBatch = instancePendingLocks.postBatchId || instancePendingLocks.cancelBatchId;
  const otherActionableTasks = actionableTasks.filter(
    task => task.id !== diagnosisTask?.id && task.id !== syncTask?.id && task.id !== additionTask?.id
  );
  const logHasActionEntry =
    Boolean(selectedTask && actionableTasks.some(task => task.id === selectedTask.id)) ||
    mutations.operations.some(operation => operation.logs.some(reference => reference.kind === 'scan' && reference.id === log)) ||
    Boolean(mutations.selected?.operation.logs.some(reference => reference.kind === 'scan' && reference.id === log));

  const mutationForFile = (file: string, kinds: string[]) =>
    mutations.operations.find(
      operation => kinds.includes(operation.kind) && mutationFiles(mutations.details[operation.id]).includes(file)
    );
  const unboundMutations = mutations.operations.filter(operation => {
    if (operation.kind === 'mod_metadata_clear') return false;
    const files = mutationFiles(mutations.details[operation.id]);
    return !visible.some(mod => files.includes(mod.file));
  });
  const metadataMutation = mutations.operations.find(operation => operation.kind === 'mod_metadata_clear');

  const mcVersion = data?.mc_version || '';
  const loader = data?.loader || '';
  const rawLoader = loader.toLowerCase().trim();
  const isSupportedLoader = ['fabric', 'forge', 'neoforge'].includes(rawLoader);
  const unsupportedLoaderReason = !rawLoader
    ? '当前实例未配置或未读取到模组加载器，无法安装模组'
    : rawLoader === 'vanilla'
    ? '当前实例为原生 Minecraft（无模组加载器），不支持安装模组；请先切换为 Fabric、NeoForge 等模组加载器'
    : `当前实例加载器「${loader}」不受模组管理支持（仅支持 Fabric、Forge、NeoForge）`;

  // A successful prepare task keeps its original selection_ready phase even after
  // cancellation or commit. Route fresh requests only after checking its batch.
  const addDisabled = actions.working || busy || !batchesReady || !writable || !isSupportedLoader;
  const upgradeDisabled = addDisabled || !!additionTask || pendingAddition || additionsOpen;
  const liveUpgrade = isLive(upgrade.view);
  useEffect(() => {
    if (upgrade.view && (upgrade.open || liveUpgrade)) setSeenUpgrade(upgrade.view.id);
  }, [upgrade.view?.id, upgrade.open, liveUpgrade]);

  const addTitle = liveUpgrade
    ? '请先结束模组升级'
    : !writable
    ? recoveryNeeded
      ? '需先解决实例恢复状态'
      : '需先停止实例'
    : !batchesReady
    ? '正在核对已有添加批次'
    : !isSupportedLoader
    ? unsupportedLoaderReason
    : undefined;

  const additions = useModAdditionsDialog({
    additionsOpen, setAdditionsOpen, additionsInitialBatchId, setAdditionsInitialBatchId,
    terrainTrip, upgradeLocked: upgrade.locked, upgradePosting: upgrade.posting,
    upgradeChecked: upgrade.checked, liveUpgrade, additionTask, pendingAddition,
    pendingAdditionBatch, addDisabled, addTitle, statusReady, inventoryReady,
    batchesReady, mutationsChecked: mutations.checked, data,
    onKeepMountedChange, onBackToWorld,
    onMinimizeLog: () => setLogMinimized(true),
    onMinimizeMutations: mutations.minimize,
    onOpenLog: openLog,
    onClearDialogBatch: () => setDialogBatch(null),
  });

  const mutationDialogVisible = Boolean(
    mutations.selectedId && !mutations.minimized && (!additionsOpen || additions.additionsMinimized)
  );

  return (
    <section className="mc-panel mc-fade-in space-y-3 p-4 sm:p-5">
      <ModsHeader
        data={data} writable={writable} recoveryNeeded={recoveryNeeded}
        terrainTrip={terrainTrip} terrainNotice={additions.terrainNotice} onBackToWorld={onBackToWorld}
        upgradeCreating={upgrade.creating} upgradeView={upgrade.view} upgradeOpen={upgrade.open}
        upgradeLocked={upgrade.locked} upgradeStatusError={upgrade.statusError}
        liveUpgrade={liveUpgrade} seenUpgrade={seenUpgrade}
        onOpenCreatingUpgrade={() => upgrade.setOpen(true)}
        onOpenUpgradeView={() => {
          setSeenUpgrade(upgrade.view!.id); upgrade.setOpen(true); setLogMinimized(true); mutations.minimize();
        }}
        onRefreshUpgrade={() => void upgrade.refresh()}
        candidatesCount={candidates.size} disableClientsReason={actions.disableClientsReason}
        onFetchPreview={() => void actions.fetchPreview()}
        additionsOpen={additionsOpen} additionTask={additionTask} pendingAddition={pendingAddition}
        addDisabled={addDisabled} addTitle={addTitle} onOpenAddition={() => additions.openAddition()}
        diagnosisTask={diagnosisTask} syncTask={syncTask} working={actions.working} busy={busy}
        onOpenLog={openLog} onDiagnose={() => void actions.act('/diagnostics')} onSync={() => void actions.act('/sync')}
        otherActionableTasks={otherActionableTasks} log={log} logMinimized={logMinimized}
        logHasActionEntry={logHasActionEntry} onShowLog={() => setLogMinimized(false)}
        metadataMutation={metadataMutation}
        onOpenMetadataAction={() => {
          if (metadataMutation) { openMutation(metadataMutation.id); return; }
          actions.setMetadataError(''); actions.setMetadataOpen(true);
        }}
        unboundMutations={unboundMutations} selectedMutationId={mutations.selectedId}
        mutationMinimized={mutations.minimized} mutationOperations={mutations.operations}
        onOpenMutation={openMutation} error={actions.error} readError={readError}
        statusError={statusError} mutationsError={mutations.error}
      />

      {mutations.selectedId && (
        <WorkspaceDialog
          title="模组写操作详情与日志" wide hidden={!mutationDialogVisible}
          onMinimize={mutations.minimize} minimizeOnly onClose={mutations.minimize}
        >
          {stream.enabled && mutationDialogVisible && (
            <OperationDetailView
              instanceId={instanceId} serverState={serverState || ''} detail={mutations.selected}
              loading={!mutations.selected && !mutations.error} error={mutations.error}
              onRefresh={mutations.reload} onDeleted={mutations.close}
            />
          )}
        </WorkspaceDialog>
      )}

      {log && (
        <TaskLogDialog
          instanceId={instanceId} logId={log}
          hidden={logMinimized || mutationDialogVisible || (additionsOpen && !additions.additionsMinimized)}
          showOperationLog={
            stream.enabled && !logMinimized && !mutationDialogVisible && (!additionsOpen || additions.additionsMinimized)
          }
          selectedTask={selectedTask} visibleTasks={visibleTasks} batchViews={batchViews} nowMs={nowMs}
          statusError={statusError} error={actions.error} working={actions.working} statusReady={statusReady}
          addDisabled={addDisabled} additionsOpen={additionsOpen} addTitle={addTitle}
          mcVersion={mcVersion} loader={loader} onMinimize={() => setLogMinimized(true)}
          onOpenAdditionsWithBatch={additions.openAdditionsWithBatch}
          onOpenAdditionsWithTask={additions.openAdditionsWithTask}
          onOpenAdditionsWithUpload={additions.openAdditionsWithUpload}
          onCancelTask={task =>
            void actions.act(
              isMaintenanceTask(task.kind)
                ? `/operations/${encodeURIComponent(task.id)}/cancel`
                : `/additions/tasks/${encodeURIComponent(task.id)}/cancel`
            )
          }
        />
      )}

      <ModsTable
        data={data} query={query} onQueryChange={setQuery} filter={filter} onFilterChange={setFilter}
        hasDiagnostic={actions.hasDiagnostic} rowsCount={rows.length} visible={visible}
        page={page} pages={pages} onPageChange={setPage} analysis={analysis}
        working={actions.working} busy={busy} writable={writable} recoveryNeeded={recoveryNeeded}
        mutationForFile={mutationForFile} onSelectMod={setSelected}
        onOpenMutation={openMutation} onOpenModAction={actions.openModAction}
      />

      {actions.previewOpen && (
        <DisableClientsPreviewDialog
          preview={actions.preview} previewCurrent={actions.previewCurrent}
          previewLoading={actions.previewLoading} previewError={actions.previewError}
          risksAcknowledged={actions.risksAcknowledged} onRisksAcknowledgedChange={actions.setRisksAcknowledged}
          batchSubmitting={actions.batchSubmitting} disableClientsReason={actions.disableClientsReason}
          mods={data?.mods || []} onClose={actions.closePreview}
          onRefresh={() => void actions.fetchPreview()} onSubmit={() => void actions.submitPreview()}
        />
      )}

      {actions.modAction && (
        <EnableModDialog
          modAction={actions.modAction} submitting={actions.modSubmitting} working={actions.working}
          busy={busy} writable={writable} actionStale={actions.actionStale}
          actionMod={actions.actionMod} error={actions.modActionError}
          onClose={() => { if (!actions.modSubmitting) actions.setModAction(null); }}
          onSubmit={() => void actions.submitModAction()}
        />
      )}

      {actions.impactAction && !upgrade.locked && (
        <ModImpactDialog
          instanceId={instanceId} file={actions.impactAction.file} modName={actions.impactAction.modName}
          iconUrl={actions.impactAction.iconUrl} action={actions.impactAction.action}
          onClose={() => actions.setImpactAction(null)}
          onSuccess={(changed, logId) => {
            const actionKind = actions.impactAction?.action;
            actions.setImpactAction(null);
            if (selected && changed.includes(selected) && actionKind === 'delete') setSelected(null);
            if (logId) { autoLog.current = true; setLogMinimized(false); autoLogTarget.current = logId; setLog(logId); }
            invalidateInventory();
          }}
        />
      )}

      {additionsOpen && (
        <ModAdditionsDialog
          instanceId={instanceId} mcVersion={mcVersion} loader={loader}
          initialMode={additions.additionsInitialMode} initialRelease={additions.initialRelease}
          initialTaskId={additions.additionsInitialTaskId} initialBatchId={additionsInitialBatchId}
          taskChangeKey={stream.live ? stream.token('tasks') : undefined}
          batchChangeKey={stream.live ? stream.token('batch') : undefined}
          streamPaused={!stream.enabled} onBatchSnapshot={onBatchSnapshot}
          initialPendingLocks={instancePendingLocks} onPendingLocksChange={handlePendingLocksChange}
          minimized={additions.additionsMinimized || upgrade.locked}
          onMinimize={additions.minimizeAdditions} onClose={additions.closeAdditions}
          onTaskStarted={task => {
            if (!additions.additionsOpenRef.current) return;
            setAdditionsTasks(previous => [task, ...previous.filter(item => item.id !== task.id)]);
            // Preserve uploads, batch state and idempotency locks while minimized.
            // An async completion must never reopen a dialog the user has minimized.
            if ((task.kind === 'install' || task.kind === 'recovery_accept') && !additions.additionsMinimizedRef.current) {
              additions.setAdditionsMinimized(true);
              setLogMinimized(false);
            }
            if (task.log_id || task.id) {
              autoLog.current = true;
              autoLogTarget.current = task.log_id || task.id;
              setLog(autoLogTarget.current);
            }
            setTaskRefresh(v => v + 1);
          }}
        />
      )}

      {actions.metadataOpen && (
        <ClearMetadataDialog
          submitting={actions.metadataSubmitting} working={actions.working} busy={busy}
          error={actions.metadataError}
          onClose={() => { if (!actions.metadataSubmitting) actions.setMetadataOpen(false); }}
          onConfirm={() => void actions.clearMetadata()}
        />
      )}

      {detail && !awaitingCreate && (
        <ModDetailsDialog
          key={`${instanceId}:${detail.file}`} mod={detail} allMods={data?.mods || []}
          onSelectMod={setSelected} groups={duplicateByFile.get(detail.file) || []}
          fact={data?.diagnostic?.local_facts?.find(item => item.file === detail.file)}
          onUpgrade={() => { if (!upgradeDisabled) { upgrade.clearError(); setUpgradeSource(detail); } }}
          upgradeBlocked={
            upgradeDisabled ? addTitle || '请先结束当前任务' : detail.is_bridge ? '托管 Bridge 不能在此升级' : !detail.hashes.sha512 ? '请先更新模组信息' : undefined
          }
          base={base} onClose={() => setSelected(null)}
        />
      )}

      <ModsUpgradeDialogs
        instanceId={instanceId} mcVersion={mcVersion} loader={loader} serverState={serverState}
        writable={writable} mods={data?.mods || []} upgrade={upgrade}
        upgradeSource={upgradeSource} setUpgradeSource={setUpgradeSource}
        awaitingCreate={awaitingCreate} setAwaitingCreate={setAwaitingCreate}
        seenUpgrade={seenUpgrade} setSeenUpgrade={setSeenUpgrade}
        upgradeDisabled={upgradeDisabled} liveUpgrade={liveUpgrade}
        onClearSelected={() => setSelected(null)} onOpenMutation={openMutation}
      />
    </section>
  );
};
