export type MemoryUnit = 'MB' | 'GB';
export function splitMemory(value: string | null): { value: string; unit: MemoryUnit } {
  const match = (value ?? '').trim().match(/^(\d+)\s*(M|G|MB|GB)$/i);
  return match ? { value: match[1], unit: match[2].toUpperCase().startsWith('G') ? 'GB' : 'MB' } : { value: value ?? '', unit: 'MB' };
}
export function memoryPayload(value: string, unit: MemoryUnit): string {
  const match = value.trim().match(/^(\d+)\s*(M|G|MB|GB)?$/i);
  if (!match) throw new Error('内存支持整数及 MB/GB，例如 2048MB 或 4GB');
  const selected = match[2] ? (match[2].toUpperCase().startsWith('G') ? 'GB' : 'MB') : unit;
  const amount = Number(match[1]);
  const mb = amount * (selected === 'GB' ? 1024 : 1);
  if (!Number.isSafeInteger(mb) || mb < 1 || mb > 1048576) throw new Error('内存大小应在 1 MB–1 TB 之间');
  return `${amount}${selected}`;
}
export function rawFlagProblem(value: string): string | null {
  if (/^-Xm[sx]|^-XX:(?:MaxHeapSize|InitialHeapSize|MaxRAM|InitialRAM|MinRAM)/.test(value.trim())) return '内存参数只能通过内存控件修改';
  if (/^(?:@|-jar|-cp|--class-path|--module-path|-javaagent|-agentpath|-agentlib|-Xrun|nogui|--nogui)/.test(value.trim())) return '入口、nogui 与执行代理不可在自定义参数中输入';
  return null;
}
