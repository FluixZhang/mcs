import React, { useEffect, useId, useState } from 'react';
import { Box, Pencil, Upload } from 'lucide-react';
import { WorkspaceDialog } from './WorkspaceDialog';
import type { InstanceSelectItem } from './instanceTypes';

const imageTypes = ['image/png', 'image/jpeg', 'image/webp'];

async function saveField(path: string, method: string, contentType: string, body: BodyInit) {
  const response = await fetch(path, {
    method, credentials: 'include', headers: { 'Content-Type': contentType, 'X-MCS-Request': '1' }, body,
  });
  if (response.status !== 204) {
    const error = await response.json().catch(() => null);
    throw new Error(error?.message || `请求失败（HTTP ${response.status}）`);
  }
}

type Props = {
  instance: Pick<InstanceSelectItem, 'id' | 'name'>;
  currentIcon?: string | null;
  onSaved: (iconChanged: boolean) => void;
};

function BasicInfoDialog({ instance, currentIcon, onSaved, onClose }: Props & { onClose: () => void }) {
  // Polling may replace the parent instance while the user is typing. Keep the
  // draft and its baseline scoped to this opening of this instance's dialog.
  const formId = useId();
  const [savedName, setSavedName] = useState(instance.name);
  const [name, setName] = useState(instance.name);
  const [file, setFile] = useState<File | null>(null);
  const [preview, setPreview] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    if (!file) { setPreview(''); return; }
    const url = URL.createObjectURL(file);
    setPreview(url);
    return () => URL.revokeObjectURL(url);
  }, [file]);

  const changedName = name !== savedName;
  const validName = !!name.trim() && new TextEncoder().encode(name).length <= 256 && !/\p{Cc}/u.test(name);
  const canSave = !busy && validName && (changedName || !!file);

  async function save(event: React.FormEvent) {
    event.preventDefault();
    if (!canSave) return;
    setBusy(true);
    setError('');
    const path = `/api/instances/${encodeURIComponent(instance.id)}`;
    let renamed = false;
    try {
      if (changedName) {
        await saveField(path, 'PATCH', 'application/json', JSON.stringify({ name }));
        setSavedName(name);
        renamed = true;
      }
      if (file) await saveField(`${path}/icon`, 'PUT', file.type, file);
      onSaved(!!file);
      onClose();
    } catch (e) {
      if (renamed) onSaved(false);
      const detail = e instanceof Error ? e.message : '请求失败';
      setError(`${renamed ? '名称已保存，但图标保存失败' : '保存失败'}：${detail}`);
    } finally {
      setBusy(false);
    }
  }

  return <WorkspaceDialog title="编辑实例基本信息" compact onClose={() => { if (!busy) onClose(); }} footer={<>
    <button type="button" className="mc-btn mc-btn-gray" disabled={busy} onClick={onClose}>取消</button>
    <button type="submit" form={formId} className="mc-btn mc-btn-green disabled:opacity-50" disabled={!canSave}>{busy ? '保存中…' : '保存'}</button>
  </>}>
    <form id={formId} onSubmit={save} className="space-y-5">
      <div className="flex items-center gap-4 border border-[#454d3e] bg-[#1b2018] p-3 sm:p-4">
        <div className="grid size-16 shrink-0 place-items-center overflow-hidden border-2 border-[#526446] bg-[#293425] text-[#a9c59b] sm:size-20">
          {preview || currentIcon
            ? <img alt="实例图标预览" className="size-full object-contain" src={preview || currentIcon || undefined} />
            : <Box aria-hidden="true" size={30} strokeWidth={1.5} />}
        </div>
        <div className="min-w-0 space-y-1.5">
          <p className="text-sm font-semibold text-[#e8ece1]">实例图标</p>
          <label className={`relative inline-flex items-center gap-1.5 px-2 py-1 text-xs text-[#c1e5a8] border border-[#516747] hover:bg-[#303e29] focus-within:outline-2 focus-within:outline-[#9bd27b] ${busy ? 'opacity-50' : 'cursor-pointer'}`}>
            <Upload size={13} aria-hidden="true" />更换图标
            <input type="file" aria-label="更换实例图标" aria-describedby={`${formId}-formats`} className="sr-only" accept={imageTypes.join(',')} disabled={busy}
              onChange={event => {
                const next = event.target.files?.[0] ?? null;
                if (next && (!imageTypes.includes(next.type) || !next.size || next.size > 512 * 1024)) {
                  setFile(null); event.target.value = ''; setError('请选择非空 PNG、JPEG 或 WebP 图片，最大 512 KiB。');
                } else { setFile(next); setError(''); }
              }} />
          </label>
          <p id={`${formId}-formats`} className="text-xs leading-relaxed text-[#a4ad9f]">PNG、JPEG 或 WebP · 最大 512 KiB</p>
        </div>
      </div>
      <div className="space-y-2">
        <label htmlFor={`${formId}-name`} className="block text-sm font-semibold text-[#e8ece1]">显示名称</label>
        <input id={`${formId}-name`} className="mc-input block w-full" value={name} autoFocus disabled={busy}
          aria-invalid={!validName} aria-describedby={`${formId}-name-hint`} onChange={e => { setName(e.target.value); setError(''); }} />
        <p id={`${formId}-name-hint`} className={`text-xs ${validName ? 'text-[#a4ad9f]' : 'text-[#ffb0b0]'}`}>
          {validName ? '仅更改面板中的名称，不影响实例 ID 或存档。' : '名称不能为空、包含控制字符或超过 256 字节。'}
        </p>
      </div>
      {error && <p role="alert" className="border-l-2 border-[#df8585] bg-[#332421] px-3 py-2 text-xs text-[#ffb0b0]">{error}</p>}
    </form>
  </WorkspaceDialog>;
}

export function InstanceBasicInfoEdit(props: Props) {
  const [open, setOpen] = useState(false);
  return <>
    <button type="button" title="编辑实例基本信息" aria-label="编辑实例基本信息" aria-haspopup="dialog"
      className="mc-btn mc-btn-gray text-[10px] py-1.5 px-3 flex items-center" onClick={() => setOpen(true)}>
      <Pencil aria-hidden="true" size={12} />
    </button>
    {open && <BasicInfoDialog {...props} onClose={() => setOpen(false)} />}
  </>;
}
