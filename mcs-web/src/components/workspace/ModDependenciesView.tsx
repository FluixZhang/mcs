import React, { useEffect, useMemo, useState } from 'react';
import { AlertTriangle, ChevronDown, ChevronLeft, ChevronRight, Package, ArrowRight, ArrowLeft, Filter, ExternalLink } from 'lucide-react';

export type RelationSource = 'file' | 'modrinth' | 'curseforge';

export type RelationKind =
  | 'required'
  | 'optional'
  | 'incompatible'
  | 'embedded'
  | 'tool'
  | 'include'
  | 'unknown';

export interface RelationEvidence {
  dependency_id: string;
  source: RelationSource;
  status: string;
  status_label: string;
  version_range?: string | null;
  target_version?: string | null;
  dependency_name?: string | null;
  dependency_url?: string | null;
}

export interface Relation {
  source_file: string;
  target_file: string | null;
  dependency_id: string;
  source: RelationSource;
  kind: RelationKind;
  status: string;
  status_label: string;
  version_range?: string | null;
  target_version?: string | null;
  dependency_name?: string | null;
  dependency_url?: string | null;
  evidence?: RelationEvidence[];
}

export interface DependencyRelations {
  available: boolean;
  partial: boolean;
  outgoing_total: number;
  incoming_total: number;
  outgoing: Relation[];
  incoming: Relation[];
  outgoing_partial?: boolean;
  incoming_partial?: boolean;
  outgoing_issues?: string[];
  incoming_issues?: string[];
}

export type Dependency = {
  mod_id: string;
  kind: string;
  status: string;
  status_label: string;
  version_range?: string;
  provider_file?: string;
  provider_version?: string | null;
};

export type Assessment = {
  auto_disable?: boolean;
  filter_deferred?: boolean;
  required_by?: { file: string }[];
  incompatible_reason?: string | null;
};

export type ModItem = {
  file: string;
  name?: string;
  mod_id?: string;
  version?: string;
  authors: string[];
  description?: string;
  enabled: boolean;
  size: number;
  icon_url?: string;
  environment?: string;
  is_bridge: boolean;
  toggleable: boolean;
  deletable: boolean;
  platforms: { provider: string; project_id: string; url?: string }[];
  hashes: { sha1: string; sha512: string };
  synced_ms?: number;
  parse_error?: string;
  archive_kind?: 'loader_library' | 'mod' | 'unknown';
  dependency_relations?: DependencyRelations;
  diagnosis?: {
    compatible?: boolean;
    incompatible_reason?: string;
    dependencies: Dependency[];
    metadata_assessment?: Assessment;
    dependency_relations?: DependencyRelations;
  } | null;
};

export interface ModDependenciesViewProps {
  mod: ModItem;
  allMods?: ModItem[];
  onSelectMod?: (file: string) => void;
  compact?: boolean;
}

const ModIconSmall: React.FC<{ iconUrl?: string }> = ({ iconUrl }) => {
  const src = iconUrl && /^\/api\/instances\/[A-Za-z0-9_-]+\/mod-assets\/[A-Za-z0-9._-]+$/.test(iconUrl) ? iconUrl : undefined;
  return (
    <span aria-hidden="true" className="relative flex h-8 w-8 shrink-0 items-center justify-center overflow-hidden border border-black bg-[#151813] text-[#718465]">
      <Package size={16} />
      {src && <img key={src} src={src} alt="" className="absolute inset-0 h-full w-full object-contain" onError={e => { e.currentTarget.style.display = 'none'; }} />}
    </span>
  );
};

const kindConfig: Record<RelationKind, { label: string; badgeClass: string }> = {
  required: { label: '必需依赖', badgeClass: 'border-[#446b33] bg-[#1e2e17] text-[#9bd983]' },
  optional: { label: '可选 / 建议', badgeClass: 'border-[#33566b] bg-[#162732] text-[#86c5e8]' },
  embedded: { label: '嵌入依赖', badgeClass: 'border-[#563b6d] bg-[#271933] text-[#cf9ef0]' },
  tool: { label: '工具', badgeClass: 'border-[#6b5833] bg-[#2e2617] text-[#e8c686]' },
  include: { label: '包含', badgeClass: 'border-[#35535c] bg-[#19262b] text-[#93d2df]' },
  incompatible: { label: '冲突 / 不兼容', badgeClass: 'border-[#6d3333] bg-[#2e1717] text-[#e88686]' },
  unknown: { label: '未确定类型', badgeClass: 'border-[#46543b] bg-[#12170f] text-[#8e9988]' },
};

