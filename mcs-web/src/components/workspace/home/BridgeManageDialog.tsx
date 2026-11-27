import React from 'react';
import {
  AlertCircle,
  AlertTriangle,
  CheckCircle2,
  Loader2,
  RefreshCw,
} from 'lucide-react';
import {
  MIN_SUPPORTED_MC_VERSION,
  type McVersionPolicyEvaluation,
} from '../../../utils/mc-version-policy';
import { BridgeRecommendationList } from '../BridgeRecommendationList';
import { WorkspaceDialog } from '../WorkspaceDialog';
import { groupBridgeArtifacts } from '../bridgeArtifactList';
import { loaderDisplay, type InstanceSelectItem } from '../instanceTypes';
import {
  formatBridgeReason,
  type BridgeArtifactItem,
  type BridgeStatus,
  type MetricsResponse,
} from './types';

interface BridgeManageDialogProps {
  instance: InstanceSelectItem;
  loaderSlug: string;
  isVanilla: boolean;
  running: boolean;
  deleteBlocked: boolean;
  metrics: MetricsResponse | null;
  bridgeStatus: BridgeStatus | null;
  bridgeArtifacts: BridgeArtifactItem[];
  bridgeArtifactsLoading: boolean;
  bridgeArtifactsError: string;
  bridgeShowAllLoaders: boolean;
  onToggleShowAllLoaders: () => void;
  bridgeShowOtherMc: boolean;
  onToggleShowOtherMc: () => void;
  bridgeBusy: string | null;
  bridgeActionError: string;
  effectiveBridgePolicy: McVersionPolicyEvaluation | null;
  isLegacyBridgeMc: boolean;
  onReloadArtifacts: () => void;
  onInstallArtifact: (artifactId?: string) => void;
  onUninstallBridge: () => void;
  onClose: () => void;
}

