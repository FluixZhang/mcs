// Presentation only. Risk codes, blockers and acknowledgement always come from the plan.
export function loaderRiskDetails(messages: string[]) {
  const candidates = new Map<string, Set<string>>();
  const installed = new Set<string>();
  const other = new Set<string>();
  for (const message of messages) for (const line of message.split('\n').map(s => s.trim()).filter(Boolean)) {
    // Older plans combine this batch-wide check with the first candidate's messages.
    const existing = /^(?:.*?\.jar: )?已安装语言 Loader (.+)$/i.exec(line);
    if (existing) { installed.add(existing[1]); continue; }
    const requirement = /^(.*?\.jar): 待安装模组: 缺少语言 Loader (\S+) 的实际版本或约束不可判定，无法验证 (.+)$/i.exec(line);
    if (!requirement) { other.add(line); continue; }
    const [, file, loader, range] = requirement;
    const minimum = /^\[([0-9]+(?:\.[0-9]+)*),\)$/.exec(range);
    const label = `${loader}：${minimum ? `${minimum[1]} 或更高版本` : range}`;
    if (!candidates.has(label)) candidates.set(label, new Set());
    candidates.get(label)!.add(file);
  }
  return { candidates: Array.from(candidates, ([label, files]) => ({ label, files: [...files] })), installed: [...installed], other: [...other] };
}
