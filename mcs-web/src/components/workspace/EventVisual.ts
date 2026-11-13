import { AlertCircle, Cpu, FileSearch, Package, Play, PowerOff, RefreshCw, ScrollText, Trash2, type LucideIcon } from 'lucide-react';

/** Gemini's compact event icon scheme; raw event kinds remain unchanged. */
export function getEventVisual(kind: string): { Icon: LucideIcon; color: string } {
  if (kind.includes('crash') || kind.includes('fail')) return { Icon: AlertCircle, color: '#ff6b6b' };
  if (['start', 'started', 'mod_enable'].includes(kind)) return { Icon: Play, color: '#8fdf76' };
  if (['stop', 'stopped', 'mod_disable', 'mod_disable_clients'].includes(kind)) return { Icon: PowerOff, color: '#e5c158' };
  if (kind === 'mod_diagnose') return { Icon: FileSearch, color: '#6cdbf0' };
  if (['recover', 'mod_sync', 'mod_scan', 'mod_refresh'].includes(kind)) return { Icon: RefreshCw, color: '#8fdf76' };
  if (['mod_delete', 'mod_metadata_clear'].includes(kind)) return { Icon: Trash2, color: '#ff8888' };
  if (kind.startsWith('bridge_')) return { Icon: Cpu, color: '#cca2f7' };
  if (['install', 'register'].includes(kind)) return { Icon: Package, color: '#6cdbf0' };
  return { Icon: ScrollText, color: '#a4ad9f' };
}
