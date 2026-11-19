import React, { useEffect, useState } from 'react';
import { ChevronLeft, ChevronRight, Coffee, Cpu, Layers, Package, Server } from 'lucide-react';
import { fetchJavaRuntime, isRealModpack, loaderDisplay, providerLabel, type InstanceSelectItem } from '../workspace/instanceTypes';
import { instanceLastError, stateVisual } from './InstanceSelector';

interface InstanceSidebarProps {
  instance: InstanceSelectItem | null;
  isOpen: boolean;
  onToggle: () => void;
  activity?: { running: number; blocked: number; cleanup_pending: number } | null;
  onOpenOperations?: () => void;
}

const InfoRow: React.FC<{ icon: React.ReactNode; label: string; value?: React.ReactNode }> = ({
  icon,
  label,
  value,
}) => {
  if (value === null || value === undefined || value === '') return null;
  return (
    <div className="flex items-center justify-between gap-2">
      <span className="text-[#8e9988] flex items-center gap-1.5 shrink-0">
        {icon}
        {label}:
      </span>
      <span className="text-[#e2e8dd] font-bold text-right break-all">{value}</span>
    </div>
  );
};

/**
 * Collapsible sidebar with the selected instance's real basic info. The two
 * concept groups are kept strictly separate:
 *   - `整合包信息` renders ONLY for a genuine modpack origin (`modpack_info`
 *     present and not `disabled`) and holds modpack metadata exclusively.
 *   - `运行环境` always renders (modpack or base server) and holds server/runtime
 *     facts only (Minecraft, loader, actual Java runtime).
 * Unknown values are omitted rather than fabricated.
 */
