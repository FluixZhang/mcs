import { useMemo, useState } from 'react';
import { ChevronRight, Loader2 } from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import { UpgradeVersionChooser, type UpgradeMod } from './UpgradeVersionChooser';
import { isLive, pin, upgradePhases, type Upgrade, type UpgradeAction, type Issue } from './upgradeApi';

const actionButton = 'ui-btn ui-btn-sm';
const canChoose = (m: UpgradeMod & { is_bridge?: boolean }) => !m.is_bridge && !!m.hashes.sha512 && (!!m.mod_id || !!m.upgrade_projects?.length || m.platforms.some(p => ['modrinth', 'curseforge'].includes(p.provider) && !!p.project_id));

// Only concrete requirements/conflicts can be addressed by changing a related release.
// In particular, providers on an uncertainty can be fingerprint evidence, not dependencies.
const adjustmentReasons: Record<string, string> = {
  version_mismatch: '依赖版本不匹配', platform_version_mismatch: '已启用文件与指定发布 ID 不符',
  missing_required: '缺少必需依赖', platform_missing_required: '未匹配到必需的平台目标',
  incompatible: '命中不兼容声明', platform_incompatible: '命中平台不兼容声明',
};

const platformScope = (range: string) => range === '*' ? '仅指定项目，未限定版本' : `指定发布 ID：${range}`;

