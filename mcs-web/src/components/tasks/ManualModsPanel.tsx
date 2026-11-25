import { useEffect, useState } from 'react';
import { AlertTriangle, CheckCircle2, ChevronDown, ChevronRight, ExternalLink, Globe, Loader2, RefreshCw, Upload } from 'lucide-react';

export interface ManualMod {
  project_id: number;
  file_id: number;
  name: string;
  filename: string;
  download_url: string;
  reason: string;
  sha1?: string | null;
  size: number;
  uploaded: boolean;
  modrinth_hint?: string | null;
}
interface ManualTask {
  id?: string;
  status?: string;
  manual_mods?: ManualMod[];
  modrinth_sync?: { running?: boolean; completed?: number; total?: number };
}
interface UploadResult {
  filename: string;
  accepted: boolean;
  message: string;
}

const officialDownload = (url: string) =>
  /^https:\/\/www\.curseforge\.com\/minecraft\/mc-mods\/[a-z0-9-]+\/download\/\d+$/.test(url);

function ModItem({ mod }: { mod: ManualMod }) {
  return (
    <article
      data-testid="manual-mod-row"
      data-file-id={mod.file_id}
      className={`border p-3 transition-colors ${mod.uploaded ? 'border-[#2d4924] bg-[#141b11]' : 'border-black bg-[#161914]'}`}
    >
      <div className="flex items-start justify-between gap-3">
        <div className="min-w-0 flex-1">
          <div className="font-bold text-xs break-words">{mod.name || mod.filename}</div>
          <div className="text-[10px] text-[#a4ad9f] mt-1 break-all">{mod.filename} · {(mod.size / 1048576).toFixed(2)} MB</div>
        </div>
        <span
          data-testid="manual-mod-status"
          className={`text-[10px] flex items-center gap-1 shrink-0 ${mod.uploaded ? 'text-[#8fdf76]' : 'text-[#e5c158]'}`}
        >
          {mod.uploaded && <CheckCircle2 size={12} />}
          {mod.uploaded ? '已处理 · 校验通过' : '待处理 · 需补齐'}
        </span>
      </div>

      <p className="mt-2 text-[10px] text-[#a4ad9f] leading-relaxed">{mod.reason}</p>

      {mod.modrinth_hint && (
        <div
          data-testid="manual-mod-hint"
          className={`mt-2 p-2 border text-[10px] leading-relaxed ${
            mod.uploaded
              ? 'border-[#2d4924] bg-[#172413] text-[#8fdf76]'
              : 'border-[#514322] bg-[#241f14] text-[#e5c158]'
          }`}
        >
          {mod.modrinth_hint}
        </div>
      )}

      <details className="text-[10px] text-[#778670] mt-1.5">
        <summary className="cursor-pointer hover:underline">指定文件与校验信息</summary>
        <div className="mt-1 break-all">
          CurseForge 项目 {mod.project_id} · 文件 {mod.file_id} · {mod.size.toLocaleString()} 字节
          <br />
          SHA-1：{mod.sha1 || '平台未提供，暂时无法校验上传'}
        </div>
      </details>

      {!mod.uploaded && (
        <div className="mt-2">
          {officialDownload(mod.download_url) ? (
            <a
              href={mod.download_url}
              target="_blank"
              rel="noopener noreferrer"
              className="text-[10px] text-[#8fdf76] hover:underline inline-flex items-center gap-1.5"
            >
              <ExternalLink size={12} />从 CurseForge 官方下载指定版本
            </a>
          ) : (
            <span className="text-[10px] text-[#e5c158]">
              下载链接尚未解析，请点击上方“刷新下载链接”。
            </span>
          )}
        </div>
      )}
    </article>
  );
}

