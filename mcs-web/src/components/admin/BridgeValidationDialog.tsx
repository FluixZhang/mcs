import { useState } from 'react';
import { ExternalLink, ShieldCheck } from 'lucide-react';
import { WorkspaceDialog } from '../workspace/WorkspaceDialog';
import {
  bridgeVersion,
  candidates,
  loaderName,
  type Artifact,
  type CandidateRankTag,
  type Target,
} from './bridgeValidation';

const TAG_STYLE: Record<CandidateRankTag, { label: string; cls: string }> = {
  exact: { label: '精确匹配', cls: 'border-[#2d5a2b] bg-[#142614] text-[#7be068]' },
  range: { label: '范围匹配', cls: 'border-[#356329] bg-[#1a2b16] text-[#8fdf76]' },
  wildcard: { label: '通配候选', cls: 'border-[#2b6a82] bg-[#10232b] text-[#6cdbf0]' },
  prior: { label: '邻近构建', cls: 'border-[#6b5620] bg-[#2a2312] text-[#e5c158]' },
  mc: { label: '同 MC 备选', cls: 'border-[#3b4238] bg-[#20241e] text-[#b8c2b3]' },
  experimental: { label: '实验备选', cls: 'border-[#5a4232] bg-[#241b16] text-[#d6b893]' },
};

export function BridgeValidationDialog({
  target,
  artifacts,
  busy,
  error,
  onClose,
  verify,
}: {
  target: Target;
  artifacts: Artifact[];
  busy: boolean;
  error: string;
  onClose: () => void;
  verify: (id: string) => void;
}) {
  const choices = candidates(artifacts, target);
  const [selected, select] = useState(
    choices.find(c => c.rank > 0)?.artifact.artifact_id ?? choices[0]?.artifact.artifact_id ?? '',
  );

  return (
    <WorkspaceDialog
      title="验证 Bridge 文件"
      onClose={onClose}
      footer={
        <>
          <button type="button" className="mc-btn mc-btn-gray ui-btn" disabled={busy} onClick={onClose}>
            取消
          </button>
          <button
            type="button"
            className="mc-btn mc-btn-green ui-btn"
            disabled={busy || !choices.some(c => c.artifact.artifact_id === selected)}
            onClick={() => verify(selected)}
          >
            <ShieldCheck size={14} />
            <span>{busy ? '正在提交…' : '开始实测验证'}</span>
          </button>
        </>
      }
    >
      <div className="space-y-3 font-mono-code text-xs">
        {/* Compact Target + EULA strip */}
        <div className="flex flex-wrap items-center justify-between gap-2 border border-black bg-[#151813] px-3 py-2">
          <div className="flex flex-wrap items-center gap-2">
            <span className="border border-[#356329] bg-[#1a2b16] px-1.5 py-0.5 text-[#8fdf76] font-semibold">
              MC {target.mc_version}
            </span>
            <span className="text-[#e8ece1] font-semibold">
              {loaderName(target.loader)} {target.loader_version}
            </span>
          </div>
          <a
            href="https://aka.ms/MinecraftEULA"
            target="_blank"
            rel="noreferrer"
            title="将在隔离临时服自动设置 eula=true，不影响现有实例"
            className="inline-flex items-center gap-1 border border-[#3b4238] bg-[#1b1f19] px-1.5 py-0.5 text-[11px] text-[#a4ad9f] hover:text-white"
          >
            <code>eula=true</code>
            <ExternalLink size={10} />
          </a>
        </div>

        <fieldset disabled={busy} className="space-y-2">
          <legend className="text-[11px] text-[#8e9988] mb-1">
            选择候选 Bridge 工件（{choices.length}）
          </legend>
          {!choices.length ? (
            <div className="border border-black bg-[#151813] px-3 py-6 text-center text-[#8e9988]">
              暂无 {loaderName(target.loader)} 类型的 Bridge 工件
            </div>
          ) : (
            <div className="max-h-[46vh] overflow-y-auto mc-scrollbar space-y-1.5 pr-0.5">
              {choices.map(({ artifact, tag, reason }) => {
                const badge = TAG_STYLE[tag];
                const isSelected = selected === artifact.artifact_id;
                const ver = bridgeVersion(artifact);
                return (
                  <label
                    key={artifact.artifact_id}
                    className={`flex gap-2.5 border p-2.5 cursor-pointer transition-colors ${
                      isSelected
                        ? 'border-[#5fd4f0] bg-[#0f232b]'
                        : 'border-[#2a3124] bg-[#151813] hover:border-[#46543b]'
                    }`}
                  >
                    <input
                      type="radio"
                      name="artifact"
                      className="mt-0.5 accent-[#38a8c9] shrink-0"
                      checked={isSelected}
                      onChange={() => select(artifact.artifact_id)}
                    />
                    <div className="min-w-0 flex-1 space-y-1">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <strong className="text-[#e8ece1] break-all">{artifact.file}</strong>
                        <span className={`border px-1.5 py-0.2 text-[10px] ${badge.cls}`}>
                          {badge.label}
                        </span>
                        {artifact.source && (
                          <span className="border border-[#3b4238] bg-[#1a1e18] px-1.5 py-0.2 text-[10px] text-[#a4ad9f]">
                            {artifact.source === 'lab' ? '实验库' : '正式库'}
                          </span>
                        )}
                        {ver && (
                          <span className="text-[11px] text-[#8fdf76]">v{ver}</span>
                        )}
                      </div>
                      <div className="text-[11px] text-[#8e9988] break-all">
                        {artifact.artifact_id} · {reason}
                      </div>
                      <div className="flex flex-wrap gap-x-3 gap-y-0.5 text-[10px] text-[#717d6b]">
                        <span>MC: {artifact.mc_versions.join(', ') || '—'}</span>
                        <span>Loader: {artifact.loader_versions.join(', ') || '—'}</span>
                      </div>
                    </div>
                  </label>
                );
              })}
            </div>
          )}
        </fieldset>

        {error && (
          <div role="alert" className="border border-[#6b2b2b] bg-[#2a1717] px-3 py-2 text-[#ff8585]">
            {error}
          </div>
        )}
      </div>
    </WorkspaceDialog>
  );
}
