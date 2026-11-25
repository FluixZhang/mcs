import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertTriangle,
  Check,
  Copy,
  File,
  FileDiff,
  Folder,
  Loader2,
  RefreshCw,
  Scissors,
  ShieldAlert,
  SkipForward,
} from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog.tsx';
import type { FileEntry } from './api.ts';
import { editorText } from './TextEditor.tsx';
import { TransferDiffModal } from './TransferDiffModal.tsx';
import {
  canTextCompareConflict,
  classifyTextCompareError,
  classifyTransferError,
  classifyTransferItemTier,
  executeTransfer,
  fetchTransferTextPair,
  initTransferDecisions,
  preflightTransfer,
  sortTransferPreflightItems,
  summarizeTransferPlan,
  validateTransferInputs,
  type TransferCommitResponse,
  type TransferCompletedResult,
  type TransferMode,
  type TransferPhase,
  type TransferPreflightItem,
  type TransferPreflightRequestItem,
  type TransferPreflightResponse,
  type TransferResolution,
} from './transferApi.ts';
import './transfer.css';

export type { TransferCompletedResult, TransferMode };

export interface TransferConfirmDialogProps {
  open: boolean;
  base: string;
  mode: TransferMode;
  sources: FileEntry[];
  targetDirectoryPath: string;
  writable: boolean;
  onClose: () => void;
  onCompleted: (result: TransferCompletedResult) => void;
  onBusyChange?: (busy: boolean) => void;
}

interface TextCompareModalState {
  item: TransferPreflightItem;
  loading: boolean;
  error?: string;
  original?: string;
  changed?: string;
  metaNotice?: string;
}

function formatBytes(size: number | null): string {
  if (typeof size !== 'number' || !Number.isFinite(size) || size < 0) return '—';
  if (size < 1024) return `${size} B`;
  if (size < 1048576) return `${(size / 1024).toFixed(1)} KB`;
  if (size < 1073741824) return `${(size / 1048576).toFixed(1)} MB`;
  return `${(size / 1073741824).toFixed(2)} GB`;
}

function toEpochMs(mtime: number | null): number | null {
  if (typeof mtime !== 'number' || !Number.isFinite(mtime) || mtime <= 0) return null;
  return mtime > 1e12 ? mtime : mtime * 1000;
}

