import React, { useEffect, useRef, useState } from 'react';
import { WorkspaceDialog } from './WorkspaceDialog';

/** Only the explicit destructive button submits. Abort and discard stale completions on unmount. */
export function ConfirmHistoryDelete({ title, children, url, onDone, onClose }: {
  title: string; children: React.ReactNode; url: string;
  onDone: (result?: { cleared_operations?: number; cleared_events?: number; skipped_operations?: number }) => void;
  onClose: () => void;
}) {
  const request = useRef<AbortController | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  useEffect(() => () => request.current?.abort(), []);
  async function submit() {
    if (request.current) return;
    const controller = new AbortController();
    request.current = controller;
    setBusy(true); setError('');
    try {
      const response = await fetch(url, { method: 'DELETE', credentials: 'same-origin', headers: { 'X-MCS-Request': '1' }, signal: controller.signal });
      if (!response.ok) {
        const body = await response.json().catch(() => null);
        throw new Error(body?.message || `HTTP ${response.status}`);
      }
      const result = response.status === 204 ? undefined : await response.json().catch(() => undefined);
      if (!controller.signal.aborted) onDone(result);
    } catch (reason) {
      if (!controller.signal.aborted) setError(reason instanceof Error ? reason.message : '删除失败，请重试。');
    } finally {
      request.current = null;
      if (!controller.signal.aborted) setBusy(false);
    }
  }
  return <WorkspaceDialog title={title} compact danger onClose={() => { if (!busy) onClose(); }} footer={<>
    <button type="button" className="mc-btn mc-btn-gray" disabled={busy} onClick={onClose}>取消</button>
    <button type="button" className="mc-btn mc-btn-red" disabled={busy} onClick={submit}>{busy ? '处理中…' : '确认删除'}</button>
  </>}><p className="text-sm leading-relaxed">{children}</p>
    {error && <p role="alert" className="mt-2 text-xs text-[#ffaaa0]">{error}</p>}
  </WorkspaceDialog>;
}
