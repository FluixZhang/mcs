import { lazy, Suspense, useCallback, useRef, useState } from 'react';
import { Folder, Package } from 'lucide-react';
import { ModsPanel } from '../ModsPanel';
import type { LeaveGuard } from './FileManager';
const FileManager = lazy(() => import('./FileManager').then(module => ({ default: module.FileManager })));
import './files.css';

export function ModsWorkspace({ instanceId, serverState, recoveryNeeded, onGuard }: { instanceId: string; serverState?: string; recoveryNeeded?: boolean; onGuard: (guard: LeaveGuard | null) => void }) {
  const [tab, setTab] = useState<'mods' | 'files'>('mods');
  const guard = useRef<LeaveGuard | null>(null);
  const register = useCallback((next: LeaveGuard | null) => { guard.current = next; onGuard(next); }, [onGuard]);
  const select = (next: 'mods' | 'files') => { if (tab === next) return; if (guard.current) guard.current(() => setTab(next)); else setTab(next); };
  return <div className="mods-workspace">
    <nav className="files-tabs" aria-label="模组管理子页"><button className={tab === 'mods' ? 'active' : ''} aria-current={tab === 'mods' ? 'page' : undefined} onClick={() => select('mods')}><Package size={15} />模组列表</button><button className={tab === 'files' ? 'active' : ''} aria-current={tab === 'files' ? 'page' : undefined} onClick={() => select('files')}><Folder size={15} />实例文件</button></nav>
    <div hidden={tab !== 'mods'}><ModsPanel instanceId={instanceId} serverState={serverState} recoveryNeeded={recoveryNeeded} /></div>
    {tab === 'files' && <Suspense fallback={<p className="file-hint">加载文件管理器…</p>}><FileManager instanceId={instanceId} serverState={serverState} recoveryNeeded={recoveryNeeded} onGuard={register} /></Suspense>}
  </div>;
}