function formatTransferMtime(mtime: number | null): string {
  const ms = toEpochMs(mtime);
  if (ms === null) return '—';
  const d = new Date(ms);
  if (Number.isNaN(d.getTime())) return '—';
  const pad = (n: number) => (n < 10 ? `0${n}` : String(n));
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

function kindLabel(kind: string): string {
  if (kind === 'directory') return '目录';
  if (kind === 'restricted') return '受保护';
  if (kind === 'file') return '文件';
  return kind;
}

export function TransferConfirmDialog({
  open,
  base,
  mode,
  sources,
  targetDirectoryPath,
  writable,
  onClose,
  onCompleted,
  onBusyChange,
}: TransferConfirmDialogProps) {
  const [phase, setPhase] = useState<TransferPhase>('idle');
  const [staleOrigin, setStaleOrigin] = useState<'preflight' | 'commit' | null>(null);
  const [requestItems, setRequestItems] = useState<TransferPreflightRequestItem[]>([]);
  const [preflight, setPreflight] = useState<TransferPreflightResponse | null>(null);
  const [decisions, setDecisions] = useState<Record<string, TransferResolution>>(() =>
    Object.create(null),
  );
  const [bannerError, setBannerError] = useState('');
  const [commitResult, setCommitResult] = useState<TransferCommitResponse | null>(null);
  const [textCompare, setTextCompare] = useState<TextCompareModalState | null>(null);

  const preflightController = useRef<AbortController | null>(null);
  const commitController = useRef<AbortController | null>(null);
  const compareController = useRef<AbortController | null>(null);
  const requestSeq = useRef(0);
  const compareSeq = useRef(0);
  const lastBusyRef = useRef(false);
  const wasOpenRef = useRef(false);
  const phaseRef = useRef<TransferPhase>('idle');
  const commitLockedRef = useRef(false);

  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const onCompletedRef = useRef(onCompleted);
  onCompletedRef.current = onCompleted;
  const onBusyChangeRef = useRef(onBusyChange);
  onBusyChangeRef.current = onBusyChange;

  const latestPropsRef = useRef({ base, mode, sources, targetDirectoryPath, writable });
  latestPropsRef.current = { base, mode, sources, targetDirectoryPath, writable };

  const setPhaseSafe = useCallback((next: TransferPhase) => {
    phaseRef.current = next;
    setPhase(next);
  }, []);

  const isBusy = phase === 'preparing' || phase === 'committing';

  useEffect(() => {
    const effectiveBusy = open && isBusy;
    if (lastBusyRef.current !== effectiveBusy) {
      lastBusyRef.current = effectiveBusy;
      onBusyChangeRef.current?.(effectiveBusy);
    }
  }, [open, isBusy]);

  // Cleanup on unmount
  useEffect(() => {
    return () => {
      preflightController.current?.abort();
      commitController.current?.abort();
      compareController.current?.abort();
      requestSeq.current++;
      compareSeq.current++;
      if (lastBusyRef.current) {
        lastBusyRef.current = false;
        onBusyChangeRef.current?.(false);
      }
    };
  }, []);

  const clearTextCompare = useCallback(() => {
    compareController.current?.abort();
    compareController.current = null;
    compareSeq.current++;
    setTextCompare(null);
  }, []);

  const runPreflight = useCallback(async () => {
    if (
      commitLockedRef.current ||
      phaseRef.current === 'committing' ||
      phaseRef.current === 'uncertain' ||
      phaseRef.current === 'partial_error'
    ) {
      return;
    }

    const {
      base: currentBase,
      mode: currentMode,
      sources: currentSources,
      targetDirectoryPath: currentTarget,
      writable: currentWritable,
    } = latestPropsRef.current;

    preflightController.current?.abort();
    clearTextCompare();
    const controller = new AbortController();
    preflightController.current = controller;
    const seq = ++requestSeq.current;

    setStaleOrigin(null);
    setRequestItems([]);
    setPreflight(null);
    setDecisions(Object.create(null));
    setBannerError('');
    setCommitResult(null);

    const validationError = validateTransferInputs(
      currentSources,
      currentTarget,
      currentWritable,
      currentMode,
    );
    if (validationError) {
      setPhaseSafe('error');
      setBannerError(validationError);
      return;
    }

    setPhaseSafe('preparing');
    try {
      const next = await preflightTransfer(
        currentBase,
        {
          mode: currentMode,
          destination: currentTarget,
          sources: currentSources,
        },
        controller.signal,
      );
      if (controller.signal.aborted || seq !== requestSeq.current || commitLockedRef.current) {
        return;
      }

      setRequestItems(next.requestItems);
      setPreflight(next.response);
      setDecisions(initTransferDecisions(next.response.items));
      setPhaseSafe('ready');
    } catch (error) {
      if (controller.signal.aborted || seq !== requestSeq.current || commitLockedRef.current) {
        return;
      }
      const classified = classifyTransferError(error, 'preflight');
      setBannerError(classified.message);
      if (classified.kind === 'stale') {
        setStaleOrigin('preflight');
        setPhaseSafe('stale');
      } else {
        setPhaseSafe('error');
      }
    }
  }, [clearTextCompare, setPhaseSafe]);

  useEffect(() => {
    const prevOpen = wasOpenRef.current;
    wasOpenRef.current = open;

    if (!open) {
      if (prevOpen) {
        preflightController.current?.abort();
        commitController.current?.abort();
        compareController.current?.abort();
        requestSeq.current++;
        compareSeq.current++;
        commitLockedRef.current = false;
        setPhaseSafe('idle');
        setStaleOrigin(null);
        setRequestItems([]);
        setPreflight(null);
        setDecisions(Object.create(null));
        setBannerError('');
        setCommitResult(null);
        setTextCompare(null);
      }
      return;
    }

    if (!prevOpen) {
      commitLockedRef.current = false;
      void runPreflight();
    }
  }, [open, runPreflight, setPhaseSafe]);

  const summary = useMemo(
    () => summarizeTransferPlan(preflight?.items || [], decisions),
    [preflight, decisions],
  );

  // Sorted items: 未解决冲突 -> 受限项 -> 已决定 -> 无冲突
  const sortedItems = useMemo(
    () => (preflight ? sortTransferPreflightItems(preflight.items, decisions) : []),
    [preflight, decisions],
  );

  const handleSetItemResolution = (
    item: TransferPreflightItem,
    resolution: TransferResolution,
  ) => {
    if (phaseRef.current !== 'ready' || commitLockedRef.current) return;
    if (item.status === 'skip_only' && resolution !== 'skip') return;
    if (item.status !== 'conflict' && item.status !== 'skip_only') return;
    setDecisions((prev) => ({ ...prev, [item.destination]: resolution }));
  };

  const handleResetItemResolution = (item: TransferPreflightItem) => {
    if (phaseRef.current !== 'ready' || commitLockedRef.current) return;
    if (item.status === 'skip_only') return;
    setDecisions((prev) => {
      const next = { ...prev };
      delete next[item.destination];
      return next;
    });
  };

  const handleOpenTextCompare = async (item: TransferPreflightItem) => {
    if (!canTextCompareConflict(item)) return;

    compareController.current?.abort();
    const controller = new AbortController();
    compareController.current = controller;
    const seq = ++compareSeq.current;

    setTextCompare({
      item,
      loading: true,
    });

    try {
      const { targetDoc, sourceDoc } = await fetchTransferTextPair(
        latestPropsRef.current.base,
        item,
        controller.signal,
      );
      if (controller.signal.aborted || seq !== compareSeq.current) return;

      const notices: string[] = [];
      if (targetDoc.truncated || sourceDoc.truncated) {
        notices.push('服务端返回了截断文本，建议结合元数据核对。');
      }
      if (
        targetDoc.newline !== sourceDoc.newline ||
        targetDoc.bom !== sourceDoc.bom ||
        targetDoc.encoding !== sourceDoc.encoding
      ) {
        notices.push(
          `编码/格式差异：目标现有(${targetDoc.encoding}, ${targetDoc.bom ? 'BOM' : '无BOM'}, ${targetDoc.newline.toUpperCase()}) vs 传入新项(${sourceDoc.encoding}, ${sourceDoc.bom ? 'BOM' : '无BOM'}, ${sourceDoc.newline.toUpperCase()})`,
        );
      }

      setTextCompare({
        item,
        loading: false,
        original: editorText(targetDoc),
        changed: editorText(sourceDoc),
        metaNotice: notices.join(' · ') || undefined,
      });
    } catch (error) {
      if (controller.signal.aborted || seq !== compareSeq.current) return;
      setTextCompare({
        item,
        loading: false,
        error: classifyTextCompareError(error),
      });
    }
  };

  const handleCommit = async () => {
    if (!preflight || phaseRef.current !== 'ready' || commitLockedRef.current) return;
    if (!latestPropsRef.current.writable) {
      setBannerError('实例运行中或状态未就绪，当前不可提交。');
      return;
    }
    if (!summary.readyToCommit) {
      setBannerError(`仍有 ${summary.unresolved} 项冲突未决定，请逐项选择后提交。`);
      return;
    }

    commitLockedRef.current = true;
    clearTextCompare();
    commitController.current?.abort();
    const controller = new AbortController();
    commitController.current = controller;
    const seq = ++requestSeq.current;

    setPhaseSafe('committing');
    setBannerError('');

    try {
      const { status, result } = await executeTransfer(
        latestPropsRef.current.base,
        {
          mode: latestPropsRef.current.mode,
          destination: latestPropsRef.current.targetDirectoryPath,
          requestItems,
          preflight,
          decisions,
        },
        controller.signal,
      );
      if (controller.signal.aborted || seq !== requestSeq.current) return;

      setCommitResult(result);

      if (result.failed > 0) {
        setPhaseSafe('partial_error');
        setBannerError(
          result.message ||
            `部分项目处理失败（完成 ${result.completed}、跳过 ${result.skipped}、失败 ${result.failed}），请刷新目录核实。`,
        );
        return;
      }

      if (status === 202 || result.requires_reload) {
        setPhaseSafe('uncertain');
        setBannerError(
          result.message ||
            '操作已提交，但需要刷新并核对目录状态；请勿重复提交。',
        );
        return;
      }

      onCompletedRef.current({
        audit_pending: result.audit_pending,
        requires_review: false,
      });
      onCloseRef.current();
    } catch (error) {
      if (controller.signal.aborted || seq !== requestSeq.current) return;
      const classified = classifyTransferError(error, 'commit');
      setBannerError(classified.message);
      if (classified.kind === 'uncertain') {
        setPhaseSafe('uncertain');
      } else if (classified.kind === 'stale') {
        commitLockedRef.current = false;
        setStaleOrigin('commit');
        setPhaseSafe('stale');
      } else {
        commitLockedRef.current = false;
        setPhaseSafe('error');
      }
    }
  };

  const handleClose = () => {
    if (phaseRef.current === 'committing') return;
    if (phaseRef.current === 'uncertain' || phaseRef.current === 'partial_error') {
      onCompletedRef.current({
        audit_pending: commitResult?.audit_pending,
        requires_review: true,
      });
    }
    onCloseRef.current();
  };

  if (!open) return null;

  const title = mode === 'move' ? '剪切并粘贴确认' : '复制并粘贴确认';
  const canSubmit = phase === 'ready' && writable && summary.readyToCommit;
  const canRevalidate =
    (phase === 'stale' && staleOrigin !== 'preflight') || phase === 'error';

  const footer = (
    <div className="file-transfer-footer">
      <div className="font-mono-code text-[11px] text-[#9eb094]">
        {phase === 'ready' && preflight
          ? !writable
            ? '实例当前不可写，已禁用提交'
            : summary.actionableTotal > 0
              ? `冲突处理：${summary.resolved}/${summary.actionableTotal} 已决定${summary.skipCount > 0 ? ` · 取消 ${summary.skipCount}` : ''}`
              : `无冲突 · 将处理 ${summary.createCount + summary.mergeCount} 项`
          : phase === 'committing'
            ? '正在提交操作，请勿关闭窗口…'
            : ''}
      </div>
      <div className="file-transfer-footer-actions justify-end">
        {summary.overwriteCount > 0 && (
          <span
            className="file-transfer-overwrite-warning font-mono-code"
            data-testid="overwrite-count-warning"
          >
            <AlertTriangle size={13} className="shrink-0 text-[#ff7878]" />
            有 {summary.overwriteCount} 个文件将被覆盖
          </span>
        )}
        <button
          type="button"
          className="file-button mc-btn mc-btn-gray"
          disabled={phase === 'committing'}
          onClick={handleClose}
        >
          {phase === 'uncertain' || phase === 'partial_error' ? '刷新目录并关闭' : '取消'}
        </button>

        {canRevalidate && (
          <button
            type="button"
            className="file-button mc-btn mc-btn-gray"
            onClick={() => void runPreflight()}
          >
            <RefreshCw size={12} />
            重新检查对比
          </button>
        )}

        {(phase === 'ready' || phase === 'committing') && (
          <button
            type="button"
            className="file-button mc-btn mc-btn-green"
            disabled={!canSubmit}
            onClick={() => void handleCommit()}
          >
            {phase === 'committing' ? (
              <>
                <Loader2 size={12} className="animate-spin" />
                执行中…
              </>
            ) : (
              <>
                <Check size={12} />
                {mode === 'move' ? '确认移动粘贴' : '确认复制粘贴'}
              </>
            )}
          </button>
        )}
      </div>
    </div>
  );

  return (
    <>
      <WorkspaceDialog
        title={title}
        wide
        danger={phase === 'uncertain' || phase === 'partial_error'}
        onClose={handleClose}
        footer={footer}
      >
        <div className="instance-files file-transfer-dialog" data-testid="file-transfer-dialog">
          {/* 顶部概览 */}
          <div className="file-transfer-summary-card">
            <div className="file-transfer-summary-row">
              <div className="flex flex-wrap items-center gap-2">
                <span
                  className={`file-transfer-mode-badge font-pixel ${mode === 'move' ? 'is-move' : ''}`}
                >
                  {mode === 'move' ? <Scissors size={11} /> : <Copy size={11} />}
                  {mode === 'move' ? '剪切（移动）' : '复制'}
                </span>
                <span className="font-mono-code text-[11px] text-[#b4c4a8]">
                  共 <strong>{sources.length}</strong> 个源条目
                </span>
                <span className="text-[#55694a]">→</span>
                <span className="font-mono-code text-[11px] text-[#e5eedf]">
                  目的目录：<strong>{targetDirectoryPath ? targetDirectoryPath : '实例根目录 (/)'}</strong>
                </span>
              </div>
            </div>

            {/* 统计指标：仅保留关键计数 */}
            {preflight && phase !== 'preparing' && (
              <div className="file-transfer-counts font-mono-code">
                {summary.createCount > 0 && (
                  <span className="file-transfer-stat is-ok">
                    直接新建 {summary.createCount} 项
                  </span>
                )}
                {summary.mergeCount > 0 && (
                  <span className="file-transfer-stat is-ok">
                    递归合并目录 {summary.mergeCount} 项
                  </span>
                )}
                {summary.conflictCount > 0 && (
                  <span className={`file-transfer-stat ${summary.unresolved > 0 ? 'is-warn' : 'is-ok'}`}>
                    同名冲突 {summary.conflictCount} 项
                  </span>
                )}
                {summary.skipOnlyCount > 0 && (
                  <span className="file-transfer-stat is-danger">
                    受限仅跳过 {summary.skipOnlyCount} 项
                  </span>
                )}
              </div>
            )}
          </div>

          {/* 加载与预检状态 */}
          {phase === 'preparing' && (
            <div className="file-transfer-banner is-info font-mono-code" role="status">
              <span className="flex items-center gap-2">
                <Loader2 size={14} className="animate-spin" />
                正在执行传输预检，对比源与目标元数据…
              </span>
            </div>
          )}

          {/* 错误 / 版本失效 / 提交不确定状态 */}
          {bannerError && (
            <div
              className={`file-transfer-banner font-mono-code ${
                phase === 'stale' || phase === 'uncertain' ? 'is-warning' : 'is-error'
              }`}
              role="alert"
            >
              <span className="flex items-start gap-2">
                <AlertTriangle size={14} className="shrink-0 mt-0.5" />
                <span>{bannerError}</span>
              </span>
            </div>
          )}

          {/* 提交结果统计 */}
          {(phase === 'partial_error' || phase === 'uncertain') && commitResult && (
            <div className="file-transfer-summary-card font-mono-code">
              <div className="file-transfer-counts">
                <span className="file-transfer-stat is-ok">
                  已完成 {commitResult.completed} 项
                </span>
                <span className="file-transfer-stat">已跳过 {commitResult.skipped} 项</span>
                {commitResult.failed > 0 && (
                  <span className="file-transfer-stat is-danger">
                    失败 {commitResult.failed} 项
                  </span>
                )}
                {commitResult.audit_pending && (
                  <span className="file-transfer-stat is-warn">操作日志待核对</span>
                )}
              </div>
            </div>
          )}

          {/* 大尺寸三列表（源文件、目的地址、操作），所有项 */}
          {preflight && phase !== 'preparing' && (
            <div className="file-transfer-table-wrap mc-scrollbar">
              <div className="file-transfer-table-head">
                <div className="file-transfer-col-src font-mono-code font-semibold">源文件</div>
                <div className="file-transfer-col-dest font-mono-code font-semibold">目的地址</div>
                <div className="file-transfer-col-actions font-mono-code font-semibold">操作</div>
              </div>

              <div className="file-transfer-table-body">
                {sortedItems.length === 0 ? (
                  <div className="p-4 text-center font-mono-code text-[11px] text-[#8a9981]">
                    没有可传输的条目。
                  </div>
                ) : (
                  sortedItems.map((item) => {
                    const tier = classifyTransferItemTier(item, decisions);
                    const choice = decisions[item.destination];
                    const isSkipOnly = item.status === 'skip_only';
                    const canCompareText = canTextCompareConflict(item);

                    const srcMs = toEpochMs(item.source.mtime);
                    const dstMs = toEpochMs(item.target?.mtime ?? null);
                    const srcHint =
                      srcMs && dstMs && srcMs !== dstMs
                        ? srcMs > dstMs
                          ? 'newer'
                          : 'older'
                        : null;
                    const dstHint =
                      srcMs && dstMs && srcMs !== dstMs
                        ? dstMs > srcMs
                          ? 'newer'
                          : 'older'
                        : null;

                    return (
                      <div
                        key={item.destination}
                        className={`file-transfer-row is-${tier}`}
                        data-destination={item.destination}
                        data-tier={tier}
                      >
                        {/* 1. 源文件 */}
                        <div className="file-transfer-col-src">
                          <div className="flex items-center gap-1.5 font-mono-code text-[12px] font-medium text-[#e8ece1]">
                            {item.source.kind === 'directory' ? (
                              <Folder size={14} className="text-[#e5c158] shrink-0" />
                            ) : (
                              <File size={14} className="text-[#9cb091] shrink-0" />
                            )}
                            <span className="break-all" title={item.source.path}>
                              {item.source.path}
                            </span>
                            {srcHint === 'newer' && (
                              <span className="file-transfer-hint is-newer">较新</span>
                            )}
                            {srcHint === 'older' && (
                              <span className="file-transfer-hint is-older">较旧</span>
                            )}
                          </div>
                          <div className="file-transfer-meta-line font-mono-code text-[11px] text-[#8a9981]">
                            <span>{kindLabel(item.source.kind)}</span>
                            <span>·</span>
                            <span>{item.source.kind === 'directory' ? '—' : formatBytes(item.source.size)}</span>
                            <span>·</span>
                            <span>{formatTransferMtime(item.source.mtime)}</span>
                          </div>
                        </div>

                        {/* 2. 目的地址：删冗余，普通新建不反复写「目标无现有项」，冲突不写后端说明 */}
                        <div className="file-transfer-col-dest">
                          <div className="flex items-center gap-1.5 font-mono-code text-[12px] font-medium text-[#e8ece1]">
                            <span className="break-all" title={item.destination}>
                              {item.destination}
                            </span>
                            {dstHint === 'newer' && (
                              <span className="file-transfer-hint is-newer">较新</span>
                            )}
                            {dstHint === 'older' && (
                              <span className="file-transfer-hint is-older">较旧</span>
                            )}
                          </div>
                          {item.target ? (
                            <div className="file-transfer-meta-line font-mono-code text-[11px] text-[#8a9981]">
                              <span>目标现有</span>
                              <span>·</span>
                              <span>{item.target.kind === 'directory' ? '—' : formatBytes(item.target.size)}</span>
                              <span>·</span>
                              <span>{formatTransferMtime(item.target.mtime)}</span>
                            </div>
                          ) : item.status === 'merge' ? (
                            <div className="file-transfer-meta-line font-mono-code text-[11px] text-[#8a9981]">
                              <span>目标同名目录（递归合并）</span>
                            </div>
                          ) : null}
                          {isSkipOnly && item.reason && (
                            <div className="file-transfer-row-reason font-mono-code text-[11px] text-[#ff8080]">
                              {item.reason}
                            </div>
                          )}
                        </div>

                        {/* 3. 操作 */}
                        <div className="file-transfer-col-actions">
                          {/* 状态徽标：skip_only 显示受限仅跳过，不误显示为用户已标记 */}
                          <div className="file-transfer-badge-wrap font-mono-code">
                            {tier === 'unresolved' && (
                              <span className="file-transfer-badge is-unresolved">
                                <AlertTriangle size={11} />
                                未解决冲突
                              </span>
                            )}
                            {tier === 'skip_only' && (
                              <span className="file-transfer-badge is-skip-only">
                                <ShieldAlert size={11} />
                                受限 · 仅跳过
                              </span>
                            )}
                            {tier === 'marked' && (
                              <span
                                className={`file-transfer-badge is-marked ${
                                  choice === 'overwrite' ? 'is-marked-overwrite' : 'is-marked-skip'
                                }`}
                              >
                                <Check size={11} />
                                {choice === 'overwrite'
                                  ? '已决定：覆盖'
                                  : mode === 'move'
                                  ? '已决定：取消剪切'
                                  : '已决定：取消复制'}
                              </span>
                            )}
                            {tier === 'clean' && (
                              <span className="file-transfer-badge is-clean">
                                {item.status === 'merge' ? '无冲突 · 递归合并' : '无冲突 · 新建'}
                              </span>
                            )}
                          </div>

                          {/* 动作区：skip_only 先显原因只允许取消；conflict 决策后只显示决定与重新确认 */}
                          {item.status === 'skip_only' && (
                            <div
                              className="file-transfer-item-actions font-mono-code"
                              role="group"
                              aria-label={`${item.destination} 操作`}
                            >
                              <button
                                type="button"
                                className="file-transfer-action-btn"
                                disabled={true}
                                title={item.reason || '受保护只读路径，不可覆盖'}
                              >
                                覆盖
                              </button>
                              <button
                                type="button"
                                className="file-transfer-action-btn is-active-skip"
                                disabled={true}
                                title={item.reason || '受限项目，仅允许取消'}
                              >
                                <SkipForward size={12} />
                                {mode === 'move' ? '取消剪切' : '取消复制'}
                              </button>
                            </div>
                          )}

                          {item.status === 'conflict' && (
                            <div
                              className="file-transfer-item-actions font-mono-code"
                              role="group"
                              aria-label={`${item.destination} 操作`}
                            >
                              {choice ? (
                                /* 覆盖/取消后：只显示决定与“重新确认” */
                                <div className="file-transfer-decided-wrap flex items-center gap-2">
                                  <span
                                    className={`file-transfer-decision-text font-semibold ${
                                      choice === 'overwrite' ? 'text-[#89e589]' : 'text-[#a9c4d6]'
                                    }`}
                                  >
                                    {choice === 'overwrite'
                                      ? '覆盖'
                                      : mode === 'move'
                                      ? '取消剪切'
                                      : '取消复制'}
                                  </span>
                                  {canCompareText && (
                                    <button
                                      type="button"
                                      className="file-transfer-action-btn is-diff"
                                      onClick={() => handleOpenTextCompare(item)}
                                      title="在嵌套对话框中查看文本差异"
                                    >
                                      <FileDiff size={12} />
                                      比较差异
                                    </button>
                                  )}
                                  <button
                                    type="button"
                                    className="file-transfer-action-btn is-reconfirm"
                                    disabled={phase !== 'ready'}
                                    onClick={() => handleResetItemResolution(item)}
                                    title="清除当前选择，重新确认"
                                  >
                                    重新确认
                                  </button>
                                </div>
                              ) : (
                                /* 未决定时：提供 覆盖、取消复制/剪切、比较差异 */
                                <>
                                  <button
                                    type="button"
                                    className="file-transfer-action-btn"
                                    disabled={phase !== 'ready'}
                                    onClick={() => handleSetItemResolution(item, 'overwrite')}
                                    title="覆盖目标现有文件"
                                  >
                                    <Check size={12} />
                                    覆盖
                                  </button>
                                  <button
                                    type="button"
                                    className="file-transfer-action-btn"
                                    disabled={phase !== 'ready'}
                                    onClick={() => handleSetItemResolution(item, 'skip')}
                                    title={mode === 'move' ? '取消剪切此项' : '取消复制此项'}
                                  >
                                    <SkipForward size={12} />
                                    {mode === 'move' ? '取消剪切' : '取消复制'}
                                  </button>
                                  {canCompareText && (
                                    <button
                                      type="button"
                                      className="file-transfer-action-btn is-diff"
                                      disabled={phase !== 'ready'}
                                      onClick={() => handleOpenTextCompare(item)}
                                      title="在嵌套对话框中查看文本差异"
                                    >
                                      <FileDiff size={12} />
                                      比较差异
                                    </button>
                                  )}
                                </>
                              )}
                            </div>
                          )}
                        </div>
                      </div>
                    );
                  })
                )}
              </div>
            </div>
          )}
        </div>
      </WorkspaceDialog>

      {/* 嵌套 git diff 式文本差异对话框（真实有界逐行差异） */}
      {textCompare && (
        <TransferDiffModal
          item={textCompare.item}
          loading={textCompare.loading}
          error={textCompare.error}
          original={textCompare.original}
          changed={textCompare.changed}
          metaNotice={textCompare.metaNotice}
          resolution={decisions[textCompare.item.destination]}
          mode={mode}
          onSetResolution={handleSetItemResolution}
          onClose={clearTextCompare}
          formatMtime={formatTransferMtime}
        />
      )}
    </>
  );
}
