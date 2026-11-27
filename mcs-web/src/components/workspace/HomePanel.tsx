import React, { useCallback, useEffect, useState } from 'react';
import type { InstanceSelectItem } from './instanceTypes';
import type { ActivitySummary, Operation } from './operationsTypes';
import { BridgeManageDialog } from './home/BridgeManageDialog';
import { DeleteInstanceDialog } from './home/DeleteInstanceDialog';
import { HeroCard } from './home/HeroCard';
import { LiveMetricsSection } from './home/LiveMetricsSection';
import { MetricsHistorySection } from './home/MetricsHistorySection';
import { OperationActivityCard } from './home/OperationActivityCard';
import { useBridgeManager } from './home/useBridgeManager';
import { useLiveMetrics } from './home/useHomeMetrics';
import type { ServerState } from './home/types';

export type { ServerState };

interface HomePanelProps {
  instance: InstanceSelectItem;
  serverState: ServerState;
  onOpenLogs?: () => void;
  onBasicInfoSaved: (iconChanged: boolean) => void;
  onManageMods?: () => void;
  onStart: () => void;
  onLifecycleAccepted: () => void;
  showToast: (message: string) => void;
  /** Notifies App that an instance was deleted so it can refresh and reselect. */
  onInstanceDeleted?: (id: string) => void;
  activity?: ActivitySummary | null;
  metricsVisible?: boolean;
  actionsUnavailable?: boolean;
  recentOperations?: Operation[];
  lifecycleOperation?: Operation | null;
  onOpenOperations?: () => void;
  onOpenOperation?: (operationId: string) => void;
}

