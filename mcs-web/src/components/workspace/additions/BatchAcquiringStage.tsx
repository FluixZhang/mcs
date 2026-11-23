import type { BatchView } from './batchTypes';

const mb = (bytes: number) => `${(bytes / 1_000_000).toFixed(2)} MB`;

export function BatchAcquiringStage({ batch }: { batch: BatchView }) {
  const { completed, total, current_file, current_file_received_bytes: received, current_file_total_bytes: size } = batch.progress;
  const hasBytes = received != null && received >= 0;
  const knownSize = size != null && size > 0;
  return (
    <div className="space-y-3 py-2 text-xs text-[#cad8c2]">
      <p>{total > 0 ? `已处理 ${completed} / ${total} 个文件` : '正在准备下载…'}</p>
      {current_file && (
        <div className="space-y-2">
          <p className="break-all font-mono-code text-[#e5c158]">{current_file}</p>
          {hasBytes ? (
            <>
              <p>已下载 {mb(received)}{knownSize ? ` / ${mb(size)}` : ' · 总大小未知'}</p>
              <progress aria-label="当前文件下载进度" className="w-full accent-[#87cf69]"
                value={knownSize ? Math.min(received, size) : undefined} max={knownSize ? size : undefined} />
            </>
          ) : <p className="text-[#8e9988]">正在处理文件…</p>}
        </div>
      )}
      <p className="text-[#8e9988]">下载后会检查文件，确认安装前不会改动服务器的模组。</p>
    </div>
  );
}
