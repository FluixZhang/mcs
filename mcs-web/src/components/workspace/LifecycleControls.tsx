import { useEffect, useRef, useState } from 'react';
import { RotateCw, Square } from 'lucide-react';
import { WorkspaceDialog } from './WorkspaceDialog';
import { DelayPicker, LoadingSettings, useRestartSettings } from './RestartFields';
import { lifecycleAction } from './restartSettings';
import { fetchInstanceOperations } from './operationsTypes';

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

export function LifecycleControls({ instanceId, name, running, onAccepted, showToast }: {
  instanceId: string; name: string; running: boolean; onAccepted: () => void; showToast: (message: string) => void;
}) {
  const [action, setAction] = useState<Action | null>(null);
  const [hint, setHint] = useState('正在确认实例操作状态…');
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    if (!running) return;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    async function check() {
      try {
        let before: number | undefined;
        let message = '';
        do {
          const page = await fetchInstanceOperations(instanceId, { status: 'running', before, limit: 100 }, controller.signal);
          if (controller.signal.aborted) return;
          const op = page.items.find(item => item.kind === 'lifecycle_stop' || item.kind === 'lifecycle_restart');
          if (op) {
            const label = op.kind === 'lifecycle_stop' ? '关停' : '重启';
            message = `${label}${op.phase === 'countdown' ? '倒计时中' : '执行中'}，暂不能再次关停或重启。`;
            setAction(null);
            break;
          }
          before = page.next_before ?? undefined;
        } while (before !== undefined);
        setHint(message);
      } catch {
        if (!controller.signal.aborted) setHint(previous => previous || '暂时无法确认操作状态，正在重试…');
      }
      if (!controller.signal.aborted) timer = setTimeout(check, 3000);
    }
    void check();
    return () => { controller.abort(); clearTimeout(timer); };
  }, [instanceId, running, revision]);
  return <>
    {running && <button type="button" title={hint || '关停实例'} disabled={!!hint} className="mc-btn mc-btn-red gap-1.5 disabled:opacity-50" onClick={() => setAction('stop')}><Square size={12} />关停</button>}
    <button type="button" title={running ? hint || '重启实例' : '实例未运行'} disabled={!running || !!hint} className="mc-btn mc-btn-gold gap-1.5 disabled:opacity-50" onClick={() => setAction('restart')}><RotateCw size={12} />重启</button>
    {running && hint && <span role="status" className="text-xs text-[#e5c158]">{hint}</span>}
    {action && running && <Confirmation instanceId={instanceId} name={name} action={action} close={() => setAction(null)} accepted={() => {
      setHint(`${action === 'stop' ? '关停' : '重启'}请求已受理，正在同步状态…`); setRevision(value => value + 1);
      setAction(null); showToast(`${action === 'stop' ? '关停' : '重启'}请求已受理`); onAccepted();
    }} />}
  </>;
}