export function UpgradeWorkspace({ view, mods, mcVersion, loader, pending, writable, canRecover, error, hidden, onHide, onLog, submit }: {
  view: Upgrade; mods: UpgradeMod[]; mcVersion: string; loader: string; pending: boolean; writable: boolean; canRecover: boolean;
  error: string; hidden: boolean; onHide: () => void; onLog?: () => void; submit: (body: object, action: UpgradeAction) => Promise<boolean>;
}) {
  const { analysis, phase } = view;
  const accepted = (analysis?.required_acceptances || []).filter(id => view.accepted?.includes(id));
  const remaining = (analysis?.required_acceptances.length || 0) - accepted.length;
  const [picker, setPicker] = useState<{ file: string; revision: number } | null>(null);
  const picking = picker?.revision === view.revision && phase === 'review' ? mods.find(m => m.file === picker.file) : undefined;
  const [cancelling, setCancelling] = useState(false);
  const editable = phase === 'review' && writable && !pending;
  const decide = (id: string, yes: boolean) => submit({ accepted: yes ? [...new Set([...accepted, id])] : accepted.filter(i => i !== id) }, 'decisions');
  const linked = view.edits.filter(e => e.file !== view.file).map(e => ({ file: e.file, ...e.target }));
  const byFile = useMemo(() => new Map(mods.map(m => [m.file, m])), [mods]);
  const sourceByDestination = new Map(view.edits.map(e => [e.destination || e.file, e.file]));
  const sourceOf = (file: string) => sourceByDestination.get(file) ?? file;
  const nameOf = (file: string) => byFile.get(sourceOf(file))?.name || file;
  const edgeKey = (r: { file: string; dependency: string; range: string }) => JSON.stringify([sourceOf(r.file), r.dependency, r.range]);
  const blocked = new Set([...(analysis?.issues || []), ...(analysis?.baseline || [])].map(edgeKey));
  const satisfied = analysis?.relations.filter(r => sourceByDestination.has(r.file) && r.kind === 'required'
    && r.providers.length === 1 && r.providers[0].file !== r.file && !blocked.has(edgeKey(r))) || [];
  const choose = (file: string) => setPicker({ file, revision: view.revision });
  const cards = (issues: Issue[], acceptedGroup: boolean) => issues.map(issue => {
    const previous = issue.previous_providers || [];
    const reason = adjustmentReasons[issue.code];
    const sources = new Set([sourceOf(issue.file), ...issue.providers.map(p => sourceOf(p.file)), ...previous.map(p => p.file)]);
    const candidates = reason ? [...sources].map(f => byFile.get(f)).filter((m): m is UpgradeMod => !!m && m.file !== view.file && canChoose(m)) : [];
    const evidence = new Map<string, Set<string>>();
    for (const p of [...issue.providers, ...previous]) {
      const versions = evidence.get(p.file) || new Set<string>();
      versions.add(p.version || '未知');
      evidence.set(p.file, versions);
    }
    return <article key={issue.id} className="space-y-2 border border-[#48513d] bg-[#191f16] p-3">
      <strong className="block break-all text-sm">{reason ? `${nameOf(issue.file)}：${reason}（${issue.dependency}）` : issue.message}</strong>
      {reason && <p className="break-all text-[#b6cbaa]">{issue.code.startsWith('platform_') ? platformScope(issue.range) : `要求：${issue.range}`}</p>}
      {reason && [...evidence].map(([file, versions]) => {
        const planned = sourceByDestination.has(file) && issue.providers.some(p => p.file === file);
        const version = [...versions].join('、');
        const installed = planned ? byFile.get(sourceOf(file))?.version : version;
        return <p key={file} className="break-all text-[#a1b497]">{nameOf(file)} · 已装：{installed || '未知'}{planned && ` · 计划：${version}`}</p>;
      })}
      {!reason && evidence.size > 0 && <details><summary className="cursor-pointer">相关文件</summary>{[...evidence].map(([file, versions]) => <p key={file} className="mt-1 break-all">{file} · {[...versions].join('、')}</p>)}</details>}
      {phase === 'review' && <div className="flex flex-wrap gap-2">{candidates.map(m => <button key={m.file} className={actionButton} disabled={!editable} onClick={() => choose(m.file)}>调整 {m.name || m.file} 的版本</button>)}
        {analysis?.required_acceptances.includes(issue.id) && <button className={actionButton} disabled={!editable} onClick={() => void decide(issue.id, !acceptedGroup)}>{acceptedGroup ? '撤回接受' : '接受此风险'}</button>}
      </div>}
    </article>;
  });
  const title = byFile.get(view.file)?.name || view.file;
  const waiting = phase === 'preparing' || phase === 'executing';
  return <WorkspaceDialog title="模组升级" wide hidden={hidden} onClose={onHide} onMinimize={isLive(view) ? onHide : undefined} minimizeOnly={isLive(view)} footer={<>
    {onLog && <button className="ui-btn" onClick={onLog}>查看日志</button>}
    {phase === 'review' && <button className="ui-btn" disabled={pending} onClick={() => setCancelling(true)}>取消升级</button>}
    {phase === 'review' && <button className="ui-btn mc-btn-green" disabled={!editable || !analysis || remaining > 0} onClick={() => void submit({ accepted }, 'confirm')}>{remaining ? `还有 ${remaining} 项待决定` : '执行升级'}</button>}
    {phase === 'recovery_required' && <button className="ui-btn mc-btn-green" disabled={pending || !canRecover} onClick={() => void submit({}, 'recover')}>核对文件</button>}
    {!isLive(view) && <button className="ui-btn" onClick={onHide}>完成</button>}
  </>}>
    <div className="space-y-4 text-xs text-[#bdc7b7]">
      <header className="flex flex-wrap items-center justify-between gap-3"><div className="min-w-0"><h3 className="break-all text-base font-bold text-[#dbe7d4]">{title}</h3>{title !== view.file && <p className="mt-1 break-all">{view.file}</p>}</div>
        <span role="status" className="inline-flex items-center gap-2 text-[#e5c158]">{waiting && <Loader2 size={15} className="animate-spin" />}{upgradePhases[phase]}</span></header>
      {view.message && <p className="break-words text-[#d8bd92]">{view.message}</p>}
      {error && <p role="alert" className="text-[#edb49a]">{error}</p>}
      {analysis && <>
        <p>依赖核对仅比较平台发布声明与计划中的文件。</p>
        <section><h4 className="mb-2 font-bold">{phase === 'completed' ? '升级计划' : '计划变更'} · {analysis.changes.length}</h4>
          {analysis.changes.map(c => <div key={c.source ?? c.file} className="flex flex-wrap items-center justify-between gap-2 border-b border-[#394333] py-2"><div><strong className="break-all">{c.source && c.source !== c.file ? `${c.source} → ${c.file}` : c.file}</strong>{linked.some(e => e.file === c.source) && <small className="ml-2">联动</small>}{!c.enabled && <small className="ml-2">保持停用</small>}
            <div className="mt-1 flex items-center gap-2 font-mono-code">{c.old_version || '未知版本'}<ChevronRight size={12} />{c.version || '未知版本'}</div></div>
            {c.source === view.file && phase === 'review' && byFile.has(view.file) && <button className={actionButton} disabled={!editable} onClick={() => choose(view.file)}>改选主版本</button>}
            {linked.some(e => e.file === c.source) && editable && <button className={actionButton} onClick={() => void submit({ edits: linked.filter(e => e.file !== c.source) }, 'plan')}>撤回联动</button>}</div>)}
        </section>
        {!!analysis.issues.length && <>{[false, true].map(group => { const issues = analysis.issues.filter(i => accepted.includes(i.id) === group); return issues.length ? <section key={String(group)} className="space-y-2"><h4 className="font-bold">{group ? '已接受风险' : phase === 'review' ? '待你决定' : '依赖风险'} · {issues.length}</h4>{cards(issues, group)}</section> : null; })}</>}
        {!!satisfied.length && <details><summary className="cursor-pointer">已静态匹配的直接依赖 · {satisfied.length}</summary><ul className="mt-2 space-y-2">{satisfied.map((r, i) => <li key={i} className="break-all">{nameOf(r.file)} → {r.dependency} · {/^(modrinth|curseforge):/.test(r.dependency) ? platformScope(r.range) : `声明要求：${r.range}`}</li>)}</ul></details>}
        {!!analysis.cycles.length && <details><summary className="cursor-pointer">循环依赖 · {analysis.cycles.length}</summary>{analysis.cycles.map((c, i) => <p key={i} className="mt-2 break-all">{c.join(' ↔ ')}</p>)}</details>}
        {([['原有问题', analysis.baseline], ['已消除', analysis.resolved]] as const).map(([name, issues]) => issues.length > 0 && <details key={name}><summary className="cursor-pointer">{name} · {issues.length}</summary>{issues.map(i => <p key={i.id} className="mt-1 break-all">{i.message}</p>)}</details>)}
      </>}
      {!!view.changed_files.length && <section><h4 className="font-bold">已更改文件</h4>{view.changed_files.map(f => <p key={f} className="mt-1 break-all">{f}</p>)}</section>}
    </div>
    {picking && <UpgradeVersionChooser key={picking.file} instanceId={view.instance_id} mod={picking} mcVersion={mcVersion} loader={loader} disabled={!editable} mode={picking.file === view.file ? 'root' : 'linked'} error={error} onClose={() => setPicker(null)}
      onSelect={async release => { if (!editable) return; if (await submit({ edits: [...linked.filter(e => e.file !== picking.file), { file: picking.file, ...pin(release) }] }, 'plan')) setPicker(null); }} />}
    {cancelling && phase === 'review' && <WorkspaceDialog title="取消这次升级？" compact onClose={() => setCancelling(false)} footer={<><button className="ui-btn" onClick={() => setCancelling(false)}>返回</button><button className="ui-btn mc-btn-red" disabled={pending} onClick={async () => { if (await submit({}, 'cancel')) setCancelling(false); }}>确认取消</button></>}><p className="break-all text-sm">{view.file}</p>{error && <p role="alert">{error}</p>}</WorkspaceDialog>}
  </WorkspaceDialog>;
}
