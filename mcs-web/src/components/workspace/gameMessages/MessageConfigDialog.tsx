import React, { useId, useState } from 'react';
import { WorkspaceDialog } from '../WorkspaceDialog';

import { parseMessageConfig, type MessageConfig } from './messageApi';

export function MessageConfigDialog({ config, onSave, onClose }: {
  config: MessageConfig;
  onSave: (config: MessageConfig) => Promise<void>;
  onClose: () => void;
}) {
  const formId = useId();
  const [draft, setDraft] = useState(config);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const close = () => { if (!busy) onClose(); };
  const save = async (event: React.FormEvent) => {
    event.preventDefault();
    if (busy) return;
    setBusy(true);
    setError('');
    try { await onSave(parseMessageConfig(draft)); onClose(); }
    catch (reason) { setError(reason instanceof Error ? reason.message : '保存失败，请重试。'); }
    finally { setBusy(false); }
  };
  return <WorkspaceDialog title="游戏消息设置" onClose={close} footer={<>
    <button type="button" className="ui-btn mc-btn mc-btn-gray" disabled={busy} onClick={close}>取消</button>
    <button type="submit" form={formId} className="ui-btn mc-btn mc-btn-green" disabled={busy}>{busy ? '保存中…' : '保存设置'}</button>
  </>}>
    <form id={formId} onSubmit={save} className="space-y-4 text-sm">
      <p className="text-[#b7bdb0]">调低保留上限可能永久删除旧记录。</p>
      <label className="block space-y-1">
        <span className="block">保留运行次数（1–500）</span>
        <input className="mc-input w-full" type="number" required min={1} max={500} step={1} disabled={busy} value={draft.retention_runs} onChange={event => setDraft({ ...draft, retention_runs: Number(event.target.value) })} />
      </label>
      <label className="block space-y-1">
        <span className="block">历史消息总容量上限（MiB，1–1024）</span>
        <input className="mc-input w-full" type="number" required min={1} max={1024} step="any" disabled={busy} value={draft.max_total_bytes / 1048576} onChange={event => setDraft({ ...draft, max_total_bytes: Math.round(Number(event.target.value) * 1048576) })} />
      </label>
      <label className="block space-y-1">
        <span className="block">消息批次间隔（50–5000 毫秒，下次运行生效）</span>
        <input className="mc-input w-full" type="number" required min={50} max={5000} step={1} disabled={busy} value={draft.batch_interval_ms} onChange={event => setDraft({ ...draft, batch_interval_ms: Number(event.target.value) })} />
      </label>
      {error && <p role="alert" className="text-[#ff8d8d] break-words">{error}</p>}
    </form>
  </WorkspaceDialog>;
}
