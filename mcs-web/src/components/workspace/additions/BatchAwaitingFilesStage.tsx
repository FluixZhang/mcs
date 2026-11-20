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
  onResolveUnknownPost?: () => void;
}

export const BatchAwaitingFilesStage: React.FC<BatchAwaitingFilesStageProps> = ({
  batch,
  onUploadFile,
  onSyncModrinth,
  onRetryFiles: _onRetryFiles,
  onCancel,
  footerTarget,
  isCancelling,
  inFlightAction,
  unknownPostLocked = false,
  onResolveUnknownPost,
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
            message: outcome.request.message || '预期摘要校验通过并已收录',
          });
          setUploadResults([...outcomes]);
        } else {
          // Failure or error: record failure and IMMEDIATELY STOP THE QUEUE!
          outcomes.push({
            filename: file.name,
            success: false,
            message: outcome.error || outcome.request?.message || '文件未匹配当前待补齐项或哈希不符',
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
      {/* Unknown POST lock alert */}
      {unknownPostLocked && (
        <div role="alert" className="border-2 border-[#802f2f] bg-[#291414] p-3 text-[#f09c9c] flex items-center justify-between gap-3">
          <div className="flex items-center gap-2">
            <AlertTriangle size={16} className="shrink-0 text-[#f7adad]" />
            <span>网络超时或提交结果待核实，为防重复写入已暂停上传。</span>
          </div>
          {onResolveUnknownPost && (
            <button
              type="button"
              onClick={onResolveUnknownPost}
              className="mc-btn mc-btn-green !px-3 !py-1 text-xs font-bold shrink-0"
            >
              核实状态
            </button>
          )}
        </div>
      )}

      {/* Alert Header */}
      <div className="border border-[#685333] bg-[#2b251a] p-3 text-[#ebd29a] space-y-2">
        <div className="flex items-center gap-2 font-bold text-[#f2bf79]">
          <AlertTriangle size={16} className="shrink-0" />
          <span>需要人工介入补齐文件</span>
        </div>
        <p className="text-[11px] leading-5 text-[#dec38c]">
          可从 Modrinth 同步哈希和大小均匹配的文件。若没有精确匹配，请从官方页面下载对应版本后上传。
        </p>
        <div className="flex flex-wrap items-center justify-between gap-2 pt-1 border-t border-[#514322] text-[11px]">
          <span className="text-[#e5c158] font-mono-code">
            待补齐 {pendingFiles.length} 项 · 已就绪 {verifiedFiles.length} 项（共 {batch.files.length} 项）
          </span>
          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              disabled={!canBatchSync}
              title={batchSyncDisabledReason || `本次从 Modrinth 同步 ${eligibleModrinthFileIds.length} 个文件（每批最多 32 个）`}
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
            </button>
            <label
              className={`mc-btn mc-btn-green !px-2.5 !py-1 text-[11px] font-bold inline-flex items-center gap-1.5 cursor-pointer ${
                batchUploading || inFlightAction !== null || unknownPostLocked ? 'opacity-50 pointer-events-none' : ''
              }`}
            >
              <Upload size={12} />
              <span>上传补齐文件（支持多选）</span>
              <input
                ref={fileInputRef}
                type="file"
                multiple
                accept=".jar"
                className="hidden"
                disabled={batchUploading || inFlightAction !== null || unknownPostLocked}
                onChange={e => {
                  const files = Array.from(e.target.files ?? []);
                  e.target.value = '';
                  if (files.length > 0) void handleFilesSelected(files);
                }}
              />
            </label>
          </div>
        </div>
        {inFlightAction === 'sync_modrinth' && (
          <div className="pt-1 text-[10px] text-[#87cf69] font-mono-code flex items-center gap-1.5">
            <Loader2 size={11} className="animate-spin" />
            <span>正在请求 Modrinth 精确匹配文件同步…</span>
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
            本次上传处理结果：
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
      <div className="border-2 border-black bg-[#1a2017] p-3.5 space-y-2.5">
        <div className="flex items-center justify-between text-xs font-bold text-[#e5c158] border-b border-[#2b3b23] pb-1.5">
          <span>待补齐文件 ({pendingFiles.length} 项)</span>
          <span className="text-[10px] text-[#8e9988] font-normal">
            补齐后将自动进行预期摘要与结构校验
          </span>
        </div>
        {pendingFiles.length === 0 ? (
          <div className="border border-dashed border-[#35532b] bg-[#141b11] p-3 text-center text-xs text-[#87cf69]">
            ✓ 全部拟获取文件已就绪并通过完整性校验。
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
                      <div className="text-[10px] text-[#8e9988] mt-0.5 font-mono-code">
                        {file.expected_size ? `${(file.expected_size / 1048576).toFixed(2)} MiB · ` : ''}
                        {file.expected_hashes.sha1 ? `SHA-1: ${file.expected_hashes.sha1}` : file.expected_hashes.sha512 ? `SHA-512: ${file.expected_hashes.sha512}` : '摘要：平台未提供'}
                      </div>
                    </div>
                    <span className="border border-[#7a4833] bg-[#291b16] px-2 py-0.5 text-[10px] text-[#e5aa95] shrink-0 font-medium">
                      {isDistributionRestricted ? '限制自动分发' : file.reason_code === 'download_unavailable' ? '无直接下载地址' : file.reason_code === 'hash_mismatch' ? '哈希校验不符' : file.reason_code === 'unsafe_origin' ? '非官方来源' : file.reason_code === 'artifact_invalid' ? '文件无效' : '待补齐'}
                    </span>
                  </div>

                  <p className="text-[11px] leading-relaxed text-[#bdc5b7]">
                    {file.message ||
                      (isDistributionRestricted
                        ? '限制自动分发。可尝试从 Modrinth 同步；若 Modrinth 无匹配仍需手动上传。'
                        : '暂未取得可验证的文件，支持时可尝试 Modrinth 同步或手动上传。')}
                  </p>

                  <div className="flex flex-wrap items-center justify-between gap-2 pt-1 border-t border-[#3b2d1c]">
                    <div className="flex items-center gap-2">
                      {officialUrl ? (
                        <a
                          href={officialUrl}
                          target="_blank"
                          rel="noopener noreferrer"
                          className="inline-flex items-center gap-1.5 mc-btn mc-btn-green !px-2.5 !py-1 text-[11px] font-bold"
                          title="在新标签页打开官方项目页面手动下载"
                        >
                          <ExternalLink size={12} />
                          <span>官方项目页</span>
                        </a>
                      ) : (
                        <span className="text-[10px] text-[#8e9988]">暂无官方直达链接</span>
                      )}
                      {(() => {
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
                            title={singleSyncDisabledReason || '从 Modrinth 精确同步此文件（无匹配时需手动上传）'}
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
                    <label className="mc-btn mc-btn-gray !px-2.5 !py-1 text-[11px] cursor-pointer text-[#cad8c2] hover:text-white">
                      <span>单项上传</span>
                      <input
                        type="file"
                        accept=".jar"
                        className="hidden"
                        disabled={batchUploading || inFlightAction !== null || unknownPostLocked}
                        onChange={e => {
                          const f = e.target.files?.[0];
                          e.target.value = '';
                          if (f) void handleFilesSelected([f]);
                        }}
                      />
                    </label>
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
            onClick={() => setCompletedOpen(open => !open)}
            className="w-full p-2.5 flex items-center justify-between text-xs text-[#87cf69] font-bold hover:bg-[#1a2117] transition-colors"
          >
            <span className="flex items-center gap-1.5">
              {completedOpen ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
              已就绪文件 ({verifiedFiles.length} 项) · 预期摘要校验通过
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
                      {file.acquired_via === 'manual_upload' ? '手动上传收录' : file.acquired_via === 'modrinth_exact' ? 'Modrinth同步' : '自动下载'}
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
        <span>待补齐项清空后将自动进行结构检查；关闭弹窗不取消批次。</span>
        {batch.capabilities.can_cancel && footerTarget && createPortal(
          <button
            type="button"
            disabled={isCancelling}
            onClick={() => {
              cancelRequestedLocalRef.current = true;
              onCancel();
            }}
            className="ui-btn mc-btn mc-btn-gray text-[#e07a5f] hover:text-white"
          >
            {isCancelling ? '正在取消…' : '取消批次并排空'}
          </button>
        , footerTarget)}
      </div>
    </div>
  );
};
