import { useEffect, useRef, useState } from 'react';

/** A changed token is a reason to read, not the value of a lock. Serialize
 * reads and coalesce intervening changes into one trailing reconciliation. */
export function useModResource(scope: string, enabled: boolean, token: string, live: boolean,
  read: (signal: AbortSignal) => Promise<void>, fallbackMs = 4000) {
  const [verified, setVerified] = useState<string | null>(null);
  const settings = useRef({ token, live, read, fallbackMs });
  settings.current = { token, live, read, fallbackMs };
  const wake = useRef<() => void>(() => {});
  useEffect(() => {
    setVerified(null);
    if (!enabled) return;
    let disposed = false;
    let active: AbortController | undefined;
    let timer: ReturnType<typeof setTimeout>;
    async function run() {
      if (disposed || active || document.hidden) return;
      clearTimeout(timer);
      const controller = new AbortController(); active = controller;
      const current = settings.current;
      const timeout = setTimeout(() => controller.abort(), 15000);
      let ok = false;
      try {
        await current.read(controller.signal);
        ok = !controller.signal.aborted;
      } catch { /* Resource owner displays the scoped read error. */ }
      finally {
        clearTimeout(timeout); active = undefined;
        if (!disposed) {
          setVerified(ok ? `${scope}:${current.token}` : null);
          if (settings.current.token !== current.token) void run();
          else if (!ok || !settings.current.live) timer = setTimeout(run, settings.current.fallbackMs);
        }
      }
    }
    wake.current = run;
    return () => { disposed = true; active?.abort(); clearTimeout(timer); wake.current = () => {}; };
  }, [scope, enabled]);
  useEffect(() => {
    // StrictMode can dispose a mount before the initial read is needed.
    let cancelled = false;
    queueMicrotask(() => { if (!cancelled) wake.current(); });
    return () => { cancelled = true; };
  }, [scope, enabled, token]);
  return enabled && verified === `${scope}:${token}`;
}
