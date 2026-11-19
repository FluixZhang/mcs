import { formatInstanceError } from '../../utils/instance-errors';
import React, { useState, useRef, useEffect } from 'react';
import { ChevronDown, PlusSquare } from 'lucide-react';
import { isRealModpack, loaderLabel, providerLabel, type InstanceSelectItem } from '../workspace/instanceTypes';

export type { InstanceSelectItem };

/**
 * Canonical state → colour mapping shared across the workspace (list, sidebar
 * and hero). Keeping it in one place guarantees RUNNING/STOPPED/CRASHED stay
 * visually distinct everywhere the backend state is rendered.
 */
export interface StateVisual {
  /** Human label for badges / hero. */
  label: string;
  /** Text-colour utility. */
  text: string;
  /** Status-dot background utility. */
  dot: string;
  /** Badge border + background + text utilities. */
  badge: string;
  /** Whether the status dot pulses (active / transitional states). */
  pulse: boolean;
}

/** Maps the upper-case backend state (`RUNNING`/`CRASHED`/…) to its palette. */
export function stateVisual(state: string | null | undefined): StateVisual {
  switch ((state ?? '').toUpperCase()) {
    case 'RUNNING':
      return {
        label: '运行中',
        text: 'text-[#55ff55]',
        dot: 'bg-[#55ff55]',
        badge: 'border-[#2b5924] bg-[#183014] text-[#55ff55]',
        pulse: true,
      };
    case 'STARTING':
      return {
        label: '启动中',
        text: 'text-[#e5c158]',
        dot: 'bg-[#e5c158]',
        badge: 'border-[#7a5a1a] bg-[#2e2410] text-[#e5c158]',
        pulse: true,
      };
    case 'STOPPING':
      return {
        label: '停止中',
        text: 'text-[#e5c158]',
        dot: 'bg-[#e5c158]',
        badge: 'border-[#7a5a1a] bg-[#2e2410] text-[#e5c158]',
        pulse: true,
      };
    case 'CRASHED':
      return {
        label: '已崩溃',
        text: 'text-[#ff6b6b]',
        dot: 'bg-[#ff6b6b]',
        badge: 'border-[#5c1f1f] bg-[#2a1212] text-[#ff6b6b]',
        pulse: false,
      };
    case 'STOPPED':
    default:
      return {
        label: '已停止',
        text: 'text-[#8e9988]',
        dot: 'bg-[#707a6b]',
        badge: 'border-[#252a21] bg-[#151813] text-[#8e9988]',
        pulse: false,
      };
  }
}

/**
 * Reads the optional `last_error` the backend attaches to a crashed instance.
 * The value lives beside `metadata` on the API row, so it is read defensively
 * and never fabricated.
 */
export function instanceLastError(instance: unknown): string | null {
  if (!instance || typeof instance !== 'object') return null;
  const value = (instance as { last_error?: unknown }).last_error;
  return formatInstanceError(value);
}

interface InstanceSelectorProps {
  instances: InstanceSelectItem[];
  selectedId: string;
  onSelect: (id: string) => void;
  onOpenNewInstance: () => void;
  globalActivity?: { running: number; blocked: number; cleanup_pending: number } | null;
}

