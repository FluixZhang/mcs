import { useState } from 'react';
import { WorkspaceDialog } from '../WorkspaceDialog';

export const NEOFORGE_VERSION_MISMATCH = 'neoforge_version_mismatch';

export function NeoForgeVersionRisk({ messages, ignored, disabled, onChange }: {
  messages: string[];
  ignored: boolean;
  disabled: boolean;
  onChange: (ignored: boolean) => void;
}) {
  const [confirming, setConfirming] = useState(false);
  const details = <ul className="list-disc pl-5">{messages.map(text => <li key={text}>{text}</li>)}</ul>;
  return (
    <div className="space-y-2 text-[#e8c3b5]">
      <p className="font-bold">NeoForge 加载器版本不匹配{ignored && '（本次已忽略）'}</p>
      {details}
      <button type="button" className="ui-btn mc-btn mc-btn-gray" disabled={disabled}
        onClick={() => ignored ? onChange(false) : setConfirming(true)}>
        {ignored ? '撤销忽略' : '忽略版本不匹配'}
      </button>
      {confirming && !disabled && (
        <WorkspaceDialog title="忽略 NeoForge 版本要求？" compact danger onClose={() => setConfirming(false)}
          footer={<div className="flex flex-wrap justify-end gap-2">
            <button type="button" className="ui-btn mc-btn mc-btn-gray" onClick={() => setConfirming(false)}>取消</button>
            <button type="button" className="ui-btn" onClick={() => { setConfirming(false); onChange(true); }}>确认忽略</button>
          </div>}>
          <div className="space-y-3 text-sm">
            {details}
            <p>当前 NeoForge 版本不符合模组声明的要求。继续安装可能导致模组无法加载、服务器启动失败或运行时崩溃。建议先更换兼容版本。</p>
            <p>仅对本次计划忽略上述版本要求；不会忽略其他冲突，也不会立即开始安装。</p>
          </div>
        </WorkspaceDialog>
      )}
    </div>
  );
}