const sourceConfig: Record<RelationSource, { label: string; title: string; badgeClass: string }> = {
  file: {
    label: '本地声明',
    title: 'JAR 内加载器元数据声明（本地 descriptor）',
    badgeClass: 'border-[#46543b] bg-[#171d14] text-[#a4b59b]',
  },
  modrinth: {
    label: 'Modrinth 精确',
    title: '基于文件 SHA 哈希匹配的 Modrinth 发布声明（平台关系，非加载器强制约束）',
    badgeClass: 'border-[#26533a] bg-[#112319] text-[#7ce0a4]',
  },
  curseforge: {
    label: 'CurseForge 精确',
    title: '基于文件 SHA 哈希匹配的 CurseForge 发布声明（平台关系，非加载器强制约束）',
    badgeClass: 'border-[#5c3726] bg-[#271811] text-[#f29979]',
  },
};

const statusClass = (status: string) => {
  switch (status) {
    case 'satisfied':
    case 'no_problem':
      return 'text-[#94c77c]';
    case 'mixed':
      return 'text-[#e5c158]';
    case 'disabled':
      return 'text-[#c3ba84]';
    case 'missing':
    case 'conflict':
      return 'text-[#e07a5f]';
    case 'ambiguous_provider':
    case 'version_mismatch':
      return 'text-[#e5c158]';
    case 'unknown':
    default:
      return 'text-[#9cae91]';
  }
};

const getRelationSources = (rel: Relation): RelationSource[] => {
  if (rel.evidence && rel.evidence.length > 0) {
    const set = new Set<RelationSource>();
    for (const ev of rel.evidence) {
      if (ev.source) set.add(ev.source);
    }
    if (set.size > 0) return Array.from(set);
  }
  return rel.source ? [rel.source] : ['file'];
};

const RUNTIME_MOD_IDS = new Set(['minecraft', 'java', 'fabricloader', 'forge', 'neoforge']);

/**
 * Strict validator for official upstream project URLs.
 * Enforces HTTPS only, standard port 443, no userinfo,
 * exact official host match for curseforge/modrinth,
 * and rejects CDN or direct artifact download addresses.
 */
export function isTrustedProjectUrl(source: string, rawUrl?: string | null): string | null {
  if (!rawUrl || typeof rawUrl !== 'string') return null;
  try {
    const parsed = new URL(rawUrl);
    // 1. MUST be HTTPS
    if (parsed.protocol !== 'https:') return null;
    // 2. MUST have NO userinfo
    if (parsed.username || parsed.password) return null;
    // 3. MUST be standard 443 port
    if (parsed.port !== '' && parsed.port !== '443') return null;
    // 4. MUST have NO query or fragment
    if (parsed.search !== '' || parsed.hash !== '') return null;

    const host = parsed.hostname.toLowerCase();
    const pathname = parsed.pathname;

    if (source === 'curseforge') {
      if (host !== 'curseforge.com' && host !== 'www.curseforge.com') return null;
      // Canonical CurseForge project route: /projects/<canonical_numeric_id> with optional trailing slash
      if (!/^\/projects\/[1-9]\d{0,15}\/?$/.test(pathname)) return null;
      return parsed.href;
    }

    if (source === 'modrinth') {
      if (host !== 'modrinth.com' && host !== 'www.modrinth.com') return null;
      // Canonical Modrinth project route: /mod/<canonical_id> with optional trailing slash
      if (!/^\/mod\/[A-Za-z0-9_-]{1,64}\/?$/.test(pathname)) return null;
      return parsed.href;
    }

    return null;
  } catch {
    return null;
  }
}

interface FormattedPlatformId {
  title: string;
  isPlatform: boolean;
}

