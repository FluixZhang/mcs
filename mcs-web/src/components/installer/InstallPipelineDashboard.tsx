import React, { useEffect, useRef } from 'react';
import { InstallPipelineStep, InstallEventLog } from '../../types/installer';
import { CheckCircle2, Loader2, AlertCircle, Database, HardDrive, Cpu, Terminal } from 'lucide-react';

interface InstallPipelineDashboardProps {
  steps: InstallPipelineStep[];
  logs: InstallEventLog[];
  overallProgress: number; // 0 - 100
  cacheHitCount: number;
  netDownloadBytes: number;
  currentResource?: string;
  isComplete: boolean;
  error?: string | null;
  onFinish: () => void;
}

export const InstallPipelineDashboard: React.FC<InstallPipelineDashboardProps> = ({
  steps,
  logs,
  overallProgress,
  cacheHitCount,
  netDownloadBytes,
  currentResource,
  isComplete,
  error,
  onFinish,
}) => {
  const logEndRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const viewport = logEndRef.current?.parentElement;
    if (viewport && !window.getSelection()?.toString()) viewport.scrollTop = viewport.scrollHeight;
  }, [logs]);

  return (
    <div className="space-y-4">
      {/* 顶部进度条与指标统计 */}
      <div className="bg-[#171a15] border-2 border-black p-4 space-y-3">
        <div className="flex items-center justify-between text-xs font-mono-code">
          <div className="flex items-center gap-2">
            <span className="font-pixel text-[11px] text-[#e5c158]">
              {error ? '安装异常终止' : isComplete ? '安装流水线圆满完成' : '流水线正在部署实例...'}
            </span>
            {currentResource && !isComplete && !error && (
              <span className="text-[#a4ad9f] truncate max-w-xs text-[10px]">
                ({currentResource})
              </span>
            )}
          </div>
          <span className="text-white font-bold font-mono-code text-sm">
            {overallProgress}%
          </span>
        </div>

        {/* MC 风格像素经验进度条 */}
        <div className="h-4 w-full bg-[#0d0f0c] border-2 border-black p-0.5 relative overflow-hidden">
          <div
            className={`h-full transition-all duration-300 ${
              error
                ? 'mc-progress-fill-danger'
                : isComplete
                ? 'mc-progress-fill-success'
                : 'mc-progress-fill-running'
            }`}
            style={{ width: `${Math.max(5, overallProgress)}%` }}
          />
        </div>

        {/* 性能与 CAS 缓存指示 */}
        <div className="grid grid-cols-2 sm:grid-cols-3 gap-2 pt-1 text-[11px] font-mono-code">
          <div className="mc-stat-card !flex-row items-center gap-2.5 border border-[#232920]">
            <Database size={13} className="text-[#5fd4f0] shrink-0" />
            <div>
              <div className="text-[9px] text-[#717d6b]">CAS 缓存命中</div>
              <div className="text-[#f0f4ea] font-bold">{cacheHitCount} 个制品</div>
            </div>
          </div>

          <div className="mc-stat-card !flex-row items-center gap-2.5 border border-[#232920]">
            <HardDrive size={13} className="text-[#3b82f6] shrink-0" />
            <div>
              <div className="text-[9px] text-[#717d6b]">网络流量消耗</div>
              <div className="text-[#f0f4ea] font-bold">
                {(netDownloadBytes / 1024 / 1024).toFixed(2)} MB
              </div>
            </div>
          </div>

          <div className="mc-stat-card !flex-row items-center gap-2.5 border border-[#232920] col-span-2 sm:col-span-1">
            <Cpu size={13} className="text-[#e5c158] shrink-0" />
            <div>
              <div className="text-[9px] text-[#717d6b]">沙箱流水线状态</div>
              <div className="text-[#f0f4ea] font-bold">
                {error ? '失败中断' : isComplete ? '已就绪' : '执行中'}
              </div>
            </div>
          </div>
        </div>
      </div>

      {/* 阶段步骤指示器 */}
      <div className="grid grid-cols-2 md:grid-cols-4 gap-2">
        {steps.map((st, idx) => {
          let badgeColor = 'border-black bg-[#1a1e18] text-[#7d8777]';
          let icon = <span className="font-mono-code">{idx + 1}</span>;

          if (st.status === 'running') {
            badgeColor = 'border-[#245c73] bg-[#0f232b] text-[#5fd4f0]';
            icon = <Loader2 size={13} className="animate-spin text-[#5fd4f0]" />;
          } else if (st.status === 'success') {
            badgeColor = 'border-[#2d5a2b] bg-[#142614] text-[#7be068]';
            icon = <CheckCircle2 size={13} className="text-[#7be068]" />;
          } else if (st.status === 'failed') {
            badgeColor = 'border-[#8f2b2b] bg-[#291818] text-[#e8b7b7]';
            icon = <AlertCircle size={13} className="text-[#ff5555]" />;
          }

          return (
            <div
              key={st.id}
              className={`border-2 p-2 text-xs font-mono-code flex items-center gap-2 ${badgeColor}`}
            >
              <div className="w-5 h-5 flex items-center justify-center shrink-0 border border-black bg-[#121411]">
                {icon}
              </div>
              <div className="truncate">
                <div className="font-bold text-[11px] truncate">{st.title}</div>
                <div className="text-[9px] text-[#7d8777] uppercase truncate">{st.status}</div>
              </div>
            </div>
          );
        })}
      </div>

      {/* 控制台实时流水日志 */}
      <div className="space-y-1">
        <div className="flex items-center justify-between text-[11px] font-pixel text-[#97a391] px-1">
          <div className="flex items-center gap-1.5">
            <Terminal size={12} />
            <span>安装任务日志</span>
          </div>
          <span className="text-[10px] text-[#6d7967] font-mono-code">包含安装器输出</span>
        </div>

        <div className="mc-log-output bg-[#0e100c] border-2 border-black p-3 h-[180px] overflow-y-auto font-mono-code text-[11px] mc-scrollbar space-y-1">
          {logs.map((lg, i) => (
            <div key={i} className="leading-snug flex items-start gap-2">
              <span className="text-[#5f6958] shrink-0">[{lg.timestamp}]</span>
              <span
                className={`font-bold shrink-0 ${
                  lg.level === 'ERROR'
                    ? 'text-[#ff7373]'
                    : lg.level === 'WARN'
                    ? 'text-[#e8c252]'
                    : 'text-[#5fd4f0]'
                }`}
              >
                [{lg.stage}]
              </span>
              <span className="text-[#d8ded3] break-all whitespace-pre-wrap">{lg.message}</span>
              {lg.isCacheHit && (
                <span className="text-[9px] bg-[#142614] text-[#7be068] px-1 py-0.2 border border-[#2d5a2b] shrink-0">
                  CAS-HIT
                </span>
              )}
            </div>
          ))}
          <div ref={logEndRef} />
        </div>
      </div>

      {/* 完成或异常按钮 */}
      {isComplete && (
        <div className="pt-2 flex justify-end">
          <button
            type="button"
            onClick={onFinish}
            className="mc-btn mc-btn-green py-2 px-6 text-xs flex items-center gap-1.5 shadow-lg"
          >
            <CheckCircle2 size={14} />
            <span>部署完成，进入实例控制台</span>
          </button>
        </div>
      )}
    </div>
  );
};
