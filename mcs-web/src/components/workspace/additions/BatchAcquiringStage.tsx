import type { BatchView } from './batchTypes';
import { ProgressBar } from '../../ui/ProgressBar';

const mb = (bytes: number) => `${(bytes / 1_000_000).toFixed(2)} MB`;

export function BatchAcquiringStage({ batch }: { batch: BatchView }) {
  const { completed, total, current_file, current_file_received_bytes: received, current_file_total_bytes: size } = batch.progress;
  const hasBytes = received != null && received >= 0;
  const knownSize = size != null && size > 0;
  return (
    <div className="space-y-3 py-2 text-xs text-[#cad8c2]">
      <div className="space-y-1.5">
        <div className="flex items-center justify-between font-mono-code">
          <span>{total > 0 ? `已处理 ${completed} / ${total} 个文件` : '正在准备下载…'}</span>
          {total > 0 && <span className="text-[#8e9988]">{Math.min(100, Math.round((completed / total) * 100))}%</span>}
        </div>
        {total > 0 && <ProgressBar label="总处理进度" value={completed} max={total} tone="running" size="sm" />}
      </div>
      {current_file && (
        <div className="space-y-2 border border-[#2b3327] bg-[#141712] p-3">
          <p className="break-all font-mono-code text-[#e5c158]">{current_file}</p>
          {hasBytes ? (
            <>
              <div className="flex items-center justify-between font-mono-code text-[11px] text-[#9aa695]">
                <span>已下载 {mb(received)}{knownSize ? ` / ${mb(size)}` : ' · 总大小未知'}</span>
                {knownSize && <span>{Math.min(100, Math.round((received / size) * 100))}%</span>}
              </div>
              <ProgressBar
                label="当前文件下载进度"
                value={knownSize ? Math.min(received, size) : undefined}
                max={knownSize ? size : undefined}
                tone="running"
              />
            </>
          ) : (
            <>
              <p className="text-[#8e9988]">正在处理文件…</p>
              <ProgressBar label="当前文件下载进度" tone="running" />
            </>
          )}
        </div>
      )}
    </div>
  );
}
