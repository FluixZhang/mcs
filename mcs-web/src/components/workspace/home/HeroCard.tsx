import React from 'react';
import { AlertCircle, Loader2, Package, Play, Trash2 } from 'lucide-react';
import { MIN_SUPPORTED_MC_VERSION } from '../../../utils/mc-version-policy';
import { instanceLastError, stateVisual } from '../../layout/InstanceSelector';
import { InstanceBasicInfoEdit } from '../InstanceBasicInfoEdit';
import { LifecycleControls } from '../LifecycleControls';
import { isRealModpack, type InstanceSelectItem } from '../instanceTypes';
import type { Operation } from '../operationsTypes';
import type { BridgeStatus, ServerState } from './types';

interface HeroCardProps {
  instance: InstanceSelectItem;
  serverState: ServerState;
  isVanilla: boolean;
  isLegacyBridgeMc: boolean;
  bridgeStatus: BridgeStatus | null;
  deleteBlocked: boolean;
  actionsUnavailable: boolean;
  lifecycleOperation?: Operation | null;
  recentOperations: Operation[];
  onBasicInfoSaved: (iconChanged: boolean) => void;
  onManageMods?: () => void;
  onStart: () => void;
  onLifecycleAccepted: () => void;
  onOpenLogs?: () => void;
  onOpenBridgeSelector: () => void;
  onOpenDeleteDialog: () => void;
  showToast: (message: string) => void;
}

