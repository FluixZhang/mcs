import { AlertCircle, Cpu, FileSearch, Package, Play, PowerOff, RefreshCw, ScrollText, Trash2, type LucideIcon } from 'lucide-react';

/** Gemini's compact event icon scheme; raw event kinds remain unchanged. */
export function getEventVisual(kind: string): { Icon: LucideIcon; color: string } {
  if (kind.includes('crash') || kind.includes('fail')) return { Icon: AlertCircle, color: '#ff6b6b' };
  if (['start', 'started', 'mod_enable'].includes(kind)) return { Icon: Play, color: '#8fdf76' };
  if (['stop', 'stopped', 'mod_disable', 'mod_disable_clients', 'mod_impact', 'mod_impact_disable'].includes(kind)) return { Icon: PowerOff, color: '#e5c158' };
  if (kind === 'mod_diagnose' || kind === 'mod_add_required_scan') return { Icon: FileSearch, color: '#6cdbf0' };
  if (['recover', 'mod_sync', 'mod_scan', 'mod_refresh', 'mod_recovery_accept_intent', 'mod_recovery_confirmed'].includes(kind) || kind.startsWith('mod_recovery')) return { Icon: RefreshCw, color: '#8fdf76' };
  if (['mod_delete', 'mod_metadata_clear', 'mod_impact_delete'].includes(kind)) return { Icon: Trash2, color: '#ff8888' };
  if (kind.startsWith('bridge_')) return { Icon: Cpu, color: '#cca2f7' };
  if (['install', 'register', 'mod_install', 'mod_upload', 'mod_additions', 'upload_inspect', 'community_prepare', 'mod_add_prepare', 'mod_upload_inspect', 'mod_install_success'].includes(kind) || kind.startsWith('mod_addition') || kind.startsWith('mod_install') || kind.startsWith('mod_add_')) return { Icon: Package, color: '#6cdbf0' };
  return { Icon: ScrollText, color: '#a4ad9f' };
}
