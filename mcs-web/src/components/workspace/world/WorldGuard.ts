import { createContext } from 'react';
import type { LeaveGuard } from '../files/FileManager';

export type WorldGuardProps = { onGuard?: (guard: LeaveGuard | null) => void };
export const WorldGuardContext = createContext<WorldGuardProps['onGuard']>(undefined);