export const InstanceSidebar: React.FC<InstanceSidebarProps> = ({ instance, isOpen, onToggle, activity, onOpenOperations }) => {
  const [javaVersion, setJavaVersion] = useState<string | null>(null);

  // Java runtime from preflight; only shown when the ACTUAL runtime is reported.
  // Omitted entirely when unavailable — never a recommendation.
  useEffect(() => {
    const id = instance?.id;
    if (!id) {
      setJavaVersion(null);
      return;
    }
    let cancelled = false;
    setJavaVersion(null);
    const controller = new AbortController();
    (async () => {
      const version = await fetchJavaRuntime(id, controller.signal);
      if (!cancelled) setJavaVersion(version);
    })();
    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [instance?.id]);

  if (!instance) return null;

  const info = instance.modpack_info ?? null;
  const isModpack = isRealModpack(info);
  const loader = loaderDisplay(instance.loader, instance.loader_version);
  const provider = providerLabel(info?.provider);
  const visual = stateVisual(instance.state);
  const lastError = instanceLastError(instance);

  return (
    <aside
      className={`transition-all duration-200 ease-in-out shrink-0 relative flex flex-col ${
        isOpen ? 'w-72 sm:w-80' : 'w-12'
      }`}
    >
      <div className="mc-panel h-full flex flex-col overflow-hidden bg-[#1f241d] border-r-4 border-black">
        <div
          className={`bg-[#171a15] border-b-2 border-black flex ${
            isOpen ? 'items-center justify-between p-2.5' : 'flex-col items-center gap-2 p-2'
          }`}
        >
          {isOpen ? (
            <div className="flex items-center gap-2 overflow-hidden">
              <span className="w-2.5 h-2.5 bg-[#55ff55] inline-block shadow-inner shrink-0" />
              <span className="font-pixel text-[11px] text-[#e5c158] truncate">实例概览</span>
            </div>
          ) : (
            <Layers size={16} className="text-[#a4ad9f] shrink-0" />
          )}

          <button
            type="button"
            onClick={onToggle}
            aria-label={isOpen ? '收起实例概览' : '展开实例概览'}
            title={isOpen ? '收起实例概览' : '展开实例概览'}
            className="mc-btn mc-btn-gray !p-1 shrink-0 cursor-pointer"
          >
            {isOpen ? <ChevronLeft size={14} /> : <ChevronRight size={14} />}
          </button>
        </div>

        {isOpen && (
          <div className="p-3.5 space-y-4 overflow-y-auto flex-1 font-mono-code text-xs mc-scrollbar">
            {/* Instance identity */}
            <div className="mc-panel-sub p-3 space-y-2">
              <div className="text-[10px] text-[#717d6b] uppercase font-pixel">实例</div>
              <h3 className="font-bold text-sm text-[#f0f4ea] leading-snug break-words">{instance.name}</h3>
              <div className="flex items-center gap-2 pt-1">
                <span
                  className={`w-2 h-2 ${visual.dot} ${visual.pulse ? 'animate-pulse' : ''}`}
                />
                <span className={`font-pixel text-[10px] ${visual.text}`}>{instance.state}</span>
                {instance.pid ? (
                  <span className="text-[10px] text-[#7d8777] bg-[#121411] px-1 py-0.5 border border-black">
                    PID {instance.pid}
                  </span>
                ) : null}
              </div>
              {instance.state === 'CRASHED' && (
                <div className="text-[10px] text-[#ff6b6b] bg-[#2a1212] border border-[#5c1f1f] px-1.5 py-1 break-words">
                  {lastError ? `崩溃原因: ${lastError}` : '崩溃：进程异常退出，需确认后重启'}
                </div>
              )}
              <div className="text-[10px] text-[#7d8777] break-all">{instance.id}</div>
              {activity && (activity.running > 0 || activity.blocked > 0 || activity.cleanup_pending > 0) && (
                <button
                  type="button"
                  data-testid="sidebar-operation-activity"
                  onClick={onOpenOperations}
                  className="w-full text-left border border-[#46543b] bg-[#161c13] hover:border-[#87cf69] px-2 py-1.5 text-[10px] font-mono-code space-y-1 transition-colors"
                  title="查看实例非运行操作与事件"
                >
                  <div className="text-[#cdd6c6] font-bold">非运行操作活动</div>
                  <div className="flex flex-wrap gap-1.5">
                    {activity.running > 0 && <span className="text-[#8fdf76]">进行中 {activity.running}</span>}
                    {activity.blocked > 0 && <span className="text-[#e5c158]">阻断 {activity.blocked}</span>}
                    {activity.cleanup_pending > 0 && <span className="text-[#edb49a]">待清理 {activity.cleanup_pending}</span>}
                  </div>
                </button>
              )}
            </div>

            {/* Modpack identity — only for a genuine modpack origin. Holds
                modpack metadata exclusively; server/runtime facts live under
                运行环境 so the two concepts never mix. */}
            {isModpack && info && (
              <div className="space-y-1.5">
                <div className="text-[10px] text-[#717d6b] uppercase font-pixel px-1">整合包信息</div>
                <div className="mc-card p-2.5 space-y-2 text-[11px]">
                  <div className="flex items-center gap-2.5">
                    {info.icon_url ? (
                      <img
                        src={info.icon_url}
                        alt=""
                        className="w-10 h-10 object-cover border-2 border-black bg-[#151813] shrink-0"
                      />
                    ) : (
                      <div className="w-10 h-10 bg-[#26351f] border-2 border-black grid place-items-center shrink-0">
                        <Package size={18} className="text-[#80bf62]" />
                      </div>
                    )}
                    <div className="min-w-0">
                      <div className="text-[#f0f4ea] font-bold break-words leading-snug">
                        {info.project_name || '—'}
                      </div>
                      {info.project_slug && (
                        <div className="text-[10px] text-[#7d8777] break-all">{info.project_slug}</div>
                      )}
                    </div>
                  </div>
                  <InfoRow icon={<Package size={12} className="text-[#e5c158]" />} label="来源" value={provider} />
                  <InfoRow
                    icon={<Layers size={12} className="text-[#e5c158]" />}
                    label="整合包版本"
                    value={info.version_name}
                  />
                </div>
              </div>
            )}

            {/* Runtime environment — always shown, for both a modpack and a
                base server. Server/runtime facts only; unknown values omitted. */}
            <div className="space-y-1.5">
              <div className="text-[10px] text-[#717d6b] uppercase font-pixel px-1">运行环境</div>
              <div className="mc-card p-2.5 space-y-2 text-[11px]">
                <InfoRow
                  icon={<Server size={12} className="text-[#3b82f6]" />}
                  label="Minecraft"
                  value={instance.mc_version}
                />
                <InfoRow icon={<Cpu size={12} className="text-[#55ff55]" />} label="加载器" value={loader} />
                {javaVersion && (
                  <InfoRow
                    icon={<Coffee size={12} className="text-[#8fdf76]" />}
                    label="Java 运行时"
                    value={`Java ${javaVersion}`}
                  />
                )}
              </div>
            </div>
          </div>
        )}
      </div>
    </aside>
  );
};
