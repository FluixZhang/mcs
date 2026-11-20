interface Status {
  instance_state: string;
  squaremap_running?: boolean | null;
  runtime_evidence: string;
}

/** Disk publications survive shutdown. Only a current running instance can have a live overlay. */
export function runtimeLabel(data: Status, appState?: string) {
  const states = [data.instance_state.toLowerCase(), appState?.toLowerCase()].filter(Boolean);
  if (states.some(s => s === 'stopped' || s === 'crashed') || data.squaremap_running === false) return '未运行';
  if (!states.every(s => s === 'running')) return '待确认';
  if (data.squaremap_running === true) return '运行中';
  return data.runtime_evidence === 'recent_publication' ? '本次已发布' : '待确认';
}

export function statusInterval(appState?: string) {
  switch (appState?.toLowerCase()) {
    case 'starting': case 'stopping': return 10000;
    case 'stopped': case 'crashed': return 0;
    default: return 25000;
  }
}
