import { useRef, useState } from 'react';
import { Loader2, StopCircle } from 'lucide-react';
import { WorkspaceDialog } from '../workspace/WorkspaceDialog';
import { cancelValidation, type CancelKind } from './bridgeValidation';

const CANCEL_COPY: Record<CancelKind, { label: string; title: string; hint: string }> = {
  'auto-match': {
    label: '取消任务',
    title: '确认取消自动匹配任务？',
    hint: '当前正在执行的单次验证可能仍会完成并保存结果，后续排队项将停止。',
  },
  runs: {
    label: '取消验证',
    title: '确认取消验证运行？',
    hint: '将在当前阶段结束后停止，不发布验证结果。',
  },
  sync: {
    label: '取消同步',
    title: '确认取消目录同步？',
    hint: '当前加载器请求最多等待 30 秒结束，不会继续后续加载器。',
  },
};

export function useBridgeCancel(kind: CancelKind) {
  const meta = CANCEL_COPY[kind];
  const requests = useRef(new Set<string>());
  const [pendingId, setPendingId] = useState<string | null>(null);
  const [requested, setRequested] = useState<Record<string, boolean>>({});
  const [submitting, setSubmitting] = useState(false);
  const [errors, setErrors] = useState<Record<string, string>>({});

  async function confirmCancel(id: string) {
    if (requests.current.has(id)) return;
    requests.current.add(id);
    setSubmitting(true);
    setRequested(prev => ({ ...prev, [id]: true }));
    setErrors(prev => ({ ...prev, [id]: '' }));
    try {
      await cancelValidation(kind, id);
      setPendingId(null);
    } catch (e) {
      requests.current.delete(id);
      setRequested(prev => ({ ...prev, [id]: false }));
      setErrors(prev => ({ ...prev, [id]: (e as Error).message }));
      setPendingId(null);
    } finally {
      setSubmitting(false);
    }
  }

  const renderButton = (id: string, extraClass = '') => (
    <div className="inline-flex flex-col items-end gap-1">
      <button
        type="button"
        className={`mc-btn mc-btn-red ui-btn ui-btn-sm ${extraClass}`}
        disabled={requested[id]}
        aria-label={`${meta.label} ${id}`}
        onClick={() => {
          setErrors(prev => ({ ...prev, [id]: '' }));
          setPendingId(id);
        }}
      >
        {requested[id] ? <Loader2 size={12} className="animate-spin" /> : <StopCircle size={12} />}
        <span>{requested[id] ? '已请求取消…' : meta.label}</span>
      </button>
      {errors[id] && (
        <span role="alert" className="text-[11px] font-mono-code text-[#ff8585]">
          取消失败：{errors[id]}
        </span>
      )}
    </div>
  );

  const dialog = pendingId ? (
    <WorkspaceDialog
      compact
      danger
      title={meta.title}
      onClose={() => { if (!submitting) setPendingId(null); }}
      footer={
        <>
          <button
            type="button"
            className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
            disabled={submitting}
            onClick={() => setPendingId(null)}
          >
            返回
          </button>
          <button
            type="button"
            className="mc-btn mc-btn-red ui-btn ui-btn-sm"
            disabled={submitting}
            onClick={() => void confirmCancel(pendingId)}
          >
            {submitting ? <Loader2 size={12} className="animate-spin" /> : <StopCircle size={12} />}
            <span>{submitting ? '正在取消…' : `确认${meta.label}`}</span>
          </button>
        </>
      }
    >
      <div className="space-y-2 text-xs font-mono-code text-[#c7cec2]">
        <div className="border border-black bg-[#151813] px-2.5 py-1.5 text-[#e5c158] break-all">
          {pendingId}
        </div>
        <p className="text-[#a4ad9f] leading-relaxed">{meta.hint}</p>
      </div>
    </WorkspaceDialog>
  ) : null;

  return { renderButton, dialog };
}
