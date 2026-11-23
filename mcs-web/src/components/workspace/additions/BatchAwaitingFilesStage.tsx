import React, { useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import {
  AlertTriangle,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  ExternalLink,
  Globe,
  Loader2,
  Upload,
} from 'lucide-react';
import {
  type BatchView,
  type RequestView,
  filterModrinthEligibleFileIds,
  getBatchModrinthSyncDisabledReason,
  getModrinthSyncLoadingLabel,
  getSingleModrinthSyncDisabledReason,
  isTrustedOfficialUrl,
} from './batchTypes';

interface BatchAwaitingFilesStageProps {
  batch: BatchView;
  onUploadFile: (file: File) => Promise<{ success: boolean; request: RequestView | null; error?: string }>;
  onSyncModrinth: (fileIds: string[]) => void;
  onRetryFiles: (fileIds: string[]) => void;
  onCancel: () => void;
  footerTarget: HTMLElement | null;
  isCancelling: boolean;
  inFlightAction: string | null;
  unknownPostLocked?: boolean;
}

export const BatchAwaitingFilesStage: React.FC<BatchAwaitingFilesStageProps> = ({
  batch,
  onUploadFile,
  onSyncModrinth,
  onRetryFiles,
  onCancel,
  footerTarget,
  isCancelling,
  inFlightAction,
  unknownPostLocked = false,
}) => {
  const pendingFiles = useMemo(
    () => batch.files.filter(f => f.state === 'awaiting_file' || f.state === 'invalid' || f.state === 'pending'),
    [batch.files]
  );
  const verifiedFiles = useMemo(
    () => batch.files.filter(f => f.state === 'verified'),
    [batch.files]
  );

  const [completedOpen, setCompletedOpen] = useState(false);
  const [uploadProgressText, setUploadProgressText] = useState('');
  const [uploadResults, setUploadResults] = useState<Array<{ filename: string; success: boolean; message: string }>>([]);
  const [batchUploading, setBatchUploading] = useState(false);

  const fileInputRef = useRef<HTMLInputElement>(null);
  const mountedRef = useRef(true);
  const cancelRequestedLocalRef = useRef(false);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  // Sequential multi-file upload queue: waits for each receipt and updated batch revision before next
  const handleFilesSelected = async (files: File[]) => {
    if (batchUploading || files.length === 0 || !batch.capabilities.can_upload || unknownPostLocked) return;
    cancelRequestedLocalRef.current = false;
    setBatchUploading(true);
    setUploadResults([]);
    const outcomes: Array<{ filename: string; success: boolean; message: string }> = [];

    try {
      for (let i = 0; i < files.length; i++) {
        if (!mountedRef.current || cancelRequestedLocalRef.current) break;
        const file = files[i];
        setUploadProgressText(`正在上传与校验（${i + 1} / ${files.length}）：${file.name}`);
        const outcome = await onUploadFile(file);

        if (!mountedRef.current || cancelRequestedLocalRef.current) break;

        if (outcome.success && outcome.request?.status === 'succeeded') {
          outcomes.push({
            filename: file.name,
            success: true,
            message: outcome.request.message || '校验通过',
          });
          setUploadResults([...outcomes]);
        } else {
          // Failure or error: record failure and IMMEDIATELY STOP THE QUEUE!
          outcomes.push({
            filename: file.name,
            success: false,
            message: outcome.error || outcome.request?.message || '文件与所需版本不符',
          });
          setUploadResults([...outcomes]);
          break;
        }
      }
    } finally {
      if (mountedRef.current) {
        setUploadProgressText('');
        setBatchUploading(false);
      }
    }
  };

  const eligibleModrinthFileIds = useMemo(
    () => filterModrinthEligibleFileIds(pendingFiles),
    [pendingFiles]
  );

  const batchSyncDisabledReason = useMemo(
    () =>
      getBatchModrinthSyncDisabledReason({
        capabilities: batch.capabilities,
        eligibleFileIds: eligibleModrinthFileIds,
        inFlightAction,
        batchUploading,
        unknownPostLocked,
      }),
    [batch.capabilities, eligibleModrinthFileIds, inFlightAction, batchUploading, unknownPostLocked]
  );
  const canBatchSync = !batchSyncDisabledReason;

  return (
    <div className="space-y-4 text-xs">
      <div className="space-y-2">
        <p className="text-xs leading-5 text-[#bdc7b7]">
          {eligibleModrinthFileIds.length > 0 && '可从 Modrinth 获取相同文件。'}
          {batch.capabilities.can_upload && '手动上传时，请从官方页面下载对应版本。'}
        </p>
        <div className="flex flex-wrap items-center gap-2">
            {eligibleModrinthFileIds.length > 1 && <button
              type="button"
              disabled={!canBatchSync}
              title={batchSyncDisabledReason || `从 Modrinth 获取 ${eligibleModrinthFileIds.length} 个文件（每次最多 32 个）`}
              onClick={() => {
                if (canBatchSync && eligibleModrinthFileIds.length > 0) {
                  onSyncModrinth(eligibleModrinthFileIds);
                }
              }}
              className="mc-btn mc-btn-green !px-2.5 !py-1 text-[11px] font-bold flex items-center gap-1.5 disabled:opacity-50 disabled:cursor-not-allowed"
            >
              {inFlightAction === 'sync_modrinth' ? (
                <Loader2 size={12} className="animate-spin" />
              ) : (
                <Globe size={12} />
              )}
              <span>{getModrinthSyncLoadingLabel(inFlightAction, false)}</span>
            </button>}
            <label
              className={`mc-btn mc-btn-green !px-2.5 !py-1 text-[11px] font-bold inline-flex items-center gap-1.5 cursor-pointer focus-within:outline ${
                !batch.capabilities.can_upload || batchUploading || inFlightAction !== null || unknownPostLocked ? 'opacity-50 pointer-events-none' : ''
              }`}
            >
              <Upload size={12} />
              <span>选择本地文件（可多选）</span>
              <input
                ref={fileInputRef}
                type="file"
                multiple
                accept=".jar"
                className="sr-only"
                disabled={!batch.capabilities.can_upload || batchUploading || inFlightAction !== null || unknownPostLocked}
                onChange={e => {
                  const files = Array.from(e.target.files ?? []);
                  e.target.value = '';
                  if (files.length > 0) void handleFilesSelected(files);
                }}
              />
            </label>
        </div>
        {inFlightAction === 'sync_modrinth' && (
          <div className="pt-1 text-[10px] text-[#87cf69] font-mono-code flex items-center gap-1.5">
            <Loader2 size={11} className="animate-spin" />
            <span>正在从 Modrinth 获取文件…</span>
          </div>
        )}
        {uploadProgressText && (
          <div className="pt-1 text-[10px] text-[#87cf69] font-mono-code flex items-center gap-1.5">
            <Loader2 size={11} className="animate-spin" />
            <span>{uploadProgressText}</span>
          </div>
        )}
      </div>

      {/* Upload Outcomes / Feedback */}
      {uploadResults.length > 0 && (
        <div className="border border-[#35402e] bg-[#141812] p-2.5 text-[11px] space-y-1">
          <div className="font-bold text-[#cad8c2] pb-1 border-b border-[#263121]">
            上传结果
          </div>
          {uploadResults.map((r, i) => (
            <div
              key={i}
              className={`flex items-center gap-1.5 ${r.success ? 'text-[#87cf69]' : 'text-[#e07a5f]'}`}
            >
              {r.success ? <CheckCircle2 size={12} /> : <AlertTriangle size={12} />}
              <span className="font-mono-code">{r.filename}</span>
              <span className="text-[#8e9988]">· {r.message}</span>
            </div>
          ))}
        </div>
      )}

      {/* Pending Items List */}
      <div className="space-y-2.5">
        <div className="flex items-center justify-between text-xs font-bold text-[#e5c158] border-b border-[#2b3b23] pb-1.5">
          <span>待补齐文件 ({pendingFiles.length} 项)</span>
          <span className="text-[10px] text-[#8e9988] font-normal">
            上传后自动校验
          </span>
        </div>
        {pendingFiles.length === 0 ? (
          <div className="border border-dashed border-[#35532b] bg-[#141b11] p-3 text-center text-xs text-[#87cf69]">
            所有文件均已就绪。
          </div>
        ) : (
          <div className="space-y-2">
            {pendingFiles.map(file => {
              const trustedProjectUrl = isTrustedOfficialUrl(file.identity.provider, file.official_project_url);
              const trustedFileUrl = isTrustedOfficialUrl(file.identity.provider, file.official_file_url);
              const officialUrl = trustedFileUrl || trustedProjectUrl;
              const isDistributionRestricted = file.reason_code === 'distribution_restricted';

              return (
                <div
                  key={file.file_id}
                  className="border border-[#4d3a24] bg-[#181510] p-3 space-y-2"
                >
                  <div className="flex items-start justify-between gap-2">
                    <div className="min-w-0 flex-1">
                      <div className="font-mono-code font-bold text-xs text-[#cad8c2] break-all">
                        {file.filename}
                      </div>
                      {file.expected_size != null && <p className="text-[11px] text-[#8e9988]">{(file.expected_size / 1048576).toFixed(2)} MiB</p>}
                      {(file.expected_hashes.sha1 || file.expected_hashes.sha512) && (
                        <details className="text-[11px] text-[#8e9988]">
                          <summary className="cursor-pointer">查看校验值</summary>
                          <p className="break-all font-mono-code">{file.expected_hashes.sha1 ? `SHA-1: ${file.expected_hashes.sha1}` : `SHA-512: ${file.expected_hashes.sha512}`}</p>
                        </details>
                      )}
                    </div>
                    <span className="border border-[#7a4833] bg-[#291b16] px-2 py-0.5 text-[10px] text-[#e5aa95] shrink-0 font-medium">
                      {isDistributionRestricted ? '限制自动分发' : file.reason_code === 'download_unavailable' ? '无直接下载地址' : file.reason_code === 'hash_mismatch' ? '哈希校验不符' : file.reason_code === 'unsafe_origin' ? '非官方来源' : file.reason_code === 'artifact_invalid' ? '文件无效' : '待补齐'}
                    </span>
                  </div>

                  {file.message && <p className="text-[11px] leading-relaxed text-[#bdc5b7]">{file.message}</p>}

                  <div className="flex flex-wrap items-center justify-between gap-2 pt-1 border-t border-[#3b2d1c]">
                    <div className="flex flex-wrap items-center gap-2">
                      {file.allowed_methods.includes('official_download') && batch.capabilities.can_retry && (
                        <button type="button" className="mc-btn mc-btn-gray !px-2.5 !py-1 text-[11px]"
                          disabled={batchUploading || inFlightAction !== null || unknownPostLocked}
                          onClick={() => onRetryFiles([file.file_id])}>重试下载</button>
                      )}
                      {officialUrl ? (
                        <a
                          href={officialUrl}
                          target="_blank"
                          rel="noopener noreferrer"
                          className="inline-flex items-center gap-1.5 mc-btn mc-btn-green !px-2.5 !py-1 text-[11px] font-bold"
                          title="在新标签页打开官方项目页面手动下载"
                        >
                          <ExternalLink size={12} />
                          <span>{trustedFileUrl ? '打开官方文件页' : '打开官方项目页'}</span>
                        </a>
                      ) : (
                        <span className="text-[10px] text-[#8e9988]">暂无官方直达链接</span>
                      )}
                      {file.allowed_methods.includes('modrinth_exact') && (() => {
                        const singleSyncDisabledReason = getSingleModrinthSyncDisabledReason({
                          file,
                          capabilities: batch.capabilities,
                          inFlightAction,
                          batchUploading,
                          unknownPostLocked,
                        });
                        const canSingleSync = !singleSyncDisabledReason;
                        return (
                          <button
                            type="button"
                            disabled={!canSingleSync}
                            title={singleSyncDisabledReason || '获取同一版本的文件'}
                            onClick={() => {
                              if (canSingleSync) {
                                onSyncModrinth([file.file_id]);
                              }
                            }}
                            className="mc-btn mc-btn-gray !px-2.5 !py-1 text-[11px] text-[#87cf69] hover:text-white flex items-center gap-1.5 disabled:opacity-50 disabled:cursor-not-allowed"
                          >
                            {inFlightAction === 'sync_modrinth' ? (
                              <Loader2 size={12} className="animate-spin" />
                            ) : (
                              <Globe size={12} />
                            )}
                            <span>{getModrinthSyncLoadingLabel(inFlightAction, true)}</span>
                          </button>
                        );
                      })()}
                    </div>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>

      {/* Verified Files List (Folded by default) */}
      {verifiedFiles.length > 0 && (
        <div className="border border-[#2d3a27] bg-[#141812]">
          <button
            type="button"
            aria-expanded={completedOpen}
            onClick={() => setCompletedOpen(open => !open)}
            className="w-full p-2.5 flex items-center justify-between text-xs text-[#87cf69] font-bold hover:bg-[#1a2117] transition-colors"
          >
            <span className="flex items-center gap-1.5">
              {completedOpen ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
              已就绪（{verifiedFiles.length}）
            </span>
            <span className="text-[10px] font-normal text-[#8e9988]">
              {completedOpen ? '点击收起' : '点击查看'}
            </span>
          </button>
          {completedOpen && (
            <div className="p-3 pt-0 space-y-1.5 border-t border-[#232e1e]">
              {verifiedFiles.map(file => {
                const hashLabel = file.expected_hashes.sha1
                  ? `SHA-1: ${file.expected_hashes.sha1.slice(0, 8)}…`
                  : file.expected_hashes.sha512
                  ? `SHA-512: ${file.expected_hashes.sha512.slice(0, 8)}…`
                  : null;
                return (
                  <div
                    key={file.file_id}
                    className="flex items-center justify-between gap-2 border border-[#232e1e] bg-[#121610] px-2.5 py-1.5 text-[11px]"
                  >
                    <div className="flex items-center gap-2 min-w-0 font-mono-code truncate">
                      <CheckCircle2 size={12} className="text-[#87cf69] shrink-0" />
                      <span className="text-[#cad8c2] truncate">{file.filename}</span>
                      {hashLabel && (
                        <span className="text-[10px] text-[#718465] shrink-0">
                          ({hashLabel})
                        </span>
                      )}
                    </div>
                    <span className="text-[10px] text-[#718465] shrink-0">
                      {file.acquired_via === 'manual_upload' ? '本地上传' : file.acquired_via === 'modrinth_exact' ? 'Modrinth同步' : '自动下载'}
                    </span>
                  </div>
                );
              })}
            </div>
          )}
        </div>
      )}

      {/* Cancel Footer Notice */}
      <div className="flex items-center justify-between text-[11px] text-[#8e9988] pt-2 border-t border-[#2b3b23]">
        <span>待补齐项清空后将自动进行结构检查；关闭弹窗不取消添加。</span>
        {batch.capabilities.can_cancel && footerTarget && createPortal(
          <button
            type="button"
            disabled={isCancelling || unknownPostLocked}
            onClick={() => {
              cancelRequestedLocalRef.current = true;
              onCancel();
            }}
            className="ui-btn mc-btn mc-btn-gray text-[#e07a5f] hover:text-white"
          >
            {isCancelling ? '正在取消…' : '取消添加'}
          </button>
        , footerTarget)}
      </div>
    </div>
  );
};
