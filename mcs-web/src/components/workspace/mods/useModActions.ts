import { useEffect, useMemo, useRef, useState } from 'react';
import { hasRiskSummary, matchesClientScope, type DisablePreview } from '../clientDisablePlan';
import { ApiFailure, requestModApi, type Mod, type ModsInformation } from './modsTypes';

export interface ImpactActionState {
  file: string;
  modName?: string;
  iconUrl?: string;
  action: 'disable' | 'delete';
}

interface UseModActionsParams {
  base: string;
  data: ModsInformation | null;
  setData: React.Dispatch<React.SetStateAction<ModsInformation | null>>;
  selected: string | null;
  setSelected: React.Dispatch<React.SetStateAction<string | null>>;
  setLog: React.Dispatch<React.SetStateAction<string | null>>;
  setLogMinimized: React.Dispatch<React.SetStateAction<boolean>>;
  autoLog: React.MutableRefObject<boolean>;
  autoLogTarget: React.MutableRefObject<string | null>;
  statusReady: boolean;
  statusError: string;
  upgradeLocked: boolean;
  busy: boolean;
  writable: boolean;
  readError: string;
  recoveryNeeded: boolean;
  candidates: Set<string>;
  enabledFiles: Set<string>;
  setTaskRefresh: React.Dispatch<React.SetStateAction<number>>;
  setSyncRefresh: React.Dispatch<React.SetStateAction<number>>;
  invalidateInventory: () => void;
  reloadMutations: () => void;
  showMutationResult: (result?: { unified_operation_id?: string; log_id?: string; id?: string }) => void;
}

