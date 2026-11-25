import { createContext, useCallback, useRef } from 'react';
import type { LeaveGuard } from '../files/FileManager';

export type WorldGuardProps = { onGuard?: (guard: LeaveGuard | null) => void };
export const WorldGuardContext = createContext<WorldGuardProps['onGuard']>(undefined);

/** Let local navigation and the outer workspace consult the same editor guard. */
export function useGuardRelay(parent?: WorldGuardProps['onGuard']) {
  const current = useRef<LeaveGuard | null>(null);
  const register = useCallback((guard: LeaveGuard | null) => {
    current.current = guard;
    parent?.(guard);
  }, [parent]);
  const leave = (next: () => void) => { if (current.current) current.current(next); else next(); };
  return { register, leave };
}
