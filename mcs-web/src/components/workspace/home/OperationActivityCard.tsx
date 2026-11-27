import React from 'react';
import { ChevronRight, ListChecks } from 'lucide-react';
import {
  cleanupLabel,
  operationKindLabel,
  operationPhaseLabel,
  operationStatusMeta,
  prioritizeNonRunSummaries,
  type ActivitySummary,
  type Operation,
} from '../operationsTypes';

interface OperationActivityCardProps {
  activity?: ActivitySummary | null;
  recentOperations: Operation[];
  onOpenOperations?: () => void;
  onOpenOperation?: (operationId: string) => void;
}

export const OperationActivityCard: React.FC<OperationActivityCardProps> = ({
  activity,
  recentOperations,
  onOpenOperations,
  onOpenOperation,
}) => {
  const recentNonRunOps = prioritizeNonRunSummaries(recentOperations, 4);
  const hasCounts =
    Boolean(activity) &&
    (activity!.running > 0 || activity!.blocked > 0 || activity!.cleanup_pending > 0);

  if (!hasCounts && recentNonRunOps.length === 0) {
    return null;
  }

  return (
    <section
      data-testid="home-operation-activity"
      className="mc-panel border-2 border-[#46543b] bg-[#1a2017] p-4 space-y-3"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <ListChecks size={15} className="text-[#e5c158] shrink-0" />
          <span className="font-pixel text-[11px] text-[#e5c158]">实例操作活动</span>
          {activity && (
            <div className="flex flex-wrap items-center gap-1.5 text-[10px] font-mono-code">
              {activity.running > 0 && (
                <span className="border border-[#245c73] bg-[#0f232b] px-1.5 py-0.5 text-[#5fd4f0]">
                  进行中 {activity.running}
                </span>
              )}
              {activity.blocked > 0 && (
                <span className="border border-[#7a5a1a] bg-[#2e2410] px-1.5 py-0.5 text-[#e5c158]">
                  阻断待处理 {activity.blocked}
                </span>
              )}
              {activity.cleanup_pending > 0 && (
                <span className="border border-[#684333] bg-[#2b211a] px-1.5 py-0.5 text-[#edb49a]">
                  待清理 {activity.cleanup_pending}
                </span>
              )}
            </div>
          )}
        </div>
        {onOpenOperations && (
          <button
            type="button"
            onClick={onOpenOperations}
            className="mc-btn mc-btn-gray !px-2.5 !py-1 !text-[10px] gap-1"
          >
            <span>查看全部操作</span>
            <ChevronRight size={12} />
          </button>
        )}
      </div>

      {recentNonRunOps.length > 0 ? (
        <div className="space-y-1.5">
          {recentNonRunOps.map((op) => {
            const meta = operationStatusMeta(op.status);
            const cleanupMeta = cleanupLabel(op.cleanup);
            return (
              <button
                key={op.id}
                type="button"
                data-testid="home-operation-item"
                data-operation-id={op.id}
                onClick={() => (onOpenOperation ? onOpenOperation(op.id) : onOpenOperations?.())}
                className="w-full text-left border border-black bg-[#131711] hover:border-[#87cf69] hover:bg-[#192016] px-3 py-2 flex items-center justify-between gap-3 transition-colors"
              >
                <div className="min-w-0 flex items-center gap-2 text-xs font-mono-code">
                  <span
                    className={`w-2 h-2 shrink-0 ${meta.dotClass} ${meta.pulse ? 'animate-pulse' : ''}`}
                  />
                  <span className="font-medium text-[#e8ece1] truncate">
                    {operationKindLabel(op.kind)}
                  </span>
                  <span className="text-[11px] text-[#9cae91] truncate">
                    ·{' '}
                    {op.cleanup === 'failed' || op.cleanup === 'pending'
                      ? cleanupMeta.label
                      : operationPhaseLabel(op.phase)}
                  </span>
                </div>
                <div className="shrink-0 flex items-center gap-2 text-[10px] font-mono-code">
                  <span className={`border px-1.5 py-0.5 font-pixel text-[8px] ${meta.badgeClass}`}>
                    {meta.label}
                  </span>
                  <ChevronRight size={12} className="text-[#8e9988]" />
                </div>
              </button>
            );
          })}
        </div>
      ) : (
        <p className="text-[11px] font-mono-code text-[#8e9988]">
          存在未完成或待清理操作统计，点击“查看全部操作”查看详情与进度。
        </p>
      )}
    </section>
  );
};
