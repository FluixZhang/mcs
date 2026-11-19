import React, { useCallback, useRef, useState } from 'react';
import ReactDOM from 'react-dom/client';
import '../../../src/index.css';
import { FileManager, type LeaveGuard } from '../../../src/components/workspace/files/FileManager';

declare global {
  interface Window {
    __FM_TEST__?: {
      triggerLeaveGuard: () => boolean;
      getLeaveCount: () => number;
      setServerState: (next: string) => void;
      setRecoveryNeeded: (next: boolean) => void;
    };
  }
}

function FixtureApp() {
  const params = new URLSearchParams(window.location.search);
  const instanceId = params.get('instanceId') || 'test-instance';
  const [serverState, setServerState] = useState(params.get('serverState') || 'STOPPED');
  const [recoveryNeeded, setRecoveryNeeded] = useState(params.get('recoveryNeeded') === '1');
  const [leaveCount, setLeaveCount] = useState(0);
  const guardRef = useRef<LeaveGuard | null>(null);

  const handleGuard = useCallback((guard: LeaveGuard | null) => {
    guardRef.current = guard;
  }, []);

  window.__FM_TEST__ = {
    triggerLeaveGuard: () => {
      if (!guardRef.current) return true;
      return guardRef.current(() => setLeaveCount((count) => count + 1));
    },
    getLeaveCount: () => leaveCount,
    setServerState,
    setRecoveryNeeded,
  };

  return (
    <div className="h-screen w-screen flex flex-col min-h-0 overflow-hidden bg-[#121411]">
      <header className="px-3 py-1.5 border-b border-[#283321] bg-[#1a1e18] text-xs font-mono-code flex items-center justify-between shrink-0">
        <span data-testid="fixture-meta">
          instance={instanceId} · state={serverState} · recovery={recoveryNeeded ? '1' : '0'}
        </span>
        <span data-testid="fixture-leave-count">leaves={leaveCount}</span>
      </header>
      <main className="flex-1 mc-scrollbar flex flex-col min-h-0 overflow-hidden p-0">
        <div className="w-full mx-auto flex flex-col flex-1 min-h-0 max-w-none h-full">
          <FileManager
            key={instanceId}
            instanceId={instanceId}
            serverState={serverState}
            recoveryNeeded={recoveryNeeded}
            onGuard={handleGuard}
          />
        </div>
      </main>
    </div>
  );
}

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <FixtureApp />
  </React.StrictMode>,
);