export const HeroCard: React.FC<HeroCardProps> = ({
  instance,
  serverState,
  isVanilla,
  isLegacyBridgeMc,
  bridgeStatus,
  deleteBlocked,
  actionsUnavailable,
  lifecycleOperation,
  recentOperations,
  onBasicInfoSaved,
  onManageMods,
  onStart,
  onLifecycleAccepted,
  onOpenLogs,
  onOpenBridgeSelector,
  onOpenDeleteDialog,
  showToast,
}) => {
  const info = instance.modpack_info ?? null;
  const isModpack = isRealModpack(info);
  const running = serverState === 'RUNNING';
  const visual = stateVisual(serverState);
  const lastError = instanceLastError(instance);
  const displayedIcon = instance.icon_url || (isModpack ? info?.icon_url : null);

  return (
    <div className="mc-panel p-4 sm:p-5">
      <div className="flex flex-col sm:flex-row sm:items-start gap-4">
        <div className="shrink-0">
          {displayedIcon ? (
            <img
              src={displayedIcon}
              alt=""
              className="w-20 h-20 object-cover border-2 border-black bg-[#151813]"
            />
          ) : (
            <div className="w-20 h-20 bg-[#26351f] border-2 border-black grid place-items-center">
              <Package size={30} className="text-[#80bf62]" />
            </div>
          )}
        </div>

        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2 flex-wrap">
            <h2 className="font-pixel text-sm text-[#e5c158] break-words">{instance.name}</h2>
            {instance.syncing_mod_info && (
              <button
                type="button"
                onClick={onManageMods}
                className="inline-flex items-center gap-1.5 rounded border border-[#245c73] bg-[#0f232b] px-2 py-1 text-[10px] text-[#5fd4f0]"
              >
                <Loader2 size={12} className="animate-spin" />
                正在同步模组信息
              </button>
            )}
            <span className={`text-[9px] font-pixel border px-1.5 py-0.5 ${visual.badge}`}>
              {visual.label}
            </span>
          </div>
          <div className="text-[10px] font-mono-code text-[#8e9988] mt-1">实例 ID: {instance.id}</div>

          <div className="flex flex-wrap items-center gap-2 mt-4">
            <InstanceBasicInfoEdit
              key={instance.id}
              instance={instance}
              currentIcon={displayedIcon}
              onSaved={onBasicInfoSaved}
            />
            {!running &&
              (serverState === 'CRASHED' ? (
                <button
                  type="button"
                  onClick={onStart}
                  disabled={actionsUnavailable || !!lifecycleOperation}
                  className="mc-btn mc-btn-red text-[10px] py-1.5 px-3 flex items-center gap-1.5 disabled:opacity-50"
                  title={
                    actionsUnavailable
                      ? '工作区暂未同步，请稍后重试'
                      : lifecycleOperation
                        ? '已有启停操作进行中'
                        : '先确认崩溃进程已停止，再重新启动实例'
                  }
                >
                  <AlertCircle size={12} /> 确认崩溃并重启
                </button>
              ) : (
                <button
                  type="button"
                  onClick={onStart}
                  disabled={
                    actionsUnavailable ||
                    !!lifecycleOperation ||
                    serverState === 'STARTING' ||
                    serverState === 'STOPPING'
                  }
                  title={
                    actionsUnavailable
                      ? '工作区暂未同步，请稍后重试'
                      : lifecycleOperation
                        ? '已有启停操作进行中'
                        : serverState === 'STARTING'
                          ? '实例正在启动中'
                          : serverState === 'STOPPING'
                            ? '实例正在停止中'
                            : '启动实例'
                  }
                  className="mc-btn mc-btn-green text-[10px] py-1.5 px-3 flex items-center gap-1.5 disabled:opacity-50"
                >
                  <Play size={12} /> 启动
                </button>
              ))}
            <LifecycleControls
              key={`${instance.id}:${running}`}
              instanceId={instance.id}
              name={instance.name}
              operation={lifecycleOperation}
              snapshotToken={recentOperations}
              running={running}
              onAccepted={onLifecycleAccepted}
              showToast={showToast}
            />

            {/* 删除实例（危险操作）：运行/过渡中的实例需先停止。置于操作行最右侧。 */}
            <div className="ml-auto flex items-center gap-2 flex-wrap">
              {!isVanilla && (
                <button
                  type="button"
                  onClick={onOpenBridgeSelector}
                  aria-haspopup="dialog"
                  title={
                    isLegacyBridgeMc
                      ? `MC ${instance.mc_version} (< ${MIN_SUPPORTED_MC_VERSION}) 仅支持手动选择桥接模组`
                      : undefined
                  }
                  className="mc-btn mc-btn-gray text-[10px] py-1.5 px-3 flex items-center gap-1.5"
                >
                  <Package size={12} />{' '}
                  {bridgeStatus?.installed ? '管理已安装桥接模组' : '安装桥接模组'}
                </button>
              )}
              <button
                type="button"
                onClick={onOpenDeleteDialog}
                disabled={deleteBlocked}
                title={
                  actionsUnavailable
                    ? '工作区暂未同步，暂不可删除'
                    : lifecycleOperation
                      ? '已有启停操作进行中，请稍候'
                      : deleteBlocked
                        ? '请先停止实例后再删除'
                        : '删除该实例'
                }
                className="mc-btn mc-btn-red text-[10px] py-1.5 px-3 flex items-center gap-1.5 disabled:opacity-50"
              >
                <Trash2 size={12} /> 删除实例
              </button>
            </div>
          </div>

          {serverState === 'CRASHED' && (
            <div className="mt-3 border-2 border-[#5c1f1f] bg-[#2a1212] px-3 py-2 text-[11px] font-mono-code text-[#ffb0b0] flex items-start gap-2">
              <AlertCircle size={14} className="text-[#ff6b6b] mt-0.5 shrink-0" />
              <div className="min-w-0">
                <div className="font-bold text-[#ff6b6b]">实例已崩溃</div>
                <div className="mt-0.5 break-words">
                  {lastError
                    ? lastError
                    : '服务端进程异常退出。请确认崩溃进程已停止后重新启动。'}
                  <div className="mt-1 text-[#d2b4a9]">控制台已保留退出前输出。</div>
                  {onOpenLogs && (
                    <button
                      type="button"
                      onClick={onOpenLogs}
                      className="mt-1 underline hover:text-white"
                    >
                      查看运行日志与异常堆栈
                    </button>
                  )}
                </div>
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
};