export function ManualModsPanel({ task, onUpdate }: { task: ManualTask; onUpdate?: (snapshot: ManualTask) => void }) {
  const [current, setCurrent] = useState(task);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState('');
  const [confirmCancel, setConfirmCancel] = useState(false);
  const [results, setResults] = useState<UploadResult[]>([]);
  const [batchProgress, setBatchProgress] = useState('');
  const [completedOpen, setCompletedOpen] = useState(false);

  useEffect(() => { setCurrent(task); }, [task]);
  useEffect(() => {
    setError('');
    setBusy(null);
    setConfirmCancel(false);
    setResults([]);
    setCompletedOpen(false);
  }, [task.id]);

  const mods = current.manual_mods ?? [];
  if (current.status !== 'blocked' || !current.id || mods.length === 0) return null;

  const syncing = current.modrinth_sync?.running === true;
  const pendingMods = mods.filter(m => !m.uploaded);
  const completedMods = mods.filter(m => m.uploaded);
  const uploaded = completedMods.length;
  const baseUrl = `/api/installations/${encodeURIComponent(current.id)}`;
  const update = (snapshot: ManualTask) => { setCurrent(snapshot); onUpdate?.(snapshot); };

  const request = async (path: string, method = 'POST') => {
    setError('');
    try {
      const response = await fetch(`${baseUrl}${path ? `/${path}` : ''}`, {
        method, credentials: 'include', headers: { 'X-MCS-Request': '1' },
      });
      const result = await response.json().catch(() => null);
      if (!response.ok) throw new Error(result?.message || result?.error || `请求失败：HTTP ${response.status}`);
      update(result);
    } catch (err) {
      setError(err instanceof Error ? err.message : '请求失败，请重试');
    } finally {
      setBusy(null);
    }
  };

  const uploadFiles = async (files: File[]) => {
    setBusy('upload');
    setError('');
    setResults([]);
    const outcomes: UploadResult[] = [];
    try {
      for (let i = 0; i < files.length; i++) {
        const file = files[i];
        setBatchProgress(`${i + 1} / ${files.length} · ${file.name}`);
        try {
          const response = await fetch(`${baseUrl}/manual-mods`, {
            method: 'POST', credentials: 'include', body: file,
            headers: {
              'X-MCS-Request': '1',
              'Content-Type': 'application/octet-stream',
              'X-File-Name': encodeURIComponent(file.name),
            },
          });
          const result = await response.json().catch(() => null);
          if (!response.ok) throw new Error(result?.message || result?.error || `上传失败：HTTP ${response.status}`);
          if (!result?.task || !result?.upload) throw new Error('上传结果格式无效，请刷新任务状态');
          update(result.task);
          const accepted = ['accepted', 'already_uploaded'].includes(result.upload.status);
          outcomes.push({
            filename: file.name,
            accepted,
            message: result.upload.message || (accepted ? '校验通过' : '未匹配要求文件'),
          });
        } catch (err) {
          outcomes.push({ filename: file.name, accepted: false, message: err instanceof Error ? err.message : '上传失败，可重试' });
        }
        setResults([...outcomes]);
      }
    } finally {
      setBatchProgress('');
      setBusy(null);
    }
  };

  return (
    <section data-testid="manual-mods-panel" className="border-2 border-[#6e561c] bg-[#211c10] text-[#dfe7d6] font-mono-code">
      <header className="p-4 border-b border-[#514322] space-y-3">
        <div className="flex items-start gap-2.5">
          <AlertTriangle size={18} className="text-[#e5c158] shrink-0 mt-0.5" />
          <div className="min-w-0 flex-1">
            <h3 className="text-sm font-bold text-[#e5c158]">需要人工介入 · 补齐受限模组</h3>
            <p className="mt-1 text-[11px] leading-relaxed text-[#bdc5b7]">
              自动下载受限。可尝试从 Modrinth 同步，或下载后批量上传。
            </p>
          </div>
        </div>

        <div className="flex items-center justify-between gap-3 flex-wrap">
          <div className="text-xs text-[#e5c158]" data-testid="manual-mods-count">
            待处理项 {pendingMods.length} · 已处理项 {completedMods.length}（共 {mods.length} 项）
          </div>
          <div className="flex items-center gap-2 flex-wrap">
            <button
              type="button"
              disabled={syncing || busy !== null || pendingMods.length === 0}
              className="mc-btn mc-btn-green text-[10px] px-3 py-1.5 flex items-center gap-1.5 disabled:opacity-50"
              onClick={() => { setBusy('sync'); void request('manual-mods/sync-modrinth'); }}
            >
              {syncing || busy === 'sync' ? <Loader2 size={12} className="animate-spin" /> : <Globe size={12} />}
              {syncing ? `同步中 ${current.modrinth_sync?.completed ?? 0}/${current.modrinth_sync?.total ?? pendingMods.length}` : '从 Modrinth 同步'}
            </button>
            <button
              type="button"
              disabled={busy !== null}
              className="mc-btn mc-btn-gray text-[10px] px-3 py-1.5 flex items-center gap-1.5 disabled:opacity-50"
              onClick={() => { setBusy('refresh'); void request('manual-mods/refresh'); }}
            >
              <RefreshCw size={12} className={busy === 'refresh' ? 'animate-spin' : ''} />
              刷新下载链接
            </button>
            <label
              className={`mc-btn mc-btn-green text-[10px] px-3 py-1.5 inline-flex items-center gap-1.5 cursor-pointer focus-within:outline focus-within:outline-[#8fdf76] ${busy ? 'opacity-50 pointer-events-none' : ''}`}
            >
              {busy === 'upload' ? <Loader2 size={12} className="animate-spin" /> : <Upload size={12} />}
              {busy === 'upload' ? '上传并自动匹配中…' : '上传模组（可多选）'}
              <input
                type="file"
                multiple
                accept=".jar"
                aria-label="批量上传模组"
                data-testid="manual-mods-upload"
                disabled={busy !== null}
                className="sr-only"
                onChange={event => {
                  const files = Array.from(event.target.files ?? []);
                  event.target.value = '';
                  if (files.length) void uploadFiles(files);
                }}
              />
            </label>
          </div>
        </div>
        {batchProgress && <p className="text-[10px] text-[#a4ad9f] break-all" aria-live="polite">{batchProgress}</p>}
      </header>

      <div className="p-3 space-y-3">
        {/* 待处理项：默认展开 */}
        <section aria-labelledby="manual-pending-heading" className="space-y-2">
          <div id="manual-pending-heading" className="flex items-center justify-between text-xs text-[#e5c158] font-bold px-1">
            <span>待处理项 ({pendingMods.length})</span>
            {pendingMods.length === 0 && <span className="text-[10px] text-[#8fdf76] font-normal">已全部补齐</span>}
          </div>
          {pendingMods.length === 0 ? (
            <div className="border border-dashed border-[#35532b] bg-[#141b11] p-3 text-center text-xs text-[#8fdf76]">
              所有必需模组均已校验通过，无需手动下载。点击下方“全部已补齐，继续安装”即可。
            </div>
          ) : (
            pendingMods.map(mod => <ModItem key={mod.file_id} mod={mod} />)
          )}
        </section>

        {/* 已处理项：默认折叠 */}
        {completedMods.length > 0 && (
          <section className="border border-[#2d3a27] bg-[#141812]">
            <button
              type="button"
              data-testid="manual-completed-toggle"
              aria-expanded={completedOpen}
              className="w-full p-2.5 flex items-center justify-between text-xs text-[#8fdf76] font-bold hover:bg-[#1a2117] transition-colors"
              onClick={() => setCompletedOpen(open => !open)}
            >
              <span className="flex items-center gap-1.5">
                {completedOpen ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                已处理项 ({completedMods.length}) · 已通过 SHA-1 校验
              </span>
              <span className="text-[10px] font-normal text-[#8e9988]">
                {completedOpen ? '点击收起' : '点击查看已完成条目'}
              </span>
            </button>
            {completedOpen && (
              <div data-testid="manual-completed-list" className="p-2.5 pt-0 space-y-2 border-t border-[#232e1e]">
                {completedMods.map(mod => <ModItem key={mod.file_id} mod={mod} />)}
              </div>
            )}
          </section>
        )}
      </div>

      {results.length > 0 && (
        <div data-testid="manual-upload-results" className="mx-3 mb-3 p-3 border border-[#3b4238] bg-[#151813] text-[10px] space-y-1.5" aria-live="polite">
          <div className="text-xs text-[#cdd6c6]">
            本次上传：{results.filter(r => r.accepted).length} 个校验通过，{results.filter(r => !r.accepted).length} 个未接纳
          </div>
          {results.map((result, i) => (
            <div key={i} className={result.accepted ? 'text-[#8fdf76]' : 'text-[#ffb0b0]'}>
              <span className="break-all">{result.filename}</span> · {result.message}
            </div>
          ))}
        </div>
      )}

      {error && <div role="alert" className="mx-3 mb-3 border border-[#6b2b2b] bg-[#291818] p-2.5 text-xs text-[#ffb0b0]">{error}</div>}

      <footer className="border-t border-[#514322] p-3 flex flex-wrap justify-end gap-2 items-center">
        <div className="mr-auto text-[10px] text-[#a4ad9f]">
          {uploaded === mods.length ? '全部文件已通过校验，可以继续安装。' : '待处理项未清空前不可继续安装；已通过的文件会自动保存。'}
        </div>
        <div className="flex flex-wrap justify-end gap-2">
          <button
            type="button"
            className="mc-btn mc-btn-gray text-[10px] px-3 py-1.5 disabled:opacity-50"
            disabled={busy !== null}
            onClick={() => {
              if (!confirmCancel) { setConfirmCancel(true); return; }
              setBusy('cancel');
              void request('', 'DELETE');
            }}
          >
            {confirmCancel ? '确认取消并清理上传文件' : '取消此安装'}
          </button>
          <button
            type="button"
            data-testid="manual-mods-resume"
            disabled={uploaded !== mods.length || busy !== null || syncing}
            className="mc-btn mc-btn-green text-[10px] px-3 py-1.5 disabled:opacity-50 flex items-center gap-1.5"
            onClick={() => { setBusy('resume'); void request('resume'); }}
          >
            {busy === 'resume' && <Loader2 size={12} className="animate-spin" />}全部已补齐，继续安装
          </button>
        </div>
      </footer>
    </section>
  );
}