export const BridgeManageDialog: React.FC<BridgeManageDialogProps> = ({
  instance,
  loaderSlug,
  isVanilla,
  running,
  deleteBlocked,
  metrics,
  bridgeStatus,
  bridgeArtifacts,
  bridgeArtifactsLoading,
  bridgeArtifactsError,
  bridgeShowAllLoaders,
  onToggleShowAllLoaders,
  bridgeShowOtherMc,
  onToggleShowOtherMc,
  bridgeBusy,
  bridgeActionError,
  effectiveBridgePolicy,
  isLegacyBridgeMc,
  onReloadArtifacts,
  onInstallArtifact,
  onUninstallBridge,
  onClose,
}) => {
  const matchingArtifacts = bridgeArtifacts.filter((a) => a.loader === loaderSlug);
  const { current, other } = groupBridgeArtifacts(
    bridgeShowAllLoaders ? bridgeArtifacts : matchingArtifacts,
    instance.mc_version || '',
  );
  const visibleArtifacts = bridgeShowOtherMc ? [...current, ...other] : current;

  return (
    <WorkspaceDialog
      title={bridgeStatus?.installed ? '管理已安装桥接模组' : '安装桥接模组'}
      onClose={onClose}
      footer={
        <>
          {bridgeStatus?.installed ? (
            <button
              type="button"
              className="ui-btn mc-btn-red"
              disabled={deleteBlocked || !!bridgeBusy}
              title={
                bridgeBusy
                  ? '正在处理桥接操作'
                  : deleteBlocked
                    ? '请先停止实例后再卸载桥接模组'
                    : '卸载当前桥接模组'
              }
              onClick={onUninstallBridge}
            >
              {bridgeBusy === 'uninstall' ? '正在卸载…' : '卸载桥接模组'}
            </button>
          ) : (
            bridgeStatus?.compatible && (
              <button
                type="button"
                className="ui-btn mc-btn-green"
                disabled={deleteBlocked || !!bridgeBusy}
                title={
                  bridgeBusy
                    ? '正在处理桥接操作'
                    : deleteBlocked
                      ? '请先停止实例后再安装桥接模组'
                      : '安装推荐桥接版本'
                }
                onClick={() => onInstallArtifact()}
              >
                {bridgeBusy === 'auto' ? '正在安装…' : '安装推荐版本'}
              </button>
            )
          )}
          <button type="button" className="ui-btn" onClick={onClose}>
            返回
          </button>
        </>
      }
    >
      <div className="space-y-4">
        {/* Instance environment summary */}
        <div className="grid grid-cols-2 sm:grid-cols-4 gap-2 text-[11px] font-mono-code">
          <div className="border border-black bg-[#151813] px-3 py-2">
            <div className="text-[9px] text-[#717d6b]">当前实例</div>
            <div className="font-bold text-[#e2e8dd] truncate" title={instance.name}>
              {instance.name}
            </div>
          </div>
          <div className="border border-black bg-[#151813] px-3 py-2">
            <div className="text-[9px] text-[#717d6b]">Minecraft</div>
            <div className="font-bold text-[#e2e8dd]">{instance.mc_version || '—'}</div>
          </div>
          <div className="border border-black bg-[#151813] px-3 py-2">
            <div className="text-[9px] text-[#717d6b]">模组加载器</div>
            <div className="font-bold text-[#e5c158] flex items-center gap-1.5 flex-wrap">
              <span>{loaderDisplay(instance.loader, instance.loader_version) || 'Vanilla'}</span>
              {!instance.loader_version && !isVanilla && (
                <span className="text-[9px] text-[#f0b0b0] font-normal">(未记录版本)</span>
              )}
            </div>
          </div>
          <div className="border border-black bg-[#151813] px-3 py-2">
            <div className="text-[9px] text-[#717d6b]">当前桥接状态</div>
            <div className="font-bold text-[#8fdf76] break-words flex flex-wrap items-center gap-1.5">
              <span>
                {bridgeStatus?.installed
                  ? [
                      bridgeStatus.artifact_id || '已安装',
                      bridgeStatus.bridge_version && `v${bridgeStatus.bridge_version}`,
                    ]
                      .filter(Boolean)
                      .join(' · ')
                  : bridgeStatus
                    ? '未安装'
                    : '暂未获取状态'}
              </span>
              {bridgeStatus?.match_basis === 'verified' && (
                <span className="border border-[#2d5a2b] bg-[#142614] px-1 py-0.2 text-[9px] font-normal text-[#7be068]">
                  ✓ 实测
                </span>
              )}
              {bridgeStatus?.match_basis === 'optimistic_verified' && (
                <span className="border border-dashed border-[#2b6a82] bg-[#10232b] px-1 py-0.2 text-[9px] font-normal text-[#6cdbf0]">
                  ≈ 乐观
                </span>
              )}
            </div>
          </div>
        </div>

        {isLegacyBridgeMc && (
          <div className="border border-[#5a4a1e] bg-[#241f10] px-3 py-2 text-xs font-mono-code text-[#e5c158] flex items-center gap-2">
            <AlertTriangle size={14} className="shrink-0" />
            <span>
              MC {instance.mc_version} 低于{' '}
              {effectiveBridgePolicy?.min_supported_version || MIN_SUPPORTED_MC_VERSION}
              ，不支持官方 Bridge 自动验证；可手动选择下方工件安装。
            </span>
          </div>
        )}

        <div className="space-y-1 text-xs text-[#a4ad9f]">
          {!isLegacyBridgeMc && bridgeStatus && !bridgeStatus.compatible && (
            <p>{formatBridgeReason(bridgeStatus.reason, loaderSlug, instance.loader_version)}</p>
          )}
          {bridgeStatus?.installed && running && (
            <p>
              遥测连接：
              {metrics?.bridge?.stale
                ? '数据已过期'
                : metrics?.bridge?.connected
                  ? '已连接'
                  : '等待连接'}
            </p>
          )}
          <p>
            {deleteBlocked
              ? '请先停止实例，再安装、更换或卸载桥接模组。'
              : '安装或更换的桥接模组将在实例下次启动时加载。'}
          </p>
        </div>

        {bridgeActionError && (
          <div className="border-2 border-[#5c1f1f] bg-[#2a1212] px-3 py-2 text-[11px] font-mono-code text-[#ffb0b0] flex items-center gap-2">
            <AlertCircle size={14} className="text-[#ff6b6b] shrink-0" />
            <span>{bridgeActionError}</span>
          </div>
        )}

        {!bridgeArtifactsLoading && (
          <BridgeRecommendationList instanceId={instance.id} mcVersion={instance.mc_version} />
        )}

        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[#2c3329] pb-2.5 text-[11px] font-mono-code">
          <div className="text-[#cdd6c6]">
            匹配 MC <span className="text-[#e5c158] font-bold">{instance.mc_version || '未知'}</span>
            （{bridgeShowAllLoaders ? '全部加载器' : loaderSlug.toUpperCase()}）：
            <span className="text-[#8fdf76] font-bold">{current.length}</span> 个
          </div>
          <div className="flex items-center gap-2">
            {bridgeArtifacts.length > matchingArtifacts.length && (
              <button
                type="button"
                onClick={onToggleShowAllLoaders}
                className="mc-btn mc-btn-gray text-[10px] py-1 px-2.5"
              >
                {bridgeShowAllLoaders
                  ? `仅看 ${loaderSlug.toUpperCase()} (${matchingArtifacts.length})`
                  : `显示全部加载器 (${bridgeArtifacts.length})`}
              </button>
            )}
            <button
              type="button"
              onClick={onReloadArtifacts}
              disabled={bridgeArtifactsLoading}
              className="mc-btn mc-btn-gray text-[10px] py-1 px-2.5 flex items-center gap-1"
            >
              <RefreshCw size={11} className={bridgeArtifactsLoading ? 'animate-spin' : ''} /> 刷新列表
            </button>
          </div>
        </div>

        {!bridgeArtifactsLoading && !bridgeArtifactsError && other.length > 0 && (
          <button
            type="button"
            aria-expanded={bridgeShowOtherMc}
            onClick={onToggleShowOtherMc}
            className="mc-btn mc-btn-gray text-[11px] py-1 px-2.5"
          >
            {bridgeShowOtherMc ? '收起其他' : '显示其他'} MC 版本（{other.length}）
          </button>
        )}

        {bridgeArtifactsLoading ? (
          <div className="py-10 flex items-center justify-center gap-2 text-xs font-mono-code text-[#8e9988]">
            <Loader2 size={15} className="animate-spin text-[#8fdf76]" /> 正在加载可用桥接工件…
          </div>
        ) : bridgeArtifactsError ? (
          <div className="border-2 border-[#5c1f1f] bg-[#2a1212] p-3 text-xs font-mono-code text-[#ffb0b0]">
            加载失败：{bridgeArtifactsError}
          </div>
        ) : visibleArtifacts.length === 0 ? (
          <div className="border border-black bg-[#151813] p-6 text-center text-xs font-mono-code text-[#8e9988]">
            {isLegacyBridgeMc
              ? `暂无可用的桥接工件。历史版本（< ${effectiveBridgePolicy?.min_supported_version || MIN_SUPPORTED_MC_VERSION}）不支持自动验证，可先导入桥接文件后手动选择。`
              : `此实例当前没有可安装的桥接工件。请在「Bridge 兼容性验证」里验证 MC ${instance.mc_version || '未知版本'} 与此加载器的确切组合。`}
          </div>
        ) : (
          <div className="space-y-2.5">
            {visibleArtifacts.map((art) => {
              const isCurrent =
                bridgeStatus?.installed && bridgeStatus.artifact_id === art.artifact_id;
              const sameLoader = art.loader === loaderSlug;
              const isInstalling = bridgeBusy === art.artifact_id;
              const isDirect =
                art.verified === true ||
                art.verification_kind === 'direct' ||
                art.basis === 'verified';
              const isOptimistic =
                !isDirect &&
                (art.optimistic_verified === true ||
                  art.verification_kind === 'optimistic' ||
                  art.basis === 'optimistic_verified');
              const bounds = art.optimistic_bounds;
              return (
                <div
                  key={art.artifact_id}
                  data-testid="bridge-artifact-option"
                  data-artifact-id={art.artifact_id}
                  className={`border-2 p-3.5 transition-colors flex flex-col sm:flex-row sm:items-center justify-between gap-3 font-mono-code ${
                    isCurrent
                      ? 'border-[#3a7a30] bg-[#162414]'
                      : 'border-black bg-[#161914] hover:border-[#3b4736]'
                  }`}
                >
                  <div className="min-w-0 space-y-1.5">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="font-bold text-xs text-[#f0f4ea] break-all">
                        {art.artifact_id}
                      </span>
                      <span className="border border-[#3b4238] bg-[#10120e] px-1.5 py-0.5 text-[10px] text-[#8fdf76]">
                        v{art.bridge_version}
                      </span>
                      <span className="border border-[#4d4224] bg-[#231d10] px-1.5 py-0.5 font-pixel text-[8px] text-[#e5c158] uppercase">
                        {art.loader}
                      </span>
                      {isDirect && (
                        <span className="border border-[#2d5a2b] bg-[#142614] px-1.5 py-0.5 text-[10px] text-[#7be068]">
                          ✓ 实测
                        </span>
                      )}
                      {isOptimistic && (
                        <span
                          className="border border-dashed border-[#2b6a82] bg-[#10232b] px-1.5 py-0.5 text-[10px] text-[#6cdbf0]"
                          title={
                            bounds
                              ? `由边界 ${bounds.low} ↔ ${bounds.high} 实测乐观推断`
                              : '由同系列首尾版本实测乐观推断'
                          }
                        >
                          ≈ 乐观{bounds ? ` (${bounds.low}↔${bounds.high})` : ''}
                        </span>
                      )}
                      {isCurrent && (
                        <span className="border border-[#2d5a2b] bg-[#142614] px-1.5 py-0.5 font-pixel text-[8px] text-[#7be068]">
                          当前已安装
                        </span>
                      )}
                    </div>
                    <div className="flex flex-wrap gap-x-4 gap-y-1 text-[11px] text-[#a4ad9f]">
                      <span>
                        支持 MC: <strong className="text-[#e2e8dd]">{art.mc_versions.join(' / ')}</strong>
                      </span>
                      <span>
                        加载器范围:{' '}
                        <strong className="text-[#e2e8dd]">{art.loader_versions.join(' / ')}</strong>
                      </span>
                      <span>
                        最低 Java: <strong className="text-[#8fdf76]">Java {art.java_major}+</strong>
                      </span>
                      {art.size > 0 && <span>大小: {(art.size / 1024).toFixed(1)} KB</span>}
                    </div>
                  </div>

                  <div className="shrink-0 flex items-center gap-2">
                    <button
                      type="button"
                      data-testid="bridge-artifact-install-btn"
                      data-artifact-id={art.artifact_id}
                      disabled={!bridgeStatus || !sameLoader || deleteBlocked || bridgeBusy !== null}
                      onClick={() => onInstallArtifact(art.artifact_id)}
                      title={
                        !sameLoader
                          ? `加载器不匹配（实例为 ${loaderSlug}，工件为 ${art.loader}）`
                          : deleteBlocked
                            ? '请先停止实例后再安装或更换桥接'
                            : isCurrent
                              ? '重新安装此桥接版本'
                              : '选择并安装此桥接版本'
                      }
                      className={`mc-btn text-[10px] py-1.5 px-3 flex items-center gap-1.5 disabled:opacity-50 ${
                        isCurrent ? 'mc-btn-gray' : 'mc-btn-green'
                      }`}
                    >
                      {isInstalling ? (
                        <Loader2 size={12} className="animate-spin" />
                      ) : (
                        <CheckCircle2 size={12} />
                      )}
                      {isCurrent
                        ? '重新安装'
                        : bridgeStatus?.installed
                          ? '更换为此版本'
                          : '选择并安装'}
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>
    </WorkspaceDialog>
  );
};
