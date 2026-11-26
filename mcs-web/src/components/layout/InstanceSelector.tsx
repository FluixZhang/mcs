import { formatInstanceError } from '../../utils/instance-errors';
import React, { useState, useRef, useEffect } from 'react';
import { ChevronDown } from 'lucide-react';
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
        text: 'text-[#7be068]',
        dot: 'bg-[#7be068]',
        badge: 'border-[#2d5a2b] bg-[#142614] text-[#7be068]',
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
  globalActivity?: { running: number; blocked: number; cleanup_pending: number } | null;
}

export const InstanceSelector: React.FC<InstanceSelectorProps> = ({
  instances,
  selectedId,
  onSelect,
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
    <div className="instance-selector" ref={containerRef} onKeyDown={event => {
      if (event.key === 'Escape' && isOpen) {
        event.preventDefault();
        setIsOpen(false);
        containerRef.current?.querySelector<HTMLButtonElement>('[data-testid="instance-selector-toggle"]')?.focus();
      }
    }} onBlur={event => { if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setIsOpen(false); }}>
      {/* 触发下拉按钮 */}
      <button
        type="button"
        data-testid="instance-selector-toggle"
        onClick={() => setIsOpen(!isOpen)}
        aria-expanded={isOpen}
        aria-controls="instance-selector-list"
        aria-label={`切换实例：${selected?.name || '未选择实例'}`}
        className="ui-btn instance-selector-trigger"
      >
        {selected ? (
          <div className="flex-1 min-w-0">
            <div className="flex items-center gap-1.5">
              <span
                className={`w-2 h-2 shrink-0 ${selectedVisual.dot} ${
                  selectedVisual.pulse ? 'animate-pulse' : ''
                }`}
              />
              {/* Keep the current instance identity separate from header pack metadata. */}
              <span className="text-[13px] font-mono-code text-[#f0f4ea] font-bold truncate" title={selected.name}>
                {selected.name}
              </span>
            </div>
            <span className={`instance-selector-state ${selectedVisual.text}`}>{selectedVisual.label}</span>
          </div>
        ) : (
          <div className="flex-1 text-xs text-[#7d8777] font-mono-code italic">暂无已选实例，请选择</div>
        )}
        <ChevronDown size={14} className={`text-[#a4ad9f] shrink-0 transition-transform ${isOpen ? 'rotate-180' : ''}`} />
      </button>


      {/* 浮动下拉选单 */}
      {isOpen && (
        <div id="instance-selector-list" aria-label="选择实例" className="instance-selector-list mc-panel mc-scrollbar">
          <div className="text-[10px] text-[#717d6b] uppercase font-pixel px-2 py-1 flex items-center justify-between gap-2">
            <span>可用实例 ({instances.length})</span>
            {globalActivity && (globalActivity.running > 0 || globalActivity.blocked > 0 || globalActivity.cleanup_pending > 0) && (
              <span className="text-[9px] font-mono-code normal-case text-[#e5c158]">
                {globalActivity.blocked > 0 ? `阻断 ${globalActivity.blocked}` : ''}
                {globalActivity.blocked > 0 && globalActivity.running > 0 ? ' · ' : ''}
                {globalActivity.running > 0 ? `进行中 ${globalActivity.running}` : ''}
                {globalActivity.cleanup_pending > 0 ? ` · 待清理 ${globalActivity.cleanup_pending}` : ''}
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
                <button
                  type="button"
                  aria-pressed={isCurrent}
                  key={inst.id}
                  data-instance-id={inst.id}
                  onClick={() => {
                    onSelect(inst.id);
                    setIsOpen(false);
                    containerRef.current?.querySelector<HTMLButtonElement>('[data-testid="instance-selector-toggle"]')?.focus();
                  }}
                  className={`ui-choice instance-selector-option ${isCurrent ? 'is-selected' : ''}`}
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
                    {visual.label}
                  </span>
                </button>
              );
            })
          ) : (
            <div className="text-center py-6 text-xs text-[#717d6b] font-mono-code italic">
              当前尚未注册任何实例
            </div>
          )}

        </div>
      )}
    </div>
  );
};
