import { useEffect, useRef, useState } from 'react';
import type { TerrainTarget } from '../world/TerrainAction';
import type { ModsInformation, TerrainTrip, UnifiedTaskItem } from './modsTypes';

interface UseModAdditionsDialogParams {
  additionsOpen: boolean;
  setAdditionsOpen: React.Dispatch<React.SetStateAction<boolean>>;
  additionsInitialBatchId?: string;
  setAdditionsInitialBatchId: React.Dispatch<React.SetStateAction<string | undefined>>;
  terrainTrip?: TerrainTrip;
  upgradeLocked: boolean;
  upgradePosting: boolean;
  upgradeChecked: boolean;
  liveUpgrade: boolean;
  additionTask?: UnifiedTaskItem;
  pendingAddition: boolean;
  pendingAdditionBatch?: string | null;
  addDisabled: boolean;
  addTitle?: string;
  statusReady: boolean;
  inventoryReady: boolean;
  batchesReady: boolean;
  mutationsChecked: boolean;
  data: ModsInformation | null;
  onKeepMountedChange?: (keep: boolean) => void;
  onBackToWorld?: () => void;
  onMinimizeLog: () => void;
  onMinimizeMutations: () => void;
  onOpenLog: (task: { id: string; log_id?: string | null }) => void;
  onClearDialogBatch: () => void;
}

export function useModAdditionsDialog({
  additionsOpen,
  setAdditionsOpen,
  additionsInitialBatchId,
  setAdditionsInitialBatchId,
  terrainTrip,
  upgradeLocked,
  upgradePosting,
  upgradeChecked,
  liveUpgrade,
  additionTask,
  pendingAddition,
  pendingAdditionBatch,
  addDisabled,
  addTitle,
  statusReady,
  inventoryReady,
  batchesReady,
  mutationsChecked,
  data,
  onKeepMountedChange,
  onBackToWorld,
  onMinimizeLog,
  onMinimizeMutations,
  onOpenLog,
  onClearDialogBatch,
}: UseModAdditionsDialogParams) {
  const additionsOpenRef = useRef(additionsOpen);
  additionsOpenRef.current = additionsOpen;

  const [additionsMinimized, setAdditionsMinimized] = useState(false);
  const additionsMinimizedRef = useRef(additionsMinimized);
  additionsMinimizedRef.current = additionsMinimized;

  const [initialRelease, setInitialRelease] = useState<TerrainTarget>();
  const handledTerrain = useRef<TerrainTrip | null>(null);
  const [terrainNotice, setTerrainNotice] = useState('');
  const [additionsInitialTaskId, setAdditionsInitialTaskId] = useState<string | undefined>(undefined);
  const [additionsInitialMode, setAdditionsInitialMode] = useState<'menu' | 'catalog' | 'upload' | undefined>(
    undefined
  );

  useEffect(() => {
    onKeepMountedChange?.(additionsOpen || upgradePosting);
    return () => onKeepMountedChange?.(false);
  }, [additionsOpen, upgradePosting, onKeepMountedChange]);

  // Both entry points restore existing work before considering a new install.
  const openAddition = (target?: TerrainTarget, resumeOnly = false) => {
    if (upgradeLocked) return false;
    if (additionsOpen) {
      setAdditionsMinimized(false);
      return true;
    }
    if (additionTask) {
      onOpenLog(additionTask);
      return true;
    }
    if (!pendingAddition && (addDisabled || resumeOnly)) return false;
    setInitialRelease(pendingAddition ? undefined : target);
    setAdditionsInitialTaskId(undefined);
    setAdditionsInitialMode(undefined);
    setAdditionsInitialBatchId(pendingAddition ? pendingAdditionBatch || undefined : undefined);
    setAdditionsMinimized(false);
    setAdditionsOpen(true);
    return true;
  };

  // The world tab hands a selection to this owner, never to a second wizard.
  useEffect(() => {
    if (!terrainTrip || handledTerrain.current === terrainTrip || !upgradeChecked) return;
    if (liveUpgrade) {
      handledTerrain.current = terrainTrip;
      setTerrainNotice('请先结束模组升级');
      return;
    }
    if (
      !additionsOpen &&
      !pendingAddition &&
      (!statusReady || !inventoryReady || !batchesReady || !mutationsChecked || !data)
    ) {
      return;
    }
    handledTerrain.current = terrainTrip;
    const opened = openAddition(terrainTrip.target, !terrainTrip.target);
    setTerrainNotice(opened ? '' : addTitle || '当前无法添加模组');
  }, [
    terrainTrip,
    additionsOpen,
    pendingAddition,
    statusReady,
    inventoryReady,
    batchesReady,
    mutationsChecked,
    data,
    openAddition,
    addTitle,
    liveUpgrade,
    upgradeChecked,
  ]);

  const openAdditionsWithTask = (taskId: string) => {
    if (upgradeLocked) return;
    onMinimizeLog();
    onMinimizeMutations();
    if (additionsOpen) {
      setAdditionsMinimized(false);
      return;
    }
    setAdditionsMinimized(false);
    setAdditionsInitialBatchId(undefined);
    setAdditionsInitialTaskId(taskId);
    setAdditionsInitialMode(undefined);
    setAdditionsOpen(true);
  };

  const openAdditionsWithBatch = (batchId: string) => {
    if (upgradeLocked) return;
    onMinimizeLog();
    onMinimizeMutations();
    if (additionsOpen) {
      setAdditionsMinimized(false);
      return;
    }
    setAdditionsMinimized(false);
    setAdditionsInitialTaskId(undefined);
    setAdditionsInitialMode(undefined);
    setAdditionsInitialBatchId(batchId);
    setAdditionsOpen(true);
  };

  const openAdditionsWithUpload = () => {
    if (upgradeLocked) return;
    if (additionsOpen) {
      setAdditionsMinimized(false);
      return;
    }
    if (addDisabled) return;
    setAdditionsMinimized(false);
    setAdditionsInitialBatchId(undefined);
    setAdditionsInitialTaskId(undefined);
    setAdditionsInitialMode('upload');
    setAdditionsOpen(true);
  };

  const minimizeAdditions = () => {
    setAdditionsMinimized(true);
    onMinimizeLog();
    onMinimizeMutations();
  };

  const closeAdditions = () => {
    setAdditionsOpen(false);
    onClearDialogBatch();
    setInitialRelease(undefined);
    if (terrainTrip) onBackToWorld?.();
    setAdditionsInitialTaskId(undefined);
    setAdditionsInitialMode(undefined);
    setAdditionsInitialBatchId(undefined);
  };

  return {
    additionsOpen,
    additionsOpenRef,
    additionsMinimized,
    setAdditionsMinimized,
    additionsMinimizedRef,
    initialRelease,
    terrainNotice,
    additionsInitialTaskId,
    additionsInitialMode,
    additionsInitialBatchId,
    openAddition,
    openAdditionsWithTask,
    openAdditionsWithBatch,
    openAdditionsWithUpload,
    minimizeAdditions,
    closeAdditions,
  };
}
