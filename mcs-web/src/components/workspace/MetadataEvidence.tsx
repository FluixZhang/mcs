import { metadataSummary, sourceLabel, objects, object, text } from '../../utils/platform-metadata';

export function MetadataEvidence({ assessment: raw, graphs }: { assessment: unknown; graphs: unknown }) {
  const { assessment, platform, warnings } = metadataSummary(raw);
  if (!Object.keys(assessment).length) return null;
  const source = (field: string) => {
    const value = assessment[`${field}_source`];
    if (field === 'dependency' && value === 'jar_fallback') return '未提供平台依赖声明';
    if (value !== 'platform') return sourceLabel(value);
    return ({ modrinth: 'Modrinth', curseforge: 'CurseForge' } as Record<string, string>)[text(platform[`${field}_provider`])] || '平台资料';
  };
  const side = ({ both: '两端', client: '客户端', server: '服务端' } as Record<string, string>)[text(assessment.environment)];
  const notes = warnings.filter(w => ['side_label_disagreement', 'jar_platform_disagreement'].includes(w.code));
  const retained = objects(assessment.required_by);
  const relations: Record<string, string> = { required: '必需', optional: '可选', incompatible: '不兼容', embedded: '内置', tool: '工具', include: '包含' };
  const seen = new Set<string>();
  const edges = assessment.dependency_source === 'platform' ? objects(graphs).flatMap(graph => {
    const nodes = objects(graph.nodes);
    const title = (key: unknown) => {
      const wanted = object(key);
      return text(nodes.find(node => { const found = object(node.key); return found.provider === wanted.provider && found.kind === wanted.kind && found.id === wanted.id; })?.title);
    };
    return objects(graph.edges).flatMap(edge => {
      const from = title(edge.from); const to = title(edge.to); const relation = relations[text(edge.relation)];
      const key = `${from}:${to}:${relation}`;
      if (!from || !to || !relation || seen.has(key)) return [];
      seen.add(key); return [{ from, to, relation }];
    });
  }).slice(0, 80) : [];
  return <details className="my-4 border-t border-[#384231] pt-3 font-mono-code text-[11px] text-[#aebba5]" data-testid="metadata-evidence">
    <summary className="cursor-pointer">信息来源</summary>
    <dl className="mt-3 grid grid-cols-[90px_1fr] gap-x-3 gap-y-2">
      <dt>Minecraft</dt><dd>{source('minecraft')}</dd>
      <dt>Loader</dt><dd>{source('loader')}</dd>
      <dt>运行侧</dt><dd>{side ? `${side} · ` : ''}{source('side')}</dd>
      <dt>依赖</dt><dd>{source('dependency')}</dd>
    </dl>
    {notes.map((note, index) => <p key={index} className="mt-2">{note.message}</p>)}
    {retained.length > 0 && <p className="mt-2 break-all">服务端依赖：{retained.map(row => text(row.file)).filter(Boolean).join('、')}</p>}
    {edges.length > 0 && <details className="mt-3">
      <summary className="cursor-pointer">依赖关系（{edges.length}）</summary>
      <ul className="mt-2 max-h-56 space-y-1 overflow-auto mc-scrollbar">
        {edges.map((edge, index) => <li key={index}>{edge.from} → {edge.to} · {edge.relation}</li>)}
      </ul>
    </details>}
  </details>;
}
