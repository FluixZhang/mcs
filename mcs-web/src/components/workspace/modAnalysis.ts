import type { DuplicateGroup } from './ArchiveIdentities';
import type { DependencyRelations, RelationEvidence } from './ModDependenciesView';
import { parsePlatformRef, safeText } from './dependencyVersions.ts';

export const NO_MODRINTH_INFO = '未在 modrinth 找到模组信息。';

type ReportDependency = { mod_id: string; status: string; kind?: string; provider_file?: string | null };
type AssessmentFacts = { compatible?: boolean | null; incompatible_reason?: string | null;
  required_by?: {file: string}[];
  platform?: { warnings?: {code: string; field: string; message: string}[] } };
export interface AnalysisInput {
  enabled?: boolean;
  verified_client_only?: boolean;
  environment?: string;
  version?: string | null;
  parse_error?: string | null;
  verified_modrinth_release?: {version_number: string | null} | null;
  diagnosis?: { compatible?: boolean; incompatible_reason?: string; dependencies?: ReportDependency[];
    metadata_assessment?: AssessmentFacts; dependency_relations?: DependencyRelations } | null;
  dependency_relations?: DependencyRelations;
}

const environmentLabels: Record<string, string> = {
  client: '仅客户端模组', client_only: '仅客户端模组', server: '仅服务端模组', server_only: '仅服务端模组',
  both: '客户端和服务端均可用', client_and_server: '客户端和服务端均可用', client_or_server: '客户端和服务端均可用',
  client_only_server_optional: '客户端为主', server_only_client_optional: '服务端为主',
};
export const environment = (mod: AnalysisInput) => environmentLabels[mod.environment || '']
  ?? (mod.verified_client_only || mod.diagnosis?.incompatible_reason?.split('；').includes('仅客户端模组') ? '仅客户端模组' : '未声明');
export const clientDisableFinding = '考虑禁用客户端模组';
export const servicePolicy = (mod: AnalysisInput) => {
  if (mod.diagnosis?.metadata_assessment?.required_by?.length) return '服务端依赖，建议保留';
  if (environment(mod) === '仅客户端模组') return mod.enabled ? clientDisableFinding : '仅客户端模组已停用';
  return null;
};
/** File hashes establish identity; display labels are not compatibility checks. */
export const installedVersion = (mod: AnalysisInput) =>
  mod.verified_modrinth_release?.version_number?.trim() || mod.version?.trim() || null;

