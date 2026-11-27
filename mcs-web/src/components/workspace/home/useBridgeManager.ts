import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  evaluateMcVersion,
  type McVersionPolicyEvaluation,
} from '../../../utils/mc-version-policy';
import { groupBridgeArtifacts } from '../bridgeArtifactList';
import {
  normalizeBridgeArtifact,
  normalizeBridgeStatus,
  type BridgeArtifactItem,
  type BridgeStatus,
  type ServerState,
} from './types';

interface UseBridgeManagerArgs {
  instanceId: string;
  mcVersion?: string | null;
  loaderSlug: string;
  serverState: ServerState;
  deleteBlocked: boolean;
  showToast: (message: string) => void;
}

export function useBridgeManager({
  instanceId,
  mcVersion,
  loaderSlug,
  serverState,
  deleteBlocked,
  showToast,
}: UseBridgeManagerArgs) {
  const [bridgeStatus, setBridgeStatus] = useState<BridgeStatus | null>(null);
  const [bridgeDialogOpen, setBridgeDialogOpen] = useState(false);
  const [bridgeArtifacts, setBridgeArtifacts] = useState<BridgeArtifactItem[]>([]);
  const [bridgeMcPolicy, setBridgeMcPolicy] = useState<McVersionPolicyEvaluation | null>(null);
  const [bridgeArtifactsLoading, setBridgeArtifactsLoading] = useState(false);
  const [bridgeArtifactsError, setBridgeArtifactsError] = useState('');
  const [bridgeShowAllLoaders, setBridgeShowAllLoaders] = useState(false);
  const [bridgeShowOtherMc, setBridgeShowOtherMc] = useState(false);
  const [bridgeBusy, setBridgeBusy] = useState<string | null>(null);
  const [bridgeActionError, setBridgeActionError] = useState('');

  const effectiveBridgePolicy = useMemo<McVersionPolicyEvaluation | null>(() => {
    if (bridgeMcPolicy) return bridgeMcPolicy;
    if (
      bridgeStatus &&
      (typeof bridgeStatus.bridge_supported === 'boolean' ||
        typeof bridgeStatus.mc_supported === 'boolean')
    ) {
      const supported = bridgeStatus.bridge_supported ?? bridgeStatus.mc_supported ?? true;
      return evaluateMcVersion(mcVersion || '', {
        supported,
        bridge_supported: supported,
        reason: bridgeStatus.policy_reason ?? null,
        reason_code: bridgeStatus.policy_reason_code ?? null,
      });
    }
    return mcVersion ? evaluateMcVersion(mcVersion) : null;
  }, [bridgeMcPolicy, bridgeStatus, mcVersion]);

  const isLegacyBridgeMc = Boolean(effectiveBridgePolicy && !effectiveBridgePolicy.bridge_supported);

  const fetchBridgeStatus = useCallback(async (): Promise<BridgeStatus> => {
    const response = await fetch(`/api/instances/${encodeURIComponent(instanceId)}/bridge`, {
      method: 'GET',
      headers: { Accept: 'application/json' },
      credentials: 'include',
    });
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    const data = await response.json().catch(() => null);
    const status = normalizeBridgeStatus(data);
    if (!status) throw new Error('桥接状态响应格式无效');
    return status;
  }, [instanceId]);

  useEffect(() => {
    setBridgeStatus(null);
    setBridgeDialogOpen(false);
    setBridgeMcPolicy(null);
    setBridgeActionError('');
    setBridgeBusy(null);
  }, [instanceId]);

  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const status = await fetchBridgeStatus();
        if (!cancelled) setBridgeStatus(status);
      } catch {
        if (!cancelled) setBridgeStatus(null);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [fetchBridgeStatus, serverState]);

  const loadBridgeArtifacts = useCallback(async () => {
    setBridgeArtifactsLoading(true);
    setBridgeArtifactsError('');
    try {
      const response = await fetch(
        `/api/instances/${encodeURIComponent(instanceId)}/bridge/recommendations`,
        {
          method: 'GET',
          headers: { Accept: 'application/json' },
          credentials: 'include',
        },
      );
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      const body = await response.json().catch(() => null);
      const rawPolicy =
        body && typeof body === 'object' && body.mc_policy && typeof body.mc_policy === 'object'
          ? (body.mc_policy as McVersionPolicyEvaluation)
          : null;
      setBridgeMcPolicy(rawPolicy);
      const rawList =
        body && typeof body === 'object' && Array.isArray((body as { artifacts?: unknown }).artifacts)
          ? (body as { artifacts: unknown[] }).artifacts
          : [];
      const recommended = rawList
        .filter((row) => {
          if (!row || typeof row !== 'object') return false;
          const item = row as {
            verified?: boolean;
            optimistic_verified?: boolean;
            verification_kind?: string | null;
            basis?: string;
          };
          return (
            item.verified === true ||
            item.optimistic_verified === true ||
            item.verification_kind === 'direct' ||
            item.verification_kind === 'optimistic' ||
            item.basis === 'verified' ||
            item.basis === 'optimistic_verified' ||
            item.basis === 'declared' ||
            item.basis === 'optimistic'
          );
        })
        .map(normalizeBridgeArtifact)
        .filter((x): x is BridgeArtifactItem => x !== null);

      const legacyUnsupported = rawPolicy
        ? !rawPolicy.bridge_supported
        : Boolean(mcVersion && !evaluateMcVersion(mcVersion).bridge_supported);

      if (legacyUnsupported && recommended.length === 0) {
        const invRes = await fetch('/api/bridge/artifacts?inventory=true', {
          method: 'GET',
          headers: { Accept: 'application/json' },
          credentials: 'include',
        });
        if (invRes.ok) {
          const invBody = await invRes.json().catch(() => null);
          const invRaw =
            invBody &&
            typeof invBody === 'object' &&
            Array.isArray((invBody as { artifacts?: unknown }).artifacts)
              ? (invBody as { artifacts: unknown[] }).artifacts
              : [];
          const manualList = invRaw
            .map(normalizeBridgeArtifact)
            .filter((x): x is BridgeArtifactItem => x !== null);
          setBridgeArtifacts(manualList);
          const sameLoaderManual = manualList.filter((a) => a.loader === loaderSlug);
          const grouped = groupBridgeArtifacts(sameLoaderManual, mcVersion || '');
          if (grouped.current.length === 0 && grouped.other.length > 0) {
            setBridgeShowOtherMc(true);
          }
          return;
        }
      }

      setBridgeArtifacts(recommended);
    } catch (err) {
      setBridgeArtifactsError(err instanceof Error ? err.message : '加载桥接工件列表失败');
    } finally {
      setBridgeArtifactsLoading(false);
    }
  }, [instanceId, mcVersion, loaderSlug]);

  const openBridgeSelector = useCallback(() => {
    setBridgeActionError('');
    setBridgeShowAllLoaders(false);
    setBridgeShowOtherMc(false);
    setBridgeDialogOpen(true);
    void loadBridgeArtifacts();
  }, [loadBridgeArtifacts]);

  const installBridgeArtifact = useCallback(
    async (artifactId?: string) => {
      if (deleteBlocked || bridgeBusy) return;
      setBridgeBusy(artifactId || 'auto');
      setBridgeActionError('');
      try {
        const response = await fetch(`/api/instances/${encodeURIComponent(instanceId)}/bridge`, {
          method: 'POST',
          headers: {
            Accept: 'application/json',
            'Content-Type': 'application/json',
            Origin: window.location.origin,
            'X-MCS-Request': '1',
          },
          credentials: 'include',
          body: artifactId ? JSON.stringify({ artifact_id: artifactId }) : JSON.stringify({}),
        });
        const body = await response.json().catch(() => null);
        if (!response.ok) {
          const msg =
            body &&
            typeof body === 'object' &&
            typeof (body as { message?: unknown }).message === 'string'
              ? (body as { message: string }).message
              : `安装失败 (HTTP ${response.status})`;
          throw new Error(msg);
        }
        const status = await fetchBridgeStatus();
        setBridgeStatus(status);
        setBridgeDialogOpen(false);
        const installedId =
          (body &&
          typeof body === 'object' &&
          typeof (body as { artifact_id?: unknown }).artifact_id === 'string'
            ? (body as { artifact_id: string }).artifact_id
            : status.artifact_id) ||
          artifactId ||
          'Bridge';
        showToast(`已安装桥接模组：${installedId}`);
      } catch (err) {
        const message = err instanceof Error ? err.message : '安装桥接模组失败';
        setBridgeActionError(message);
        showToast(`桥接安装失败：${message}`);
      } finally {
        setBridgeBusy(null);
      }
    },
    [bridgeBusy, deleteBlocked, fetchBridgeStatus, instanceId, showToast],
  );

  const uninstallBridge = useCallback(async () => {
    if (deleteBlocked || bridgeBusy) return;
    setBridgeBusy('uninstall');
    setBridgeActionError('');
    try {
      const response = await fetch(`/api/instances/${encodeURIComponent(instanceId)}/bridge`, {
        method: 'DELETE',
        headers: {
          Accept: 'application/json',
          Origin: window.location.origin,
          'X-MCS-Request': '1',
        },
        credentials: 'include',
      });
      const body = await response.json().catch(() => null);
      if (!response.ok) {
        const msg =
          body &&
          typeof body === 'object' &&
          typeof (body as { message?: unknown }).message === 'string'
            ? (body as { message: string }).message
            : `卸载失败 (HTTP ${response.status})`;
        throw new Error(msg);
      }
      const status = await fetchBridgeStatus();
      setBridgeStatus(status);
      showToast('已卸载桥接模组');
    } catch (err) {
      const message = err instanceof Error ? err.message : '卸载桥接模组失败';
      setBridgeActionError(message);
      showToast(`卸载桥接失败：${message}`);
    } finally {
      setBridgeBusy(null);
    }
  }, [bridgeBusy, deleteBlocked, fetchBridgeStatus, instanceId, showToast]);

  return {
    bridgeStatus,
    bridgeDialogOpen,
    setBridgeDialogOpen,
    bridgeArtifacts,
    bridgeArtifactsLoading,
    bridgeArtifactsError,
    bridgeShowAllLoaders,
    setBridgeShowAllLoaders,
    bridgeShowOtherMc,
    setBridgeShowOtherMc,
    bridgeBusy,
    bridgeActionError,
    effectiveBridgePolicy,
    isLegacyBridgeMc,
    loadBridgeArtifacts,
    openBridgeSelector,
    installBridgeArtifact,
    uninstallBridge,
  };
}
