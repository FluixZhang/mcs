import { useState } from 'react';
import { WorkspaceDialog } from '../workspace/WorkspaceDialog';
import { bridgeVersion, candidates, loaderName, type Target, type Artifact } from './bridgeValidation';

export function BridgeValidationDialog({ target, artifacts, busy, error, onClose, verify }: {
  target: Target; artifacts: Artifact[]; busy: boolean; error: string; onClose: () => void; verify: (id: string) => void;
}) {
  const choices = candidates(artifacts, target);
  const [selected, select] = useState(choices.find(c => c.rank > 0)?.artifact.artifact_id ?? '');
  return <WorkspaceDialog title="验证 Bridge 文件" onClose={onClose} footer={<>
    <button className="ui-btn" disabled={busy} onClick={onClose}>取消</button>
    <button className="ui-btn" disabled={busy || !choices.some(c => c.artifact.artifact_id === selected)} onClick={() => verify(selected)}>{busy ? '正在提交…' : '开始验证'}</button>
  </>}>
    <p>目标：MC {target.mc_version} / {loaderName(target.loader)} / {target.loader_version}</p>
    <p className="my-2 text-[#a4ad9f]">按制品清单推荐，推荐不代表已验证。完全通过能力检查的工件将记录为该目标的兼容版本。</p>
    <p className="mb-2">已有精确版本的环境会直接复用。首次验证时可自动准备目标 {loaderName(target.loader)} 构建及其依赖，创建独立的临时实例；不会安装到游戏实例里。</p>
    <p className="mb-3 text-[#a4ad9f]">验证环境按管理员授权自动设置 <code>eula=true</code>（<a href="https://aka.ms/MinecraftEULA" target="_blank" rel="noreferrer" className="underline">Minecraft EULA</a>），不修改游戏实例的设置。</p>
    <p className="mb-3 text-[#a4ad9f]">临时服只在本机以离线模式运行。支持目标协议时，一个无界面玩家会自动进服、发言并退出，验证在线信息和玩家事件；不需要真人或账号。请在运行明细查看每项的证据或未检查原因。</p>
    <fieldset disabled={busy}><legend>选择 Bridge 文件</legend>
      {!choices.length && <p className="mt-2">没有相同加载器类型的文件。未发布的测试 JAR 可导入独立的 bridge-validation/candidates 实验库。</p>}
      {choices.map(({ artifact, reason }) => <label className="flex gap-3 border-b border-[#343a30] py-3 items-start" key={artifact.artifact_id}>
        <input type="radio" name="artifact" checked={selected === artifact.artifact_id} onChange={() => select(artifact.artifact_id)} />
        <span className="min-w-0 break-all"><strong>{artifact.file}</strong>{artifact.source && ` · ${artifact.source === 'lab' ? '实验候选库' : '正式工件库'}`}<br/>{artifact.artifact_id}{bridgeVersion(artifact) && `（Bridge ${bridgeVersion(artifact)}）`}<br/>{reason}<br/>清单：MC {artifact.mc_versions.join('，')} / Loader {artifact.loader_versions.join('，') || '未声明'}</span>
      </label>)}
    </fieldset>
    {error && <p role="alert">{error}</p>}
  </WorkspaceDialog>;
}
