export type Archive = {name: string; size_bytes: number; created_at: string};
export type BackupList = {items: Archive[]; total_bytes: number};
export type Settings = {enabled: boolean; interval_minutes: number; max_storage_gb: number; max_count: number};
export const intervals = [30,60,120,180,300,480];
export function validSettings(value: Settings) {
  return intervals.includes(value.interval_minutes) && Number.isInteger(value.max_storage_gb) && value.max_storage_gb >= 1 && value.max_storage_gb <= 1048576 && Number.isInteger(value.max_count) && value.max_count >= 1 && value.max_count <= 1000000;
}
export function sizeLabel(value: number) {
  if (value > 0 && value < 1024 / 100) return '<0.01 KB';
  const units = ['KB', 'MB', 'GB', 'TB'];
  let i = 0, size = value / 1024;
  while (size >= 1024 && i < units.length - 1) { size /= 1024; i++; }
  return `${Number(size.toFixed(2))} ${units[i]}`;
}
export async function backupRequest<T>(url: string, method='GET', body?: unknown, signal?: AbortSignal): Promise<T> {
  const response = await fetch(url, {method, signal, credentials:'same-origin', cache:'no-store', headers: {'X-MCS-Request':'1', ...(body === undefined ? {} : {'Content-Type':'application/json'})}, body: body === undefined ? undefined : JSON.stringify(body)});
  if (!response.ok) {
    const error = await response.json().catch(()=>null);
    throw new Error(error?.message || `请求失败 (${response.status})`);
  }
  return response.status === 204 ? undefined as T : response.json();
}
export const message = (error: unknown) => error instanceof Error ? error.message : '请求未完成';