export const InstanceSelector: React.FC<InstanceSelectorProps> = ({
  instances,
  selectedId,
  onSelect,
  onOpenNewInstance,
  globalActivity,
}) => {
  const [isOpen, setIsOpen] = useState(false);
  const containerRef = useRef<HTMLDivElement>(null);

  // 点击外部自动关闭下拉框
  useEffect(() => {
    const handleOutsideClick = (e: MouseEvent) => {
      if (containerRef.current && !containerRef.current.contains(e.target as Node)) {
        setIsOpen(false);
      }
    };
    document.addEventListener('mousedown', handleOutsideClick);
    return () => document.removeEventListener('mousedown', handleOutsideClick);
  }, []);

  const selected = instances.find((i) => i.id === selectedId);
  const selectedVisual = stateVisual(selected?.state);

  return (
    <div className="relative flex items-center gap-2" ref={containerRef}>
      {/* 触发下拉按钮 */}
      <button
        type="button"
        data-testid="instance-selector-toggle"
        onClick={() => setIsOpen(!isOpen)}
        className="mc-panel-sub px-3 py-1.5 border-2 border-black flex items-center gap-2.5 hover:border-[#55ff55] transition-all cursor-pointer min-w-[300px] max-w-[460px] text-left"
      >
        {selected ? (
          <div className="flex-1 min-w-0">
            <div className="flex items-center gap-1.5">
              <span
                className={`w-2 h-2 shrink-0 ${selectedVisual.dot} ${
                  selectedVisual.pulse ? 'animate-pulse' : ''
                }`}
              />
              {/* Primary label is always the instance name; the modpack project
                  name only appears as secondary context for a real modpack. */}
              <span className="text-xs font-mono-code text-[#f0f4ea] font-bold truncate" title={selected.name}>
                {selected.name}
              </span>
            </div>
            {isRealModpack(selected.modpack_info) && selected.modpack_info?.project_name && (
              <div
                className="text-[9px] text-[#8fdf76] font-mono-code truncate mt-0.5"
                title={selected.modpack_info.project_name}
              >
                {selected.modpack_info.project_name}
              </div>
            )}
            <div className="flex items-center gap-1.5 text-[9px] text-[#8e9988] font-mono-code mt-0.5">
              <span className="text-[#e5c158]">{loaderLabel(selected.loader)}</span>
              <span>•</span>
              <span>MC {selected.mc_version}</span>
              <span>•</span>
              <span className={selectedVisual.text}>{selected.state}</span>
            </div>
          </div>
        ) : (
          <div className="flex-1 text-xs text-[#7d8777] font-mono-code italic">暂无已选实例，请选择</div>
        )}
        <ChevronDown size={14} className={`text-[#a4ad9f] shrink-0 transition-transform ${isOpen ? 'rotate-180' : ''}`} />
      </button>

      {/* 新建实例常驻按钮 */}
      <button
        type="button"
        onClick={onOpenNewInstance}
        className="mc-btn mc-btn-green text-[10px] py-2 px-3 flex items-center gap-1 shadow-sm shrink-0"
        title="新建空白整合包或导入成熟模组包"
      >
        <PlusSquare size={13} />
        <span>新建实例</span>
      </button>

      {/* 浮动下拉选单 */}
      {isOpen && (
        <div className="absolute left-0 top-full mt-1.5 w-[26rem] max-w-[calc(100vw-2rem)] max-h-80 overflow-y-auto z-50 mc-panel bg-[#1f241d] border-3 border-black shadow-2xl p-1.5 mc-scrollbar space-y-1">
          <div className="text-[10px] text-[#717d6b] uppercase font-pixel px-2 py-1 flex items-center justify-between gap-2">
            <span>AVAILABLE INSTANCES ({instances.length})</span>
            {globalActivity && (globalActivity.running > 0 || globalActivity.blocked > 0 || globalActivity.cleanup_pending > 0) && (
              <span className="text-[9px] font-mono-code normal-case text-[#e5c158]">
                {globalActivity.blocked > 0 ? `阻断 ${globalActivity.blocked}` : ''}
                {globalActivity.blocked > 0 && globalActivity.running > 0 ? ' · ' : ''}
                {globalActivity.running > 0 ? `进行中 ${globalActivity.running}` : ''}
              </span>
            )}
          </div>

          {instances.length > 0 ? (
            instances.map((inst) => {
              const isCurrent = inst.id === selectedId;
              const visual = stateVisual(inst.state);
              const lastError = instanceLastError(inst);
              const provider = providerLabel(inst.modpack_info?.provider);

              return (
                <div
                  key={inst.id}
                  data-instance-id={inst.id}
                  onClick={() => {
                    onSelect(inst.id);
                    setIsOpen(false);
                  }}
                  className={`p-2 border-2 cursor-pointer transition-colors flex items-center justify-between ${
                    isCurrent
                      ? 'border-[#55ff55] bg-[#273521]'
                      : 'border-transparent hover:border-[#384234] hover:bg-[#252b22]'
                  }`}
                >
                  <div className="min-w-0 flex-1 pr-2">
                    <div className="flex items-center gap-1.5">
                      <span
                        className={`w-2 h-2 shrink-0 ${visual.dot} ${visual.pulse ? 'animate-pulse' : ''}`}
                      />
                      {/* Instance name is the primary label; the modpack project
                          name/provider only show for a real modpack. */}
                      <span className="text-xs font-mono-code text-[#e8ede3] font-bold truncate" title={inst.name}>
                        {inst.name}
                      </span>
                      {isRealModpack(inst.modpack_info) && provider && (
                        <span className="shrink-0 text-[8px] font-pixel text-[#8fdf76] border border-[#3b4238] px-1">
                          {provider}
                        </span>
                      )}
                    </div>
                    {isRealModpack(inst.modpack_info) && inst.modpack_info?.project_name && (
                      <div
                        className="text-[9px] text-[#8fdf76] font-mono-code truncate mt-0.5"
                        title={inst.modpack_info.project_name}
                      >
                        {inst.modpack_info.project_name}
                      </div>
                    )}
                    <div className="flex items-center gap-1.5 text-[10px] text-[#8e9988] font-mono-code mt-0.5">
                      <span className="text-[#e5c158]">{loaderLabel(inst.loader)}</span>
                      <span>•</span>
                      <span>MC {inst.mc_version}</span>
                    </div>
                    {inst.state === 'CRASHED' && (
                      <div
                        className="text-[9px] font-mono-code text-[#ff6b6b] mt-0.5 truncate"
                        title={lastError ?? undefined}
                      >
                        {lastError ? `崩溃：${lastError}` : '崩溃：进程异常退出，需确认后重启'}
                      </div>
                    )}
                  </div>

                  {/* 状态徽章 */}
                  <span className={`text-[9px] font-pixel px-1.5 py-0.5 border shrink-0 ${visual.badge}`}>
                    {inst.state}
                  </span>
                </div>
              );
            })
          ) : (
            <div className="text-center py-6 text-xs text-[#717d6b] font-mono-code italic">
              当前尚未注册任何实例
            </div>
          )}

          {/* 底部快速操作 */}
          <div className="pt-1.5 border-t border-[#293026]">
            <button
              type="button"
              onClick={() => {
                setIsOpen(false);
                onOpenNewInstance();
              }}
              className="w-full py-1.5 px-2 text-xs font-mono-code text-[#55ff55] hover:bg-[#253320] flex items-center justify-center gap-1.5 transition-colors"
            >
              <PlusSquare size={13} />
              <span>新建空白整合包或导入</span>
            </button>
          </div>
        </div>
      )}
    </div>
  );
};