export function analyzeMod(mod: AnalysisInput, groups: DuplicateGroup[] = []) {
  const findings = new Map<string, string>();
  const add = (label: string, identity = label) => findings.set(identity, label);
  const notes: string[] = [];
  const result = () => ({issues: [...findings.values()], notes, attention: findings.size > 0});
  for (const g of groups) add(`本地模组重复：${g.kind === 'sha512' ? '文件内容相同' : `顶层 ID ${g.key}`} · ${g.enabled_count}/${g.files.length} 份启用`);
  if (mod.parse_error) add('本地模组信息读取失败，请查看文件详情');
  if (servicePolicy(mod) === clientDisableFinding) add(clientDisableFinding);
  const d = mod.diagnosis;
  if (!d) { notes.push('未分析'); return result(); }
  const a = d.metadata_assessment;
  if (d.compatible === false || a?.compatible === false) {
    const reason = d.incompatible_reason || a?.incompatible_reason;
    if (!reason) add('服务端兼容性原因未知');
    else for (const part of reason.split('；')) if (part && part !== '仅客户端模组') add(part);
  }
  for (const warning of a?.platform?.warnings ?? []) {
    if (warning.code === 'jar_platform_disagreement' && warning.field === 'minecraft') add(`Minecraft ${warning.message}`);
  }
  const view = mod.dependency_relations ?? d.dependency_relations;
  const key = (id: string, kind?: string) => JSON.stringify([id, kind === 'required' ? 'depends' : kind === 'incompatible' ? 'breaks' : kind && ['optional','include','embedded','tool'].includes(kind) ? 'recommends' : kind]);
  const full = new Map((d.dependencies ?? []).map(dep => [key(dep.mod_id, dep.kind), dep]));
  const seen = new Set<string>();
  const describe = (id: string, status: string, kind?: string, target?: string | null, evidence?: RelationEvidence) => {
    // A prohibited target is not a prerequisite. Only a confirmed conflict is a finding.
    if ((kind === 'incompatible' || kind === 'breaks') && status !== 'conflict') return;
    const p = 'Modrinth';
    const suffix = target ? `：${target}` : '';
    let text: string;
    switch (status) {
      case 'missing': text = `未匹配到 ${p} 声明的依赖`; break;
      case 'disabled': if (kind && !['required','depends'].includes(kind)) return; text = `${p} 必需依赖已停用`; break;
      case 'version_mismatch': text = `本地依赖文件与 ${p} 指定的文件不一致`; break;
      case 'release_id_mismatch': text = `本地依赖与 ${p} 声明的发布版本不一致`; break;
      case 'conflict': text = `已启用 ${p} 声明的冲突模组`; break;
      case 'ambiguous_provider': text = `${p} 依赖匹配多个启用文件`; break;
      case 'mixed': text = '同组平台声明的检查结果不同，请查看详情'; break;
      case 'satisfied': case 'exact_match': case 'project_match': case 'no_problem': return;
      default: text = `${p} 依赖匹配证据不足`; break;
    }
    let versions = '';
    if (evidence && (status === 'release_id_mismatch' || status === 'version_mismatch')) {
      const requested = safeText(evidence.requested_version, evidence);
      const local = safeText(evidence.local_release_version, evidence) ?? safeText(evidence.target_version, evidence);
      const parts = [requested && `${kind === 'incompatible' ? '冲突声明' : '要求'} ${requested}`, local && `本地 ${local}`].filter(Boolean);
      if (parts.length) versions = `（${parts.join('，')}）`;
    }
    add(text + suffix + versions, JSON.stringify([id, kind, target, status]));
  };
  for (const row of view?.outgoing ?? []) {
    // Aggregate source/status can belong to different declarations. Attribute a
    // finding to individual platform evidence only; ignore descriptor entries.
    for (const ev of row.evidence?.length ? row.evidence : [row]) {
      if (ev.source !== 'modrinth' || !parsePlatformRef(ev.source, ev.dependency_id)) continue;
      const id = key(ev.dependency_id, row.kind);
      seen.add(id);
      const verdict = full.get(id);
      // The inventory-wide report can prove absence where the display graph
      // simply had no matched target. Never override a verified file comparison.
      const status = !row.target_file && verdict && ['unknown','missing','no_problem'].includes(verdict.status) ? verdict.status : ev.status;
      describe(ev.dependency_id, status, row.kind, row.target_file ?? safeText(ev.dependency_name, ev), ev);
    }
  }
  for (const dep of d.dependencies ?? []) {
    const source = dep.mod_id?.split(':', 1)[0];
    if (source !== 'modrinth' || !parsePlatformRef(source, dep.mod_id)) continue;
    if (seen.has(key(dep.mod_id, dep.kind)) && dep.status !== 'ambiguous_provider') continue;
    describe(dep.mod_id, dep.status, dep.kind, dep.provider_file);
  }
  const hasDeclarations = seen.size > 0 || (d.dependencies ?? []).some(dep => parsePlatformRef('modrinth', dep.mod_id));
  if (!view?.available) notes.push('Modrinth 依赖未评估，请重新运行模组信息分析。');
  else if (!mod.verified_modrinth_release && !hasDeclarations) {
    notes.push(NO_MODRINTH_INFO);
  } else if (view.outgoing_partial ?? view.partial) {
    notes.push(...(view.outgoing_issues?.length ? view.outgoing_issues : ['Modrinth 依赖声明未完整核对。']));
  }
  if (!findings.size && !notes.length) notes.push('无异常');
  return result();
}
