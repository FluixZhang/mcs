/** Translate known supervisor messages without guessing a Minecraft root cause. */
export function formatInstanceError(value: unknown): string | null {
  if (typeof value !== 'string' || !value.trim()) return null;
  const message = value.trim();
  if (message.includes('Bridge readiness failed')) {
    return message.replace('Bridge readiness failed', '旧版 Bridge 就绪检查未通过，管理器终止了进程（当前版本已取消启动就绪时限；详见该次日志）');
  }
  if (message === 'Server process exited unexpectedly') return '服务端进程异常退出，请查看对应运行日志。';
  const exit = message.match(/^Process exited with exit status: (\d+)$/);
  if (exit) return `服务端进程异常退出（退出码 ${exit[1]}），请查看对应运行日志中的错误及异常堆栈。`;
  return message;
}
