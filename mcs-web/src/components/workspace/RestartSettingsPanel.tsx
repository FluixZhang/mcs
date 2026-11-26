import { useId, useRef, useState } from 'react';
import { Clock3, Save, Timer } from 'lucide-react';
import { DelayPicker, LoadingSettings, useRestartSettings } from './RestartFields';
import { normalizeTime, restartSettings, type RestartSettings } from './restartSettings';
import './restart-settings.css';

type Draft = Pick<RestartSettings, 'enabled' | 'time' | 'delay_seconds'>;

export default function RestartSettingsPanel({ instanceId }: { instanceId: string }) {
  const formId = useId();
  const { data, error, setError, retry, request, setData } = useRestartSettings(instanceId);
  const [changes, setChanges] = useState<Partial<Draft>>({});
  const [busy, setBusy] = useState(false);
  const [saved, setSaved] = useState(false);
  const locked = useRef(false);
  const edit = (patch: Partial<Draft>) => {
    setSaved(false); setError(''); setChanges(prev => ({ ...prev, ...patch }));
  };
  const draft = data && { ...data, ...changes };
  const time = draft && normalizeTime(draft.time);
  const dirty = !!(data && draft && (data.enabled !== draft.enabled || data.time !== time || data.delay_seconds !== draft.delay_seconds));
  const save = async () => {
    const signal = request.current?.signal;
    if (!draft || !time || !dirty || !signal || signal.aborted || locked.current) return;
    locked.current = true; setBusy(true); setError('');
    try {
      const result = await restartSettings(instanceId, signal, { enabled: draft.enabled, time, delay_seconds: draft.delay_seconds });
      if (!signal.aborted) { setData(result); setChanges({}); setSaved(true); }
    } catch (err) {
      if (!signal.aborted) setError(err instanceof Error ? err.message : '保存失败');
    } finally {
      locked.current = false; if (!signal.aborted) setBusy(false);
    }
  };
  const saveDisabledReason = busy
    ? '正在保存设置'
    : !draft
      ? '正在读取设置'
      : !time
        ? '请输入 00:00–23:59 的有效时间'
        : !dirty
          ? '没有未保存的更改'
          : '';
  return <section className="mc-panel restart-settings-panel">
    <header className="ui-page-header">
      <h2 className="ui-panel-title"><Clock3 />每日重启</h2>
      <button form={formId} type="submit" disabled={!draft || !dirty || !time || busy} title={saveDisabledReason || '保存每日重启设置'} className="ui-btn mc-btn mc-btn-green gap-2"><Save size={14} />{busy ? '保存中…' : '保存设置'}</button>
    </header>
    <div className="restart-settings-body">{!draft ? <LoadingSettings error={error} retry={retry} /> : <form id={formId} className="restart-settings-form" onSubmit={e => { e.preventDefault(); void save(); }}>
      <div className="restart-settings-intro">
        <div><h3>每日计划</h3><p>设置每天的倒计时开始时间和重启前的等待时长。</p></div>
        <span className="restart-settings-timezone">时区：{draft.timezone}</span>
      </div>
      <fieldset disabled={busy} className="space-y-5">
        <label className="flex cursor-pointer items-center justify-between gap-3 border border-[#454f3c] bg-[#191e16] px-4 py-3 text-sm font-bold">
          启用每日重启
          <span className="relative inline-flex shrink-0"><input type="checkbox" role="switch" className="peer sr-only" checked={draft.enabled}
            onChange={e => edit({ enabled: e.target.checked, ...(!time && !e.target.checked && { time: data!.time }) })} />
            <span className="h-6 w-11 border-2 border-black bg-[#464c40] peer-checked:bg-[#548a3f] peer-focus-visible:outline-2 peer-focus-visible:outline-white" />
            <span className="pointer-events-none absolute left-1 top-1 size-4 bg-[#e3eadb] transition-transform peer-checked:translate-x-5" />
          </span>
        </label>
        {draft.enabled && <div className="restart-settings-schedule">
          <div>
          <label className="block w-fit space-y-2 text-xs font-bold text-[#cdd6c6]"><span className="flex items-center gap-1.5"><Timer size={14} />倒计时开始时间</span>
            <input aria-invalid={!time} aria-describedby={!time ? 'restart-time-error' : undefined} autoComplete="off" placeholder="HH:MM"
              className="block w-36 max-w-full border-2 border-[#48513e] bg-[#12160f] px-3 py-2 text-lg tabular-nums text-[#f1dea7] focus:border-[#d2b15a]"
              value={draft.time} onChange={e => edit({ time: e.target.value })} onBlur={() => { if (time && time !== draft.time) edit({ time }); }} />
          </label>
          {!time && <p id="restart-time-error" role="alert" className="text-xs text-[#ffb0b0]">请输入 00:00–23:59 的有效时间</p>}
          </div>
          <DelayPicker options={[0, ...draft.delay_options]} value={draft.delay_seconds} change={delay_seconds => edit({ delay_seconds })} />
        </div>}
        <div className="restart-settings-feedback" aria-live="polite">
          {saved ? <span role="status" className="text-[#8fdf76]">已保存</span> : <span>{dirty ? '有未保存的更改' : draft.enabled ? '每日重启已启用' : '每日重启已关闭'}</span>}
          {error && <span role="alert" className="text-[#ffb0b0]">{error}</span>}
        </div>
      </fieldset>
    </form>}</div>
  </section>;
}
