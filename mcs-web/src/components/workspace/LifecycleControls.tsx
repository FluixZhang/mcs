import { useEffect, useRef, useState } from 'react';
import { RotateCw, Square } from 'lucide-react';
import { WorkspaceDialog } from './WorkspaceDialog';
import { DelayPicker, LoadingSettings, useRestartSettings } from './RestartFields';
import { lifecycleAction } from './restartSettings';
import type { Operation } from './operationsTypes';

type Action = 'restart' | 'stop';

function Confirmation({ instanceId, name, action, close, accepted }: {
  instanceId: string; name: string; action: Action; close: () => void; accepted: (operation: string) => void;
}) {
  const { data, error, setError, retry, request } = useRestartSettings(instanceId);
  const [chosen, setChosen] = useState<number>();
  const [busy, setBusy] = useState(false);
  const locked = useRef(false);
  const label = action === 'stop' ? '关停' : '重启';
  const seconds = chosen ?? (data?.delay_seconds || data?.delay_options[0]);
  const submit = async (delay: number | undefined) => {
    const signal = request.current?.signal;
    if (!signal || signal.aborted || locked.current || !data || delay === undefined || (delay !== 0 && !data.delay_options.includes(delay))) return;
    locked.current = true; setBusy(true); setError('');
    try {
      const operation = await lifecycleAction(instanceId, signal, action, delay);
      if (!signal.aborted) accepted(operation);
    } catch (err) {
      if (!signal.aborted) { locked.current = false; setBusy(false); setError(err instanceof Error ? err.message : '请求失败'); }
    }
  };
  return <WorkspaceDialog compact danger={action === 'stop'} title={`确认${label}`} onClose={() => { if (!locked.current) close(); }} footer={<>
    <button disabled={!data || busy} className={`mc-btn ${action === 'restart' ? 'mc-btn-gold' : 'mc-btn-red'}`} onClick={() => void submit(seconds)}>稍后{label}</button>
    <button disabled={!data || busy} className="mc-btn mc-btn-gray" onClick={() => void submit(0)}>立刻{label}</button>
    <button disabled={busy} className="mc-btn mc-btn-gray" onClick={close}>返回</button>
  </>}>
    <div className="space-y-4 font-mono-code"><div className="flex items-center gap-2 break-all text-sm font-bold">{action === 'restart' ? <RotateCw size={16} className="text-[#e5c158]" /> : <Square size={16} className="text-[#ff9999]" />}{name}</div>
      {data ? <fieldset disabled={busy}><DelayPicker options={data.delay_options} value={seconds!} change={setChosen} /></fieldset> : <LoadingSettings error={error} retry={retry} />}
      {data && error && <p role="alert" className="text-xs text-[#ffb0b0]">{error}</p>}
    </div>
  </WorkspaceDialog>;
}

export function LifecycleControls({ instanceId, name, running, operation, snapshotToken, onAccepted, showToast }: {
  instanceId: string; name: string; running: boolean; operation?: Operation | null; snapshotToken: Operation[]; onAccepted: () => void; showToast: (message: string) => void;
}) {
  const [action, setAction] = useState<Action | null>(null);
  const latestToken = useRef(snapshotToken);
  latestToken.current = snapshotToken;
  const [acceptedAt, setAcceptedAt] = useState<Operation[] | null>(null);
  const hint = operation === undefined ? '正在确认实例操作状态…' : operation
    ? `${operation.kind === 'lifecycle_stop' ? '关停' : '重启'}${operation.phase === 'countdown' ? '倒计时中' : '执行中'}，暂不能再次关停或重启。`
    : acceptedAt === snapshotToken ? '请求已受理，正在同步状态…' : '';
  useEffect(() => { if (hint) setAction(null); }, [hint]);
  return <>
    {running && <button type="button" title={hint || '关停实例'} disabled={!!hint} className="mc-btn mc-btn-red gap-1.5 disabled:opacity-50" onClick={() => setAction('stop')}><Square size={12} />关停</button>}
    <button type="button" title={running ? hint || '重启实例' : '实例未运行'} disabled={!running || !!hint} className="mc-btn mc-btn-gold gap-1.5 disabled:opacity-50" onClick={() => setAction('restart')}><RotateCw size={12} />重启</button>
    {running && hint && <span role="status" className="text-xs text-[#e5c158]">{hint}</span>}
    {action && !hint && running && <Confirmation instanceId={instanceId} name={name} action={action} close={() => setAction(null)} accepted={() => {
      setAcceptedAt(latestToken.current);
      setAction(null); showToast(`${action === 'stop' ? '关停' : '重启'}请求已受理`); onAccepted();
    }} />}
  </>;
}
