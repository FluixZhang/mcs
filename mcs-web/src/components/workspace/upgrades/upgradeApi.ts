import type { Release } from './UpgradeVersionChooser';

export const upgradePhases = { preparing: '分析中', review: '待确认', executing: '升级中', recovery_required: '待核对', completed: '已完成', cancelled: '已取消', failed: '失败' } as const;
export type UpgradePhase = keyof typeof upgradePhases;
export type Pin = { provider: 'mr' | 'cf'; manual_project?: boolean; project_id: string; version_id: string };
export const pin = (release: Release): Pin => ({ ...release, provider: release.provider === 'curseforge' ? 'cf' : 'mr' });
export type Provider = { file: string; version: string | null; sha512: string };
export type Issue = { id: string; code: string; direction: string; file: string; dependency: string; range: string; providers: Provider[]; previous_providers?: Provider[]; message: string };
export type Analysis = {
  changes: { source: string | null; file: string; enabled: boolean; old_version: string | null; version: string | null }[];
  issues: Issue[]; baseline: Issue[]; resolved: Issue[]; cycles: string[][];
  relations: { file: string; dependency: string; range: string; kind: string; providers: Provider[] }[];
  required_acceptances: string[];
};
export type Upgrade = { id: string; instance_id: string; file: string; revision: number; target: Pin; phase: UpgradePhase; analysis: Analysis | null;
  edits: { file: string; destination: string; target: Pin; sha512: string }[]; changed_files: string[]; accepted?: string[]; message: string | null; unified_operation_id?: string | null };
export const isLive = (view?: Upgrade | null) => !!view && !['completed', 'cancelled', 'failed'].includes(view.phase);
export type UpgradeAction = 'confirm' | 'cancel' | 'recover' | 'plan' | 'decisions';

export async function readUpgrade(instanceId: string, suffix: string, body?: object, signal?: AbortSignal): Promise<Upgrade | null> {
  const response = await fetch(`/api/instances/${encodeURIComponent(instanceId)}/mods/upgrades${suffix}`, {
    method: body ? 'POST' : 'GET', credentials: 'same-origin', headers: { 'X-MCS-Request': '1', ...(body ? { 'Content-Type': 'application/json' } : {}) },
    body: body && JSON.stringify(body), signal,
  });
  if (!response.ok) {
    const value = await response.json().catch(() => null);
    throw new Error(value?.message || `无法读取升级状态（${response.status}）`);
  }
  const view = await response.json();
  if (view === null && !body && !suffix) return null;
  if (!view || view.instance_id !== instanceId || typeof view.id !== 'string' || !Object.hasOwn(upgradePhases, view.phase) || !Number.isInteger(view.revision)) throw new Error('升级状态无效');
  return view as Upgrade;
}