export const HomePanel: React.FC<HomePanelProps> = ({
  instance,
  serverState,
  onOpenLogs,
  onBasicInfoSaved,
  onManageMods,
  onStart,
  onLifecycleAccepted,
  showToast,
  onInstanceDeleted,
  activity,
  metricsVisible = true,
  actionsUnavailable = false,
  recentOperations = [],
  lifecycleOperation,
  onOpenOperations,
  onOpenOperation,
}) => {
  const [deleteDialogOpen, setDeleteDialogOpen] = useState(false);
  const [deleteError, setDeleteError] = useState('');
  const [deleting, setDeleting] = useState(false);

  const running = serverState === 'RUNNING';
  const loaderSlug = (instance.loader ?? '').trim().toLowerCase();
  const isVanilla = loaderSlug === '' || loaderSlug === 'vanilla';

  // A running / transitioning instance must be stopped before it can be deleted.
  const deleteBlocked =
    actionsUnavailable ||
    !!lifecycleOperation ||
    serverState === 'RUNNING' ||
    serverState === 'STARTING' ||
    serverState === 'STOPPING';

  const { metrics, metricsError } = useLiveMetrics(
    instance.id,
    running,
    isVanilla,
    metricsVisible,
  );

  const bridge = useBridgeManager({
    instanceId: instance.id,
    mcVersion: instance.mc_version,
    loaderSlug,
    serverState,
    deleteBlocked,
    showToast,
  });

  useEffect(() => {
    setDeleteDialogOpen(false);
    setDeleteError('');
    setDeleting(false);
  }, [instance.id]);

  const deleteInstance = useCallback(async () => {
    if (deleteBlocked || deleting) return;
    setDeleting(true);
    setDeleteError('');
    try {
      const response = await fetch(`/api/instances/${encodeURIComponent(instance.id)}`, {
        method: 'DELETE',
        headers: {
          Origin: window.location.origin,
          'X-MCS-Request': '1',
        },
        credentials: 'include',
      });
      if (response.status === 204) {
        setDeleteDialogOpen(false);
        showToast('实例及其完整数据目录已删除');
        onInstanceDeleted?.(instance.id);
        return;
      }
      const body = await response.json().catch(() => null);
      const message =
        body && typeof body === 'object' && typeof (body as { message?: unknown }).message === 'string'
          ? (body as { message: string }).message
          : null;
      if (response.status === 409) {
        setDeleteError('需先停止实例');
        return;
      }
      setDeleteError(message || `删除失败：HTTP ${response.status}`);
    } catch (err) {
      setDeleteError(err instanceof Error ? err.message : '网络异常，删除未执行');
    } finally {
      setDeleting(false);
    }
  }, [deleteBlocked, deleting, instance.id, onInstanceDeleted, showToast]);

  return (
    <div className="flex flex-col gap-4">
      <HeroCard
        instance={instance}
        serverState={serverState}
        isVanilla={isVanilla}
        isLegacyBridgeMc={bridge.isLegacyBridgeMc}
        bridgeStatus={bridge.bridgeStatus}
        deleteBlocked={deleteBlocked}
        actionsUnavailable={actionsUnavailable}
        lifecycleOperation={lifecycleOperation}
        recentOperations={recentOperations}
        onBasicInfoSaved={onBasicInfoSaved}
        onManageMods={onManageMods}
        onStart={onStart}
        onLifecycleAccepted={onLifecycleAccepted}
        onOpenLogs={onOpenLogs}
        onOpenBridgeSelector={bridge.openBridgeSelector}
        onOpenDeleteDialog={() => {
          setDeleteError('');
          setDeleteDialogOpen(true);
        }}
        showToast={showToast}
      />

      <OperationActivityCard
        activity={activity}
        recentOperations={recentOperations}
        onOpenOperations={onOpenOperations}
        onOpenOperation={onOpenOperation}
      />

      {/* Runtime metrics — modded instances only, and only while running. */}
      {!isVanilla && running && (
        <LiveMetricsSection
          instanceId={instance.id}
          metrics={metrics}
          metricsError={metricsError}
        />
      )}

      {/* Time-series metrics history browser */}
      <MetricsHistorySection
        instanceId={instance.id}
        running={running}
        isVanilla={isVanilla}
        metricsVisible={metricsVisible}
      />

      {bridge.bridgeDialogOpen && (
        <BridgeManageDialog
          instance={instance}
          loaderSlug={loaderSlug}
          isVanilla={isVanilla}
          running={running}
          deleteBlocked={deleteBlocked}
          metrics={metrics}
          bridgeStatus={bridge.bridgeStatus}
          bridgeArtifacts={bridge.bridgeArtifacts}
          bridgeArtifactsLoading={bridge.bridgeArtifactsLoading}
          bridgeArtifactsError={bridge.bridgeArtifactsError}
          bridgeShowAllLoaders={bridge.bridgeShowAllLoaders}
          onToggleShowAllLoaders={() => bridge.setBridgeShowAllLoaders((v) => !v)}
          bridgeShowOtherMc={bridge.bridgeShowOtherMc}
          onToggleShowOtherMc={() => bridge.setBridgeShowOtherMc((v) => !v)}
          bridgeBusy={bridge.bridgeBusy}
          bridgeActionError={bridge.bridgeActionError}
          effectiveBridgePolicy={bridge.effectiveBridgePolicy}
          isLegacyBridgeMc={bridge.isLegacyBridgeMc}
          onReloadArtifacts={() => void bridge.loadBridgeArtifacts()}
          onInstallArtifact={(id) => void bridge.installBridgeArtifact(id)}
          onUninstallBridge={() => void bridge.uninstallBridge()}
          onClose={() => bridge.setBridgeDialogOpen(false)}
        />
      )}

      {deleteDialogOpen && (
        <DeleteInstanceDialog
          instanceId={instance.id}
          instanceName={instance.name}
          deleting={deleting}
          deleteBlocked={deleteBlocked}
          deleteError={deleteError}
          onConfirm={() => void deleteInstance()}
          onClose={() => setDeleteDialogOpen(false)}
        />
      )}
    </div>
  );
};
