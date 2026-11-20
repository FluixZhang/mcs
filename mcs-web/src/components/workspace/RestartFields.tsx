import { useEffect, useRef, useState } from 'react';
import { delayLabel, restartSettings, type RestartSettings } from './restartSettings';

// Consumers are keyed by instance (and, for confirmations, by action). Each
// mount owns its requests, so switching context cannot apply an old response.
export function useRestartSettings(id: string) {
  const [data, setData] = useState<RestartSettings | null>(null);
  const [error, setError] = useState('');
  const [revision, setRevision] = useState(0);
  const request = useRef<AbortController | null>(null);
  useEffect(() => {
    const controller = new AbortController();
    request.current = controller;
    setData(null); setError('');
    restartSettings(id, controller.signal).then(value => {
      if (!controller.signal.aborted) setData(value);
    }).catch(e => { if (!controller.signal.aborted) setError(e.message); });
    return () => controller.abort();
  }, [id, revision]);
  return { data, error, setError, setData, request, retry: () => setRevision(v => v + 1) };
}

export function DelayPicker({ options, value, change }: { options: number[]; value: number; change: (seconds: number) => void }) {
  return <fieldset>
    <legend className="mb-2 text-xs font-bold text-[#cdd6c6]">倒计时</legend>
    <div className="flex flex-wrap gap-1.5">{options.map(seconds => <label key={seconds}
      className={`relative shrink-0 whitespace-nowrap cursor-pointer border px-3 py-2 text-xs has-focus-visible:outline-2 has-focus-visible:outline-white ${value === seconds ? 'border-[#d2b15a] bg-[#352d16] text-[#ffe098]' : 'border-[#48513e] bg-[#151913] text-[#acb6a5]'}`}>
      <input className="sr-only" type="radio" name="countdown" checked={value === seconds} onChange={() => change(seconds)} />{delayLabel(seconds)}
    </label>)}</div>
  </fieldset>;
}

export function LoadingSettings({ error, retry }: { error: string; retry: () => void }) {
  return error ? <div role="alert" className="flex items-center gap-3 text-xs text-[#ffb0b0]">{error}<button className="mc-btn mc-btn-gray" onClick={retry}>重试</button></div>
    : <p role="status" className="text-xs text-[#a4ad9f]">正在读取设置…</p>;
}
