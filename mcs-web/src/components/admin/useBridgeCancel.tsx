import { useRef, useState } from 'react';
import { cancelValidation, type CancelKind } from './bridgeValidation';

const messages = {
  'auto-match': ['取消任务', '当前验证可能仍会完成并保存结果；不会开始下一次尝试。'],
  runs: ['取消验证', '当前阶段结束后停止，不发布验证结果。'],
  sync: ['取消同步', '当前加载器的上游请求可能需要最多 30 秒；不会同步后续加载器。'],
};
export function useBridgeCancel(kind: CancelKind) {
  const [label, explanation] = messages[kind];
  const requests = useRef(new Set<string>());
  const [requested, setRequested] = useState<Record<string, boolean>>({});
  const [errors, setErrors] = useState<Record<string, string>>({});
  async function cancel(id: string) {
    if (requests.current.has(id) || !window.confirm(`确认${label} ${id}？${explanation}`)) return;
    requests.current.add(id);
    setRequested(prev => ({ ...prev, [id]: true }));
    setErrors(prev => ({ ...prev, [id]: '' }));
    try {
      await cancelValidation(kind, id);
      // Keep the action disabled until polling reports the server's final state.
    } catch (e) {
      requests.current.delete(id);
      setRequested(prev => ({ ...prev, [id]: false }));
      setErrors(prev => ({ ...prev, [id]: (e as Error).message }));
    }
  }
  return (id: string) => <div>
    <button className="ui-btn" disabled={requested[id]} aria-label={`${label} ${id}`} onClick={() => void cancel(id)}>{requested[id] ? '已请求取消…' : label}</button>
    {errors[id] && <p role="alert">取消失败：{errors[id]}</p>}
  </div>;
}
