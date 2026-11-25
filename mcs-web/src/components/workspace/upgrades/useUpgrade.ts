import { useCallback, useEffect, useRef, useState } from 'react';
import type { ModsStream } from '../useModsStream';
import { useModResource } from '../useModResource';
import { isLive, readUpgrade, type Upgrade, type UpgradeAction } from './upgradeApi';

/** The server's latest operation is authoritative, including after a lost POST response. */
export function useUpgrade(instanceId: string, stream: ModsStream) {
  const [view, setView] = useState<Upgrade | null>(null);
  const [checked, setChecked] = useState(false);
  const [statusError, setStatusError] = useState('');
  const [error, setError] = useState('');
  const [posting, setPosting] = useState(false);
  const [open, setOpen] = useState(false);
  const inFlight = useRef(false);
  const [creatingAfter, setCreatingAfter] = useState<string | null | undefined>(undefined);
  const createBaseline = useRef<string | null | undefined>(undefined);
  const session = useRef<AbortController | null>(null);
  const latest = useRef<Upgrade | null>(null);
  const seq = useRef(0);
  const [manual, setManual] = useState(0);
  const refresh = useCallback(() => setManual(v => v + 1), []);
  const [inventoryRevision, setInventoryRevision] = useState(0);
  const apply = useCallback((value: Upgrade | null) => {
    if (value && latest.current?.id === value.id && value.revision < latest.current.revision) return;
    if (value && !isLive(value) && (latest.current?.id !== value.id || isLive(latest.current))) setInventoryRevision(r => r + 1);
    latest.current = value; setView(value); setChecked(true); setStatusError('');
  }, []);
  const read = useCallback(async (signal: AbortSignal) => {
    const controller = session.current;
    if (!controller || controller.signal.aborted) return;
    const ticket = ++seq.current;
    try {
      const value = await readUpgrade(instanceId, '', undefined, signal);
      if (!signal.aborted && !controller.signal.aborted && ticket === seq.current) {
        if (createBaseline.current !== undefined && (!value || value.id === createBaseline.current)) return;
        apply(value);
      }
    } catch (err) {
      if (!signal.aborted && !controller.signal.aborted && ticket === seq.current) setStatusError(err instanceof Error ? err.message : '升级状态未核实');
      throw err;
    }
  }, [apply, instanceId]);
  useEffect(() => {
    const controller = new AbortController(); session.current = controller;
    createBaseline.current = undefined; setCreatingAfter(undefined);
    setChecked(false); setStatusError(''); setError(''); setPosting(false); setOpen(false); latest.current = null; setView(null); inFlight.current = false;
    return () => { controller.abort(); session.current = null; };
  }, [instanceId]);
  const verified = useModResource(instanceId, stream.enabled, `${stream.token('upgrade')}:${manual}`, stream.live, read, isLive(view) ? 1500 : 5000);
  const submit = async (body: object, action?: UpgradeAction) => {
    const controller = session.current;
    if (!controller || inFlight.current || !verified || !checked || statusError) return false;
    if (action ? !view || !isLive(view) : isLive(view)) return false;
    inFlight.current = true; ++seq.current; setPosting(true); setError('');
    if (!action) { createBaseline.current = view?.id ?? null; setCreatingAfter(createBaseline.current); setOpen(true); }
    try {
      const value = await readUpgrade(instanceId, action ? `/${encodeURIComponent(view!.id)}/${action}` : '', action ? { ...body, revision: view!.revision } : body, controller.signal);
      if (controller.signal.aborted || !value) return false;
      if (action && value.id !== view!.id) throw new Error('升级任务已变化');
      ++seq.current; apply(value); return true;
    } catch (err) {
      if (!controller.signal.aborted) setError(err instanceof Error ? err.message : '升级请求失败');
      return false;
    } finally {
      if (!controller.signal.aborted) { createBaseline.current = undefined; setCreatingAfter(undefined); inFlight.current = false; setPosting(false); setChecked(false); void refresh(); }
    }
  };
  return { view, checked: checked && verified, posting, creating: creatingAfter !== undefined && (!view || view.id === creatingAfter), open, setOpen, error, clearError: () => setError(''), statusError, refresh, submit, inventoryRevision,
    locked: !verified || !checked || !!statusError || posting || isLive(view) };
}
