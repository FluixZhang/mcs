import type { RelationEvidence } from './ModDependenciesView';

export function parsePlatformRef(source: string, raw: string) {
  const match = source === 'modrinth' ? /^modrinth:([\w-]{1,64})(?:@([\w-]{1,64}))?$/.exec(raw)
    : source === 'curseforge' ? /^curseforge:(version|[1-9]\d{0,15})(?:@([1-9]\d{0,15}))?$/.exec(raw) : null;
  if (!match || (match[1] === 'version' && !match[2])) return null;
  return {project: match[1] === 'version' ? null : match[1], pin: match[2]};
}

export const missingVersion = '未获取版本号，请同步模组信息';

export function safeText(value: string | null | undefined, ev: RelationEvidence) {
  const ref = parsePlatformRef(ev.source, ev.dependency_id);
  const text = typeof value === 'string' ? value.trim() : null;
  return text && ![ev.dependency_id, ref?.project, ref?.pin, ev.target_release_id].includes(text) ? text : null;
}

// Version labels belong to this declaration, never to another grouped row or mod.
export function describeVersions(ev: RelationEvidence, targetFile: string | null) {
  const ref = parsePlatformRef(ev.source, ev.dependency_id);
  const scope = !ref ? '声明范围未知' : !ref.pin ? '仅指定项目，未限定版本' : ev.source === 'curseforge' ? 'CurseForge 指定文件'
    : `Modrinth 指定版本：${safeText(ev.requested_version, ev) ?? missingVersion}`;
  const localNumber = safeText(ev.local_release_version, ev) ?? safeText(ev.target_version, ev)
    ?? (targetFile || ev.target_release_id ? missingVersion : null);
  return {scope, localNumber};
}