export function useModActions({
  base,
  data,
  setData,
  selected,
  setSelected,
  setLog,
  setLogMinimized,
  autoLog,
  autoLogTarget,
  statusReady,
  statusError,
  upgradeLocked,
  busy,
  writable,
  readError,
  recoveryNeeded,
  candidates,
  enabledFiles,
  setTaskRefresh,
  setSyncRefresh,
  invalidateInventory,
  reloadMutations,
  showMutationResult,
}: UseModActionsParams) {
  const [error, setError] = useState('');
  const [working, setWorking] = useState(false);

  // Clear metadata modal
  const [metadataOpen, setMetadataOpen] = useState(false);
  const [metadataError, setMetadataError] = useState('');
  const metadataSubmitting = useRef(false);

  // Single mod enable modal
  const [modAction, setModAction] = useState<{ mod: Mod; kind: 'enable'; forceReason?: string } | null>(null);
  const [modActionError, setModActionError] = useState('');
  const modSubmitting = useRef(false);

  // Cascade impact dialog for disable / delete
  const [impactAction, setImpactAction] = useState<ImpactActionState | null>(null);

  // Disable clients batch preview
  const [previewOpen, setPreviewOpen] = useState(false);
  const [preview, setPreview] = useState<DisablePreview | null>(null);
  const [risksAcknowledged, setRisksAcknowledged] = useState(false);
  const [previewLoading, setPreviewLoading] = useState(false);
  const [previewError, setPreviewError] = useState('');
  const previewController = useRef<AbortController | null>(null);
  const batchSubmitting = useRef(false);

  const requestSubmitting = useRef(false);
  const epoch = useRef(0);

  useEffect(
    () => () => {
      epoch.current += 1;
      previewController.current?.abort();
    },
    []
  );

  const hasDiagnostic = !!data?.diagnostic?.operation_id;
  const previewCurrent = useMemo(
    () => !!preview && matchesClientScope(preview, data?.diagnostic?.operation_id, candidates, enabledFiles),
    [preview, data, candidates, enabledFiles]
  );

  const disableClientsReason = readError
    ? '请先刷新模组信息'
    : !hasDiagnostic
    ? '请先完成模组信息分析，再预览停用清单'
    : data?.diagnostic?.client_batch_scope_schema !== 1
    ? '请重新运行“模组信息分析”，核实完整停用范围'
    : working || busy
    ? '请等待当前任务完成'
    : !writable
    ? recoveryNeeded
      ? '请先解决实例恢复状态'
      : '请先停止实例'
    : !candidates.size
    ? '模组信息分析未发现可停用的客户端模组'
    : '';

  const act = async (path: string, method = 'POST', body: unknown = {}, after?: (result: any) => void) => {
    if (requestSubmitting.current || working || !statusReady || statusError || upgradeLocked) return;
    const refreshTask = path.startsWith('/additions/') ? setTaskRefresh : setSyncRefresh;
    requestSubmitting.current = true;
    const current = epoch.current;
    setWorking(true);
    setError('');
    try {
      const result = await requestModApi<any>(`${base}${path}`, method, method === 'DELETE' ? undefined : body);
      if (current !== epoch.current) return;
      after?.(result);
      if ((result?.id || result?.log_id) && !path.endsWith('/cancel')) {
        autoLog.current = true;
        setLogMinimized(false);
        autoLogTarget.current = result.log_id || result.id;
        setLog(autoLogTarget.current);
      }
      refreshTask(v => v + 1);
    } catch (cause) {
      if (current === epoch.current) {
        setError(cause instanceof Error ? cause.message : '操作失败');
        refreshTask(v => v + 1);
      }
    } finally {
      if (current === epoch.current) {
        requestSubmitting.current = false;
        setWorking(false);
      }
    }
  };

  const closePreview = () => {
    if (batchSubmitting.current) return;
    previewController.current?.abort();
    setPreviewOpen(false);
    setPreview(null);
    setPreviewLoading(false);
  };

  const fetchPreview = async () => {
    if (batchSubmitting.current || !!disableClientsReason) return;
    const current = epoch.current;
    previewController.current?.abort();
    const controller = new AbortController();
    previewController.current = controller;
    setRisksAcknowledged(false);
    setPreviewOpen(true);
    setPreview(null);
    setPreviewError('');
    setPreviewLoading(true);
    try {
      const plan = await requestModApi<DisablePreview>(
        `${base}/disable-clients/preview`,
        'GET',
        undefined,
        controller.signal
      );
      if (controller.signal.aborted || current !== epoch.current) return;
      if (!hasRiskSummary(plan)) throw new Error('清单缺少有效的依赖风险说明，无法确认停用。请重新获取清单。');
      if (plan.report_id !== data?.diagnostic?.operation_id) {
        throw new Error('清单与当前分析报告不一致，请重新获取清单。');
      }
      if (!matchesClientScope(plan, data?.diagnostic?.operation_id, candidates, enabledFiles)) {
        throw new Error('清单与当前模组范围不符，或缺少级联停用的依赖原因。请重新获取清单后核对。');
      }
      setPreview(plan);
    } catch (cause) {
      if (controller.signal.aborted || current !== epoch.current) return;
      invalidateInventory();
      // A conflict can mean a stale report, incomplete evidence, a protected file,
      // or a busy instance. Keep the server's reason rather than guessing from 409.
      setPreview(null);
      setPreviewError(
        cause instanceof TypeError
          ? '未能读取停用清单，请检查连接后重新获取。'
          : cause instanceof Error
          ? cause.message
          : '读取停用清单失败，请重新获取。'
      );
    } finally {
      if (!controller.signal.aborted && current === epoch.current) setPreviewLoading(false);
    }
  };

  const submitPreview = async () => {
    if (
      !preview ||
      !previewCurrent ||
      (preview.requires_ack && !risksAcknowledged) ||
      batchSubmitting.current ||
      previewLoading ||
      !!disableClientsReason
    ) {
      return;
    }
    const current = epoch.current;
    batchSubmitting.current = true;
    setWorking(true);
    setPreviewError('');
    try {
      const result = await requestModApi<{ log_id?: string; id?: string; unified_operation_id?: string }>(
        `${base}/disable-clients`,
        'POST',
        {
          confirmation_token: preview.confirmation_token,
          ...(preview.requires_ack && risksAcknowledged ? { acknowledge_incomplete: true } : {}),
        }
      );
      if (current !== epoch.current) return;
      setPreviewOpen(false);
      setPreview(null);
      showMutationResult(result);
      invalidateInventory();
    } catch (cause) {
      if (current !== epoch.current) return;
      setPreview(null);
      setPreviewError(
        cause instanceof ApiFailure
          ? cause.message
          : '未能确认停用结果。请先核对模组状态和操作记录，再决定是否重新获取清单。'
      );
      invalidateInventory();
    } finally {
      if (current === epoch.current) {
        batchSubmitting.current = false;
        setWorking(false);
      }
    }
  };

  const openModAction = (mod: Mod, kind: 'enable' | 'disable' | 'delete') => {
    if (kind === 'disable' || kind === 'delete') {
      setImpactAction({
        file: mod.file,
        modName: mod.name,
        iconUrl: mod.icon_url,
        action: kind,
      });
      return;
    }
    setModActionError('');
    setModAction({ mod, kind });
  };

  const actionMod = data?.mods.find(mod => mod.file === modAction?.mod.file);
  const actionStale =
    !!modAction &&
    (!actionMod ||
      actionMod.enabled !== modAction.mod.enabled ||
      actionMod.hashes.sha1 !== modAction.mod.hashes.sha1 ||
      actionMod.hashes.sha512 !== modAction.mod.hashes.sha512);

  const submitModAction = async () => {
    if (
      !modAction ||
      modSubmitting.current ||
      working ||
      busy ||
      !writable ||
      actionStale ||
      !actionMod ||
      !actionMod.toggleable
    ) {
      return;
    }
    const current = epoch.current;
    const { mod, kind, forceReason } = modAction;
    modSubmitting.current = true;
    setWorking(true);
    setModActionError('');
    try {
      const result = await requestModApi<{ file?: string; log_id?: string; unified_operation_id?: string }>(
        `${base}/${encodeURIComponent(mod.file)}/enable`,
        'POST',
        forceReason ? { force: true } : {}
      );
      if (current !== epoch.current) return;
      setModAction(null);
      if (selected === mod.file) setSelected(result?.file || null);
      showMutationResult(result);
      invalidateInventory();
    } catch (cause) {
      if (current !== epoch.current) return;
      if (cause instanceof ApiFailure && cause.code === 'force_required') {
        setModAction({ mod, kind, forceReason: cause.message });
      } else if (cause instanceof ApiFailure && (cause.status === 409 || cause.status === 410)) {
        setModAction(null);
        setError('模组文件或依赖状态已变化，本次操作已失效，请重新核对模组状态。');
      } else {
        setModActionError(
          `${cause instanceof Error ? cause.message : '操作失败'}。如文件或状态已变化，请关闭对话框并刷新列表后重新确认。`
        );
        if (forceReason) setModAction({ mod, kind });
      }
      invalidateInventory();
    } finally {
      if (current === epoch.current) {
        modSubmitting.current = false;
        setWorking(false);
      }
    }
  };

  const clearMetadata = async () => {
    if (metadataSubmitting.current || working || busy) return;
    const current = epoch.current;
    metadataSubmitting.current = true;
    setWorking(true);
    setMetadataError('');
    try {
      await requestModApi(`${base}/metadata`, 'DELETE');
      if (current !== epoch.current) return;
      autoLog.current = false;
      setMetadataOpen(false);
      setSelected(null);
      setLog(null);
      setData(null);
      reloadMutations();
      invalidateInventory();
    } catch (cause) {
      if (current === epoch.current) setMetadataError(cause instanceof Error ? cause.message : '清理失败，请重试');
    } finally {
      if (current === epoch.current) {
        metadataSubmitting.current = false;
        setWorking(false);
      }
    }
  };

  return {
    error,
    working,
    hasDiagnostic,
    disableClientsReason,
    act,
    previewOpen,
    preview,
    previewCurrent,
    previewLoading,
    previewError,
    risksAcknowledged,
    setRisksAcknowledged,
    batchSubmitting: batchSubmitting.current,
    closePreview,
    fetchPreview,
    submitPreview,
    modAction,
    setModAction,
    modActionError,
    modSubmitting: modSubmitting.current,
    actionMod,
    actionStale,
    openModAction,
    submitModAction,
    impactAction,
    setImpactAction,
    metadataOpen,
    setMetadataOpen,
    metadataError,
    setMetadataError,
    metadataSubmitting: metadataSubmitting.current,
    clearMetadata,
  };
}