export function formatFriendlyPlatformId(source: string, rawId: string): FormattedPlatformId | null {
  if (!rawId || typeof rawId !== 'string') return null;

  if (source === 'curseforge') {
    // Case 1: version-only reference -> "curseforge:version@<file_id>"
    const versionMatch = /^curseforge:version@([1-9]\d{0,15})$/.exec(rawId);
    if (versionMatch) {
      return {
        title: `CurseForge 文件 #${versionMatch[1]}`,
        isPlatform: true,
      };
    }

    // Case 2: project with version -> "curseforge:<project_id>@<file_id>"
    const projVerMatch = /^curseforge:([1-9]\d{0,15})@([1-9]\d{0,15})$/.exec(rawId);
    if (projVerMatch) {
      return {
        title: `CurseForge 项目 #${projVerMatch[1]}（文件 #${projVerMatch[2]}）`,
        isPlatform: true,
      };
    }

    // Case 3: project-only reference -> "curseforge:<project_id>"
    const projMatch = /^curseforge:([1-9]\d{0,15})$/.exec(rawId);
    if (projMatch) {
      return {
        title: `CurseForge 项目 #${projMatch[1]}`,
        isPlatform: true,
      };
    }

    return null;
  }

  if (source === 'modrinth') {
    // Case 1: version-only reference -> "modrinth:version@<version_id>"
    const versionMatch = /^modrinth:version@([A-Za-z0-9_-]{1,64})$/.exec(rawId);
    if (versionMatch) {
      return {
        title: `Modrinth 版本 ${versionMatch[1]}`,
        isPlatform: true,
      };
    }

    // Case 2: project with version -> "modrinth:<project_id>@<version_id>"
    const projVerMatch = /^modrinth:([A-Za-z0-9_-]{1,64})@([A-Za-z0-9_-]{1,64})$/.exec(rawId);
    if (projVerMatch) {
      return {
        title: `Modrinth 项目 ${projVerMatch[1]}（版本 ${projVerMatch[2]}）`,
        isPlatform: true,
      };
    }

    // Case 3: project-only reference -> "modrinth:<project_id>"
    const projMatch = /^modrinth:([A-Za-z0-9_-]{1,64})$/.exec(rawId);
    if (projMatch) {
      return {
        title: `Modrinth 项目 ${projMatch[1]}`,
        isPlatform: true,
      };
    }

    return null;
  }

  return null;
}


interface DependencyTitleInfo {
  title: string;
  hasTrustedName: boolean;
  isPlatformUnresolved: boolean;
}

function resolveDependencyTitle(
  rel: Relation,
  isOutgoing: boolean,
  linkedMod?: ModItem
): DependencyTitleInfo {
  // Reverse view (Incoming): row subject MUST strictly be the declaring source_file mod!
  if (!isOutgoing) {
    if (linkedMod?.name) {
      return { title: linkedMod.name, hasTrustedName: true, isPlatformUnresolved: false };
    }
    return { title: rel.source_file, hasTrustedName: false, isPlatformUnresolved: false };
  }

  // Outgoing view: row subject is the dependency target.
  // Priority 1: Linked local installed mod's name
  if (linkedMod?.name) {
    return { title: linkedMod.name, hasTrustedName: true, isPlatformUnresolved: false };
  }

  // Priority 2: Trusted dependency name supplied by backend
  if (rel.dependency_name && rel.dependency_name.trim().length > 0) {
    return { title: rel.dependency_name.trim(), hasTrustedName: true, isPlatformUnresolved: false };
  }

  // Priority 3: Local matched file (installed but without recognized name)
  if (rel.target_file) {
    return { title: rel.target_file, hasTrustedName: false, isPlatformUnresolved: false };
  }

  // Priority 4: Platform dependency without name -> Strict friendly platform ID + "暂无名称"
  const friendlyPlatform = formatFriendlyPlatformId(rel.source, rel.dependency_id);
  if (friendlyPlatform) {
    return {
      title: friendlyPlatform.title,
      hasTrustedName: false,
      isPlatformUnresolved: true,
    };
  }

  // Priority 5: Local descriptor ID (e.g. "jei", "cloth-config")
  return {
    title: rel.dependency_id,
    hasTrustedName: false,
    isPlatformUnresolved: false,
  };
}
const getModStatusBadge = (rel: Relation, isOutgoing: boolean, linkedMod?: ModItem) => {
  if (isOutgoing) {
    if (linkedMod) {
      return {
        label: linkedMod.enabled ? '已启用' : '已停用',
        badgeClass: linkedMod.enabled
          ? 'border-[#3f632f] bg-[#1a2b16] text-[#9bd983]'
          : 'border-[#4d5248] bg-[#1d1f1c] text-[#87917e]',
      };
    }
    if (!rel.target_file) {
      const isFileRuntime =
        rel.source === 'file' &&
        RUNTIME_MOD_IDS.has(rel.dependency_id.toLowerCase()) &&
        (rel.status === 'satisfied' || rel.status === 'no_problem');

      if (isFileRuntime) {
        return {
          label: '运行环境',
          badgeClass: 'border-[#33566b] bg-[#162732] text-[#86c5e8]',
        };
      }

      if (rel.status === 'ambiguous_provider') return { label: '多份已启用', badgeClass: 'border-[#5c5426] bg-[#272311] text-[#ebd29a]' };

      if (rel.status === 'missing') {
        return {
          label: '缺少依赖',
          badgeClass: 'border-[#6d3333] bg-[#271515] text-[#e08e8e]',
        };
      }

      if (rel.status === 'disabled') {
        return {
          label: '已停用',
          badgeClass: 'border-[#5c5426] bg-[#272311] text-[#ebd29a]',
        };
      }

      if (rel.status === 'unknown' || rel.status === 'mixed') {
        return {
          label: '待确认',
          badgeClass: 'border-[#5c5426] bg-[#272311] text-[#ebd29a]',
        };
      }

      return {
        label: '未匹配',
        badgeClass: 'border-[#4d5248] bg-[#1d1f1c] text-[#8e9988]',
      };
    }
    return {
      label: rel.status === 'disabled' ? '已停用' : '未在模组表',
      badgeClass: 'border-[#4d5248] bg-[#1d1f1c] text-[#8e9988]',
    };
  } else {
    // Reverse relation: source_file is the declaring mod. Only linkedMod.enabled is authoritative!
    if (linkedMod) {
      return {
        label: linkedMod.enabled ? '已启用' : '已停用',
        badgeClass: linkedMod.enabled
          ? 'border-[#3f632f] bg-[#1a2b16] text-[#9bd983]'
          : 'border-[#4d5248] bg-[#1d1f1c] text-[#87917e]',
      };
    }
    return {
      label: '状态未知',
      badgeClass: 'border-[#4d5248] bg-[#1d1f1c] text-[#8e9988]',
    };
  }
};

