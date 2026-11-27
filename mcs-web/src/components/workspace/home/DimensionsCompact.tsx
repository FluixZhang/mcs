import React, { useState } from 'react';
import { ChevronDown, ChevronUp, Globe2 } from 'lucide-react';
import { BlockIcon } from './BlockIcon';
import {
  dimensionIcon,
  dimensionLabel,
  dimensionStat,
  splitDimensions,
} from './metricsFormat';
import type { MetricsDimension } from './types';

interface DimensionsCompactProps {
  dimensions: MetricsDimension[];
  truncated?: boolean | null;
}

const OTHER_COLLAPSE_THRESHOLD = 6;

export const DimensionsCompact: React.FC<DimensionsCompactProps> = ({
  dimensions,
  truncated,
}) => {
  const [expanded, setExpanded] = useState(false);

  if (dimensions.length === 0) return null;

  const { vanilla, other } = splitDimensions(dimensions);
  const canCollapseOther = other.length > OTHER_COLLAPSE_THRESHOLD;
  const visibleOther =
    canCollapseOther && !expanded ? other.slice(0, OTHER_COLLAPSE_THRESHOLD) : other;

  return (
    <div className="mt-4" data-testid="home-dimensions-section">
      <div className="mb-2 flex items-center justify-between gap-2 flex-wrap">
        <div className="flex items-center gap-2 text-sm font-semibold text-[#cdd6c6]">
          <Globe2 size={13} className="text-[#8fdf76]" />
          <span>维度</span>
          <span className="text-[11px] font-mono-code font-normal text-[#8e9988]">
            ({dimensions.length})
          </span>
          {truncated && (
            <span className="text-xs font-normal text-[#e5c158]">（列表已截断）</span>
          )}
        </div>
        {canCollapseOther && (
          <button
            type="button"
            onClick={() => setExpanded((v) => !v)}
            className="inline-flex items-center gap-1 border border-[#364033] bg-[#151813] hover:border-[#6eb553] px-2 py-0.5 text-[11px] font-mono-code text-[#cad8c2] transition-colors"
          >
            {expanded ? (
              <>
                收起其他维度 <ChevronUp size={12} />
              </>
            ) : (
              <>
                展开全部 {other.length} 个其他维度 <ChevronDown size={12} />
              </>
            )}
          </button>
        )}
      </div>

      {/* Vanilla dimensions: compact 3-column horizontal strip */}
      {vanilla.length > 0 && (
        <div className="grid grid-cols-1 sm:grid-cols-3 gap-2">
          {vanilla.map((dimension) => {
            const icon = dimensionIcon(dimension);
            return (
              <div
                key={`vanilla-${dimension.key ?? dimension.id}`}
                className="mc-panel-sub px-2.5 py-2 flex items-center justify-between gap-2 min-w-0"
              >
                <div className="flex items-center gap-2 min-w-0">
                  {icon && (
                    <span className="shrink-0 border border-black bg-[#10120f] p-0.5 leading-none">
                      <BlockIcon kind={icon} size={22} />
                    </span>
                  )}
                  <span className="text-xs font-semibold text-[#e5c158] truncate">
                    {dimensionLabel(dimension)}
                  </span>
                </div>
                <dl className="shrink-0 flex items-center gap-2.5 text-[11px] font-mono-code tabular-nums">
                  <div className="flex flex-col items-end leading-tight">
                    <dt className="text-[10px] text-[#8e9988]">区块</dt>
                    <dd className="font-bold text-[#7be068]">
                      {dimensionStat(dimension.loaded_chunks)}
                    </dd>
                  </div>
                  <div className="flex flex-col items-end leading-tight">
                    <dt className="text-[10px] text-[#8e9988]">实体</dt>
                    <dd className="font-bold text-[#e2e8dd]">
                      {dimensionStat(dimension.entities)}
                    </dd>
                  </div>
                  <div className="flex flex-col items-end leading-tight">
                    <dt className="text-[10px] text-[#8e9988]">玩家</dt>
                    <dd className="font-bold text-[#e5c158]">
                      {dimensionStat(dimension.players)}
                    </dd>
                  </div>
                </dl>
              </div>
            );
          })}
        </div>
      )}

      {/* Other / modded dimensions: compact dense table */}
      {other.length > 0 && (
        <div className={vanilla.length > 0 ? 'mt-2.5' : ''}>
          <div className="border-2 border-black bg-[#141711] overflow-x-auto">
            <table className="w-full border-collapse text-xs font-mono-code">
              <thead>
                <tr className="border-b border-[#2a3127] bg-[#1a1e18] text-[10px] text-[#8e9988]">
                  <th className="text-left font-semibold px-2.5 py-1.5">
                    {vanilla.length > 0 ? '其他维度' : '维度 ID'}
                  </th>
                  <th className="text-right font-semibold px-2.5 py-1.5 whitespace-nowrap">
                    加载区块
                  </th>
                  <th className="text-right font-semibold px-2.5 py-1.5 whitespace-nowrap">
                    实体
                  </th>
                  <th className="text-right font-semibold px-2.5 py-1.5 whitespace-nowrap">
                    玩家
                  </th>
                </tr>
              </thead>
              <tbody className="divide-y divide-[#20261e]">
                {visibleOther.map((dimension, index) => (
                  <tr
                    key={`other-${dimension.id ?? 'dim'}-${index}`}
                    className="hover:bg-[#1c2219] transition-colors"
                  >
                    <td
                      className="px-2.5 py-1.5 text-[#cad8c2] break-all"
                      title={dimension.id || undefined}
                    >
                      {dimension.id || '未知维度'}
                    </td>
                    <td className="px-2.5 py-1.5 text-right tabular-nums font-semibold text-[#7be068] whitespace-nowrap">
                      {dimensionStat(dimension.loaded_chunks)}
                    </td>
                    <td className="px-2.5 py-1.5 text-right tabular-nums text-[#e2e8dd] whitespace-nowrap">
                      {dimensionStat(dimension.entities)}
                    </td>
                    <td className="px-2.5 py-1.5 text-right tabular-nums font-semibold text-[#e5c158] whitespace-nowrap">
                      {dimensionStat(dimension.players)}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      )}
    </div>
  );
};
