import React from 'react';

type Provided = { id: string; provider_mod_id: string; provider_version?: string | null; depth: number };
export type ArchiveFact = { file: string; provided?: Provided[] | null };
export type DuplicateGroup = { kind: 'sha512' | 'mod_id'; key: string; files: string[]; enabled_count: number };

export function indexDuplicateGroups(groups: DuplicateGroup[] = []) {
  const index = new Map<string, DuplicateGroup[]>();
  for (const group of groups) {
    for (const file of group.files) {
      const existing = index.get(file);
      if (existing) existing.push(group); else index.set(file, [group]);
    }
  }
  return index;
}

export const ArchiveIdentities: React.FC<{fact?: ArchiveFact}> = ({fact}) => {
  const entries = fact?.provided?.filter(p => p.depth > 0);
  if (!entries?.length) return null;
  return <details className="mt-4 border border-[#43543c] bg-[#1a2017] p-4 text-xs">
    <summary className="cursor-pointer font-bold text-[#c6d6bb]">内嵌组件与别名（{entries.length} 项）</summary>
    <p className="mt-2 text-[#9ca995]">这些 ID 由当前文件提供，不是单独安装的文件。</p>
    <ul className="mt-2 space-y-1">{entries.map(p => <li key={JSON.stringify([p.depth,p.id,p.provider_mod_id,p.provider_version])} className="break-all">
      {p.id === p.provider_mod_id ? '内嵌组件' : '提供的别名'}：<code>{p.id}</code>
      {p.id !== p.provider_mod_id && <> · 声明者：<code>{p.provider_mod_id}</code></>}{p.provider_version && <> · {p.provider_version}</>}
    </li>)}</ul>
  </details>;
};