const isProblemStatus = (status: string) => {
  return ['missing', 'disabled', 'version_mismatch', 'conflict', 'ambiguous_provider', 'unknown', 'mixed'].includes(status);
};

export const ModDependenciesView: React.FC<ModDependenciesViewProps> = ({
  mod,
  allMods = [],
  onSelectMod,
  compact = false,
}) => {
  const [tab, setTab] = useState<'outgoing' | 'incoming'>('outgoing');
  const [filter, setFilter] = useState<'all' | 'required' | 'problems'>('all');
  const [page, setPage] = useState(0);
  const [expandedKeys, setExpandedKeys] = useState<Set<string>>(new Set());
  const [evidencePages, setEvidencePages] = useState<Record<string, number>>({});
  const pageSize = compact ? 6 : 8;
  const evidencePageSize = 8;

  const modsByFile = useMemo(() => {
    const map = new Map<string, ModItem>();
    for (const item of allMods) {
      map.set(item.file, item);
    }
    return map;
  }, [allMods]);

  useEffect(() => {
    setExpandedKeys(new Set());
    setEvidencePages({});
    setPage(0);
  }, [tab, mod.file]);

  // Strictly use dependency_relations from backend. Never fake incoming relations from legacy assessment!
  const relations: DependencyRelations | null = useMemo(() => {
    if (mod.dependency_relations) return mod.dependency_relations;
    if (mod.diagnosis?.dependency_relations) return mod.diagnosis.dependency_relations;
    return null;
  }, [mod]);

  const rawList = useMemo(() => {
    if (!relations || !relations.available) return [];
    return tab === 'outgoing' ? relations.outgoing : relations.incoming;
  }, [relations, tab]);

  const filteredList = useMemo(() => {
    return rawList.filter(item => {
      if (filter === 'required') {
        return item.kind === 'required';
      }
      if (filter === 'problems') {
        if (isProblemStatus(item.status)) return true;
        if (item.evidence && item.evidence.some(e => isProblemStatus(e.status))) return true;
        return false;
      }
      return true;
    });
  }, [rawList, filter]);

  const totalPages = Math.max(1, Math.ceil(filteredList.length / pageSize));
  const currentPage = Math.min(page, totalPages - 1);
  const visibleList = filteredList.slice(currentPage * pageSize, (currentPage + 1) * pageSize);

  const outgoingTotal = relations?.available ? (relations.outgoing_total ?? relations.outgoing.length) : 0;
  const incomingTotal = relations?.available ? (relations.incoming_total ?? relations.incoming.length) : 0;

  const isOutgoing = tab === 'outgoing';
  const currentPartial = isOutgoing
    ? (relations?.outgoing_partial ?? relations?.partial ?? false)
    : (relations?.incoming_partial ?? relations?.partial ?? false);
  const currentIssues = isOutgoing
    ? (relations?.outgoing_issues ?? [])
    : (relations?.incoming_issues ?? []);

  const toggleExpand = (key: string) => {
    setExpandedKeys(prev => {
      const next = new Set(prev);
      if (next.has(key)) {
        next.delete(key);
        setEvidencePages(ep => {
          const nextEp = { ...ep };
          delete nextEp[key];
          return nextEp;
        });
      } else {
        next.add(key);
      }
      return next;
    });
  };

  const setEvidencePage = (key: string, pageNumber: number) => {
    setEvidencePages(prev => ({
      ...prev,
      [key]: Math.max(0, pageNumber),
    }));
  };

  return (
    <div className="space-y-3">
      {/* Switcher using accessible aria-pressed buttons */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b-2 border-black pb-2">
        <div className="flex flex-wrap gap-2">
          <button
            type="button"
            aria-pressed={tab === 'outgoing'}
            onClick={() => { setTab('outgoing'); }}
            className={`mc-btn gap-2 !px-3 !py-1.5 !text-[11px] ${tab === 'outgoing' ? '!border-[#87cf69] !text-[#c8edb6]' : 'mc-btn-gray'}`}
          >
            <ArrowRight size={13} className="shrink-0" />
            依赖项 ({outgoingTotal} 条关系)
          </button>
          <button
            type="button"
            aria-pressed={tab === 'incoming'}
            onClick={() => { setTab('incoming'); }}
            className={`mc-btn gap-2 !px-3 !py-1.5 !text-[11px] ${tab === 'incoming' ? '!border-[#87cf69] !text-[#c8edb6]' : 'mc-btn-gray'}`}
          >
            <ArrowLeft size={13} className="shrink-0" />
            被依赖 / 反向关系 ({incomingTotal} 条关系)
          </button>
        </div>

        <div className="flex items-center gap-2">
          <Filter size={13} className="text-[#8e9988]" />
          <select
            value={filter}
            onChange={e => { setFilter(e.target.value as any); setPage(0); }}
            aria-label="筛选依赖"
            className="border-2 border-[#46543b] bg-[#12170f] px-2 py-1 text-[11px] text-[#b4c5aa]"
          >
            <option value="all">全部关系 ({rawList.length} 条)</option>
            <option value="required">仅必需依赖</option>
            <option value="problems">异常 / 待确认 / 分歧</option>
          </select>
        </div>
      </div>

      {/* Direction-specific partial warning and issues */}
      {relations?.available && currentPartial && (
        <div role="alert" className="flex items-start gap-2 border border-[#685333] bg-[#2b251a] p-2.5 text-xs text-[#ebd29a]">
          <AlertTriangle size={15} className="mt-0.5 shrink-0 text-[#f2bf79]" />
          <div className="min-w-0 flex-1 leading-5">
            <p className="font-medium text-[#f2c779]">
              {isOutgoing ? '正向依赖关系未完整收录' : '反向关系未完整收录'}
            </p>
            {currentIssues.length > 0 ? (
              <ul className="mt-1 list-disc pl-4 space-y-0.5 text-[11px] text-[#dec38c]">
                {currentIssues.map((issue, idx) => (
                  <li key={idx}>{issue}</li>
                ))}
              </ul>
            ) : (
              <p className="mt-0.5 text-[11px] text-[#dec38c]">
                受分析预算或平台信息同步限制，当前方向可能存在部分未收录边缘关系。
              </p>
            )}
          </div>
        </div>
      )}

      {/* Diagnostic retention note - explicitly max 16 items and not a full reverse dependency graph */}
      {mod.diagnosis?.metadata_assessment?.required_by && mod.diagnosis.metadata_assessment.required_by.length > 0 && (
        <div className="border border-[#3b4731] bg-[#151c12] p-2.5 text-xs text-[#a2ba94]">
          <span className="font-semibold text-[#c8e2b8]">诊断保留依据：</span>
          受客户端候选保留策略保护，被以下模组引用以防级联停用（历史保留记录，最多 16 条，非完整反向依赖图）：{mod.diagnosis.metadata_assessment.required_by.map(item => item.file).join('、')}
        </div>
      )}

      {/* List content */}
      {!relations || !relations.available ? (
        <div className="border border-dashed border-[#46543b] p-6 text-center text-xs text-[#86947b]">
          {tab === 'outgoing'
            ? mod.diagnosis
              ? '依赖关系投影暂不可用，请重新点击「检查模组」以生成双向关系。'
              : '尚无依赖检查结果，请先点击「检查模组」。'
            : '未生成反向关系数据；既有报告请重新点击「检查模组」以生成双向关系投影。'}
        </div>
      ) : filteredList.length === 0 ? (
        <div className="border border-dashed border-[#46543b] p-6 text-center text-xs text-[#86947b]">
          {tab === 'outgoing'
            ? filter === 'all'
              ? '本模组未声明或匹配到正向依赖关系。'
              : '无符合当前筛选条件的正向依赖关系。'
            : filter === 'all'
            ? '未发现引用本模组的反向关系。'
            : '无符合当前筛选条件的反向关系。'}
        </div>
      ) : (
        <div className="overflow-x-auto border-2 border-black">
          <table className="w-full min-w-[540px] text-left text-xs">
            <thead className="bg-[#1a1e18] text-[#8ea083]">
              <tr>
                <th className="p-2.5">{tab === 'outgoing' ? '依赖目标' : '关系声明发起方（来源模组）'}</th>
                <th className="p-2.5">关系类型</th>
                <th className="p-2.5">声明来源</th>
                <th className="p-2.5">检查状态</th>
              </tr>
            </thead>
            <tbody>
              {visibleList.map((rel, index) => {
                const fileRef = isOutgoing ? rel.target_file : rel.source_file;
                const linkedMod = fileRef ? modsByFile.get(fileRef) : undefined;
                const titleInfo = resolveDependencyTitle(rel, isOutgoing, linkedMod);
                const trustedUrl = isOutgoing ? isTrustedProjectUrl(rel.source, rel.dependency_url) : null;
                const kindMeta = kindConfig[rel.kind] || kindConfig.unknown;
                const statusBadge = getModStatusBadge(rel, isOutgoing, linkedMod);
                const sources = getRelationSources(rel);
                const rowKey = `${rel.source_file}:${rel.target_file ?? 'null'}:${rel.kind}:${rel.dependency_id}:${index}`;
                const isExpanded = expandedKeys.has(rowKey);
                const hasEvidence = Boolean(rel.evidence && rel.evidence.length > 0);

                const totalEvidence = rel.evidence?.length ?? 0;
                const totalEvidencePages = Math.max(1, Math.ceil(totalEvidence / evidencePageSize));
                const currentEvidencePage = Math.min(evidencePages[rowKey] ?? 0, totalEvidencePages - 1);
                const visibleEvidence = hasEvidence
                  ? rel.evidence!.slice(currentEvidencePage * evidencePageSize, (currentEvidencePage + 1) * evidencePageSize)
                  : [];

                return (
                  <React.Fragment key={rowKey}>
                    <tr className="border-t border-black hover:bg-[#1f261c]/80 text-[#9cae91]">
                      <td className="p-2.5">
                        <div className="flex items-start gap-2.5">
                          <ModIconSmall iconUrl={linkedMod?.icon_url} />
                          <div className="min-w-0 flex-1 leading-5">
                            <div className="flex flex-wrap items-center gap-2">
                              {linkedMod && onSelectMod ? (
                                <button
                                  type="button"
                                  onClick={() => onSelectMod(linkedMod.file)}
                                  className="break-words font-medium text-[#cad8c2] hover:text-[#87cf69] hover:underline text-left"
                                  title={`切换查看 ${titleInfo.title}`}
                                >
                                  {titleInfo.title}
                                </button>
                              ) : (
                                <span className="break-words font-medium text-[#cad8c2]">{titleInfo.title}</span>
                              )}
                              {titleInfo.isPlatformUnresolved && (
                                <span className="text-[11px] font-normal text-[#8e9988]">
                                  （暂无名称）
                                </span>
                              )}
                              {trustedUrl && (
                                <a
                                  href={trustedUrl}
                                  target="_blank"
                                  rel="noopener noreferrer"
                                  className="inline-flex items-center gap-1 text-[11px] text-[#87cf69] hover:underline"
                                  title="在新窗口打开官方项目页面（项目详情，非直接下载链接）"
                                >
                                  <ExternalLink size={11} />
                                  <span>官方项目页</span>
                                </a>
                              )}
                              <span className={`inline-block px-1.5 py-0.2 border text-[10px] ${statusBadge.badgeClass}`}>
                                {statusBadge.label}
                              </span>
                            </div>
                            <div className="mt-0.5 break-all font-mono-code text-[10px] text-[#7b8a72]">
                              {isOutgoing ? (
                                rel.target_file ? (
                                  <>
                                    文件：{rel.target_file}
                                    {rel.version_range ? ` · 要求：${rel.version_range}` : ''}
                                    {rel.target_version ? ` · 实际版本：${rel.target_version}` : linkedMod?.version ? ` · 实际版本：${linkedMod.version}` : ''}
                                  </>
                                ) : (
                                  <>
                                    标识：{rel.dependency_id}
                                    {rel.version_range ? ` · 要求：${rel.version_range}` : ''}
                                  </>
                                )
                              ) : (
                                <>
                                  来源文件：{rel.source_file}
                                  {linkedMod?.version ? ` · 版本：${linkedMod.version}` : ''}
                                  {rel.dependency_id ? ` · 引用目标：${rel.dependency_id}` : ''}
                                  {rel.version_range ? ` · 约束要求：${rel.version_range}` : ''}
                                </>
                              )}
                            </div>
                            {hasEvidence && (
                              <button
                                type="button"
                                onClick={() => toggleExpand(rowKey)}
                                aria-expanded={isExpanded}
                                className="mc-btn mc-btn-gray !px-2 !py-0.5 !text-[10px] inline-flex items-center gap-1 mt-1 text-[#b5c7ab]"
                              >
                                {isExpanded ? <ChevronDown size={11} /> : <ChevronRight size={11} />}
                                来源证据（{rel.evidence!.length} 条）
                                {rel.status === 'mixed' && <span className="text-[#e5c158]">（状态分歧）</span>}
                              </button>
                            )}
                          </div>
                        </div>
                      </td>
                      <td className="p-2.5 whitespace-nowrap">
                        <span className={`inline-block px-2 py-0.5 border text-[10px] ${kindMeta.badgeClass}`}>
                          {kindMeta.label}
                        </span>
                      </td>
                      <td className="p-2.5">
                        <div className="flex flex-wrap gap-1">
                          {sources.map(src => {
                            const meta = sourceConfig[src] || sourceConfig.file;
                            return (
                              <span
                                key={src}
                                className={`inline-block px-1.5 py-0.5 border text-[10px] cursor-help ${meta.badgeClass}`}
                                title={meta.title}
                              >
                                {meta.label}
                              </span>
                            );
                          })}
                        </div>
                      </td>
                      <td className="p-2.5 whitespace-nowrap">
                        <span className={`font-medium ${statusClass(rel.status)}`}>
                          {rel.status_label || rel.status}
                        </span>
                      </td>
                    </tr>
                    {isExpanded && hasEvidence && (
                      <tr className="border-t border-[#263121] bg-[#141812]/95">
                        <td colSpan={4} className="p-3">
                          <div className="rounded border border-[#35402e] bg-[#0f130e] p-2.5 space-y-2">
                            <div className="flex items-center justify-between text-[11px] text-[#8ea083] border-b border-[#263121] pb-1.5">
                              <span className="font-semibold text-[#c8d6bf]">
                                来源证据列表（共 {totalEvidence} 条{totalEvidencePages > 1 ? ` · 第 ${currentEvidencePage + 1}/${totalEvidencePages} 页` : ''}）
                              </span>
                              {rel.status === 'mixed' && (
                                <span className="text-[#e5c158] font-mono-code text-[10px]">
                                  ⚠️ 不同平台/来源声明的检查结果存在分歧，请核实版本
                                </span>
                              )}
                            </div>
                            <div className="space-y-1.5">
                              {visibleEvidence.map((ev, evIdx) => {
                                const globalIdx = currentEvidencePage * evidencePageSize + evIdx;
                                const evSrcMeta = sourceConfig[ev.source] || sourceConfig.file;
                                const evTrustedUrl = isTrustedProjectUrl(ev.source, ev.dependency_url);
                                return (
                                  <div
                                    key={`${ev.source}:${ev.dependency_id}:${globalIdx}`}
                                    className="flex flex-wrap items-center justify-between gap-2 border border-[#232b1f] bg-[#171d14] px-2.5 py-1.5 text-[11px]"
                                  >
                                    <div className="flex flex-wrap items-center gap-2">
                                      <span
                                        className={`inline-block px-1.5 py-0.2 border text-[10px] ${evSrcMeta.badgeClass}`}
                                        title={evSrcMeta.title}
                                      >
                                        {evSrcMeta.label}
                                      </span>
                                      {ev.dependency_name ? (
                                        <>
                                          <span className="font-medium text-[#cad8c2]">
                                            {ev.dependency_name}
                                          </span>
                                          <span className="font-mono-code text-[#7b8a72] text-[10px]">
                                            ({ev.dependency_id})
                                          </span>
                                        </>
                                      ) : (
                                        <span className="font-mono-code text-[#cad8c2] break-all">
                                          {ev.dependency_id}
                                        </span>
                                      )}
                                      {evTrustedUrl && (
                                        <a
                                          href={evTrustedUrl}
                                          target="_blank"
                                          rel="noopener noreferrer"
                                          className="inline-flex items-center gap-1 text-[10px] text-[#87cf69] hover:underline"
                                          title="在新窗口打开官方项目页面（项目详情，非直接下载链接）"
                                        >
                                          <ExternalLink size={10} />
                                          <span>官方项目页</span>
                                        </a>
                                      )}
                                      {ev.version_range && (
                                        <span className="font-mono-code text-[#8e9988]">
                                          约束：{ev.version_range}
                                        </span>
                                      )}
                                      {ev.target_version && (
                                        <span className="font-mono-code text-[#8e9988]">
                                          版本：{ev.target_version}
                                        </span>
                                      )}
                                    </div>
                                    <div className="whitespace-nowrap font-medium">
                                      <span className={statusClass(ev.status)}>
                                        {ev.status_label || ev.status}
                                      </span>
                                    </div>
                                  </div>
                                );
                              })}
                            </div>
                            {totalEvidencePages > 1 && (
                              <div className="flex items-center justify-between border-t border-[#263121] pt-1.5 text-[10px] text-[#8ea083]">
                                <span>
                                  显示第 {currentEvidencePage * evidencePageSize + 1} - {Math.min((currentEvidencePage + 1) * evidencePageSize, totalEvidence)} 条，共 {totalEvidence} 条证据
                                </span>
                                <div className="flex items-center gap-1.5">
                                  <button
                                    type="button"
                                    disabled={currentEvidencePage === 0}
                                    onClick={() => setEvidencePage(rowKey, currentEvidencePage - 1)}
                                    className="mc-btn mc-btn-gray !px-2 !py-0.5 !text-[10px] flex items-center gap-1"
                                  >
                                    <ChevronLeft size={11} />
                                    上一页
                                  </button>
                                  <span className="font-mono-code px-1">
                                    {currentEvidencePage + 1} / {totalEvidencePages}
                                  </span>
                                  <button
                                    type="button"
                                    disabled={currentEvidencePage >= totalEvidencePages - 1}
                                    onClick={() => setEvidencePage(rowKey, currentEvidencePage + 1)}
                                    className="mc-btn mc-btn-gray !px-2 !py-0.5 !text-[10px] flex items-center gap-1"
                                  >
                                    下一页
                                    <ChevronRight size={11} />
                                  </button>
                                </div>
                              </div>
                            )}
                          </div>
                        </td>
                      </tr>
                    )}
                  </React.Fragment>
                );
              })}
            </tbody>
          </table>
        </div>
      )}

      {/* Bounded pagination */}
      {totalPages > 1 && (
        <div className="flex items-center justify-between border-t border-[#263121] pt-2 text-xs text-[#8ea181]">
          <span>
            第 {currentPage * pageSize + 1} - {Math.min((currentPage + 1) * pageSize, filteredList.length)} 条 / 共 {filteredList.length} 条关系
            {rawList.length > filteredList.length && ` (总计 ${rawList.length} 条关系)`}
          </span>
          <div className="flex items-center gap-2">
            <button
              type="button"
              className="mc-btn mc-btn-gray !px-2.5 !py-1 !text-[10px] flex items-center gap-1"
              disabled={currentPage === 0}
              onClick={() => setPage(p => Math.max(0, p - 1))}
            >
              <ChevronLeft size={12} />
              上一页
            </button>
            <span className="font-mono-code text-[11px] px-1">
              {currentPage + 1} / {totalPages}
            </span>
            <button
              type="button"
              className="mc-btn mc-btn-gray !px-2.5 !py-1 !text-[10px] flex items-center gap-1"
              disabled={currentPage >= totalPages - 1}
              onClick={() => setPage(p => Math.min(totalPages - 1, p + 1))}
            >
              下一页
              <ChevronRight size={12} />
            </button>
          </div>
        </div>
      )}
    </div>
  );
};
