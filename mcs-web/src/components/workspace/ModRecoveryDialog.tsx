import React, { useCallback, useEffect, useState } from 'react';
import {
  AlertCircle,
  AlertTriangle,
  CheckCircle2,
  Loader2,
  RefreshCw,
  RotateCcw,
  ShieldAlert,
} from 'lucide-react';
import { WorkspaceDialog } from './WorkspaceDialog';
import {
  confirmAdditionRecovery,
  fetchAdditionRecovery,
  OperationApiError,
  type RecoveryConfirmResponse,
  type RecoveryStatus,
} from './operationsTypes';

interface ModRecoveryDialogProps {
  instanceId: string;
  recoveryUrl: string;
  onClose: () => void;
  onResolved: () => void;
}

export const ModRecoveryDialog: React.FC<ModRecoveryDialogProps> = ({
  instanceId,
  recoveryUrl,
  onClose,
  onResolved,
}) => {
  const [status, setStatus] = useState<RecoveryStatus | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');
  const [acknowledgedRisks, setAcknowledgedRisks] = useState(false);
  const [submittingAction, setSubmittingAction] = useState<'accept' | 'rollback' | null>(null);
  const [submitError, setSubmitError] = useState('');
  const [outcome, setOutcome] = useState<RecoveryConfirmResponse | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [nonce, setNonce] = useState(0);

  const refresh = useCallback(() => {
    setNonce((v) => v + 1);
  }, []);

  useEffect(() => {
    const controller = new AbortController();
    setLoading(true);
    setLoadError('');
    setSubmitError('');
    setAcknowledgedRisks(false);

    (async () => {
      try {
        const data = await fetchAdditionRecovery(recoveryUrl, controller.signal);
        if (controller.signal.aborted) return;
        setStatus(data);
        setNowMs(Date.now());
      } catch (err) {
        if (controller.signal.aborted) return;
        if (err instanceof OperationApiError && (err.status === 404 || err.status === 403)) {
          setStatus(null);
          setLoadError('当前发布恢复记录不存在或当前账号无权查看');
          return;
        }
        setLoadError(err instanceof Error ? err.message : '读取发布恢复状态失败');
      } finally {
        if (!controller.signal.aborted) setLoading(false);
      }
    })();

    return () => controller.abort();
  }, [recoveryUrl, nonce]);

  useEffect(() => {
    const exp = status?.expires_at_ms;
    if (!exp) return;
    const remaining = exp - Date.now();
    if (remaining <= 0) {
      setNowMs(Date.now());
      return;
    }
    const timer = setTimeout(() => setNowMs(Date.now()), remaining + 25);
    return () => clearTimeout(timer);
  }, [status?.expires_at_ms, status?.confirm_token]);

  const tokenPresent = Boolean(status?.confirm_token && status?.expires_at_ms);
  const tokenExpired = Boolean(status?.expires_at_ms && nowMs >= status.expires_at_ms);
  const risksSatisfied = !status?.risks?.length || acknowledgedRisks;
  const canSubmit =
    Boolean(status?.has_pending) &&
    tokenPresent &&
    !tokenExpired &&
    risksSatisfied &&
    !loading &&
    !submittingAction &&
    !outcome;

  const handleConfirm = async (action: 'accept' | 'rollback') => {
    if (!status || !status.confirm_token || !status.expires_at_ms || !canSubmit) return;
    setSubmittingAction(action);
    setSubmitError('');
    try {
      const resp = await confirmAdditionRecovery(instanceId, {
        action,
        confirm_token: status.confirm_token,
        expires_at_ms: status.expires_at_ms,
      });
      setOutcome(resp);
      onResolved();
    } catch (err) {
      if (err instanceof OperationApiError && (err.status === 404 || err.status === 403)) {
        setStatus(null);
        setSubmitError('当前恢复记录不存在或当前账号无权操作');
        return;
      }
      setSubmitError(err instanceof Error ? err.message : '提交发布恢复确认失败');
      if (err instanceof OperationApiError && (err.status === 409 || err.status === 410)) {
        refresh();
      }
    } finally {
      setSubmittingAction(null);
    }
  };

  return (
    <WorkspaceDialog
      title="发布恢复核对与确认"
      wide
      onClose={onClose}
      footer={
        <div className="flex w-full flex-wrap items-center justify-between gap-2">
          <div className="text-[11px] font-mono-code text-[#8e9988]">
            {outcome
              ? '恢复操作已完成'
              : !status?.has_pending
                ? '仅只读核对状态，不自动改写或删除记录'
                : tokenExpired
                  ? '确认凭据已过期，请重新读取恢复状态'
                  : !tokenPresent
                    ? '当前状态下服务端未下发有效确认凭据，仅支持核对状态'
                    : !risksSatisfied
                      ? '请先勾选确认下方风险提示'
                      : '请谨慎核对磁盘文件后选择保留或回滚'}
          </div>
          <div className="flex flex-wrap items-center gap-2">
            {!outcome && (
              <button
                type="button"
                disabled={loading || submittingAction !== null}
                onClick={refresh}
                className="mc-btn mc-btn-gray !px-3 !py-1.5 text-xs gap-1 disabled:opacity-50"
              >
                <RefreshCw size={12} className={loading ? 'animate-spin' : ''} />
                重新读取状态
              </button>
            )}
            {status?.has_pending && status.can_rollback && !outcome && (
              <button
                type="button"
                data-testid="recovery-rollback-btn"
                disabled={!canSubmit}
                onClick={() => void handleConfirm('rollback')}
                className="mc-btn mc-btn-red !px-3 !py-1.5 text-xs gap-1 disabled:opacity-50"
              >
                {submittingAction === 'rollback' ? (
                  <Loader2 size={12} className="animate-spin" />
                ) : (
                  <RotateCcw size={12} />
                )}
                回滚此次未完成改动
              </button>
            )}
            {status?.has_pending && status.can_accept && !outcome && (
              <button
                type="button"
                data-testid="recovery-accept-btn"
                disabled={!canSubmit}
                onClick={() => void handleConfirm('accept')}
                className="mc-btn mc-btn-green !px-3 !py-1.5 text-xs gap-1 disabled:opacity-50"
              >
                {submittingAction === 'accept' ? (
                  <Loader2 size={12} className="animate-spin" />
                ) : (
                  <CheckCircle2 size={12} />
                )}
                确认保留当前状态
              </button>
            )}
            <button
              type="button"
              disabled={submittingAction !== null}
              onClick={onClose}
              className="mc-btn mc-btn-gray !px-3.5 !py-1.5 text-xs disabled:opacity-50"
            >
              关闭
            </button>
          </div>
        </div>
      }
    >
      <div className="space-y-4 text-xs" data-testid="mod-recovery-dialog">
        {loading && !status && (
          <div className="flex items-center gap-2 py-8 justify-center text-[#8e9988] font-mono-code">
            <Loader2 size={16} className="animate-spin text-[#87cf69]" />
            <span>正在读取发布恢复记录与磁盘状态…</span>
          </div>
        )}

        {loadError && (
          <div role="alert" className="border-2 border-[#684333] bg-[#2b211a] p-3 text-[#edb49a] flex items-center gap-2">
            <AlertCircle size={15} className="shrink-0" />
            <span>{loadError}</span>
          </div>
        )}

        {submitError && (
          <div role="alert" className="border-2 border-[#684333] bg-[#2b211a] p-3 text-[#edb49a] flex items-center gap-2">
            <AlertCircle size={15} className="shrink-0" />
            <span>{submitError}</span>
          </div>
        )}

        {outcome && (
          <div role="status" className="border-2 border-[#3f6b32] bg-[#182316] p-4 space-y-2 text-[#c8edb6]">
            <div className="flex items-center gap-2 font-bold text-sm text-[#9bd983]">
              <CheckCircle2 size={16} />
              <span>已执行发布恢复：{outcome.action_taken === 'rollback' ? '回滚未完成改动' : '确认保留现状'}</span>
            </div>
            {outcome.retained_files.length > 0 && (
              <div className="font-mono-code text-[11px]">保留文件：{outcome.retained_files.join('、')}</div>
            )}
            {outcome.removed_files.length > 0 && (
              <div className="font-mono-code text-[11px]">移除文件：{outcome.removed_files.join('、')}</div>
            )}
            <div className="text-[11px] text-[#9cae91]">
              发布日志状态：{outcome.cleared_journal ? '已清理恢复记录' : '保留记录供核查'}
            </div>
          </div>
        )}

        {status && !outcome && (
          <>
            {!status.has_pending && (
              <div className="border border-[#46543b] bg-[#141712] p-3 text-[#cad8c2]">
                当前没有待确认的发布恢复日志（若原发布已不可用或已失效，请关闭后查看操作详情）。
              </div>
            )}

            {status.journal && (
              <div className="border-2 border-black bg-[#1a2017] p-3.5 space-y-2">
                <div className="font-pixel text-[11px] text-[#e5c158]">中断发布日志</div>
                <dl className="grid grid-cols-1 sm:grid-cols-2 gap-2 font-mono-code text-[11px]">
                  {status.journal.planned_files && (
                    <div className="border border-[#2b3327] bg-[#131711] p-2">
                      <dt className="text-[10px] text-[#8e9988]">计划写入文件</dt>
                      <dd className="mt-0.5 text-[#e2e8dd] break-all">
                        {status.journal.planned_files.length ? status.journal.planned_files.join('、') : '无'}
                      </dd>
                    </div>
                  )}
                  {status.journal.changed_files && (
                    <div className="border border-[#2b3327] bg-[#131711] p-2">
                      <dt className="text-[10px] text-[#8e9988]">记录已更改文件</dt>
                      <dd className="mt-0.5 text-[#8fdf76] break-all">
                        {status.journal.changed_files.length ? status.journal.changed_files.join('、') : '无'}
                      </dd>
                    </div>
                  )}
                  {status.journal.failed_files && status.journal.failed_files.length > 0 && (
                    <div className="border border-[#5c1f1f] bg-[#2a1212] p-2 sm:col-span-2">
                      <dt className="text-[10px] text-[#ff8888]">记录失败文件</dt>
                      <dd className="mt-0.5 text-[#ffb0b0] break-all">
                        {status.journal.failed_files.join('、')}
                      </dd>
                    </div>
                  )}
                </dl>
                {status.journal.refresh_error && (
                  <div className="text-[11px] text-[#e5c158]">
                    后续分析异常：{status.journal.refresh_error}
                  </div>
                )}
              </div>
            )}

            {status.physical_files.length > 0 && (
              <div className="border-2 border-black bg-[#1a2017] p-3.5 space-y-2">
                <div className="font-pixel text-[11px] text-[#cdd6c6]">
                  当前磁盘文件核对（{status.physical_files.length} 项）
                </div>
                <div className="overflow-x-auto max-h-56 overflow-y-auto mc-scrollbar border border-black bg-[#131711]">
                  <table className="w-full text-left font-mono-code text-[11px]">
                    <thead className="bg-[#1a1e18] text-[#8ea083] border-b border-black">
                      <tr>
                        <th className="px-2.5 py-1.5">文件</th>
                        <th className="px-2.5 py-1.5">计划内</th>
                        <th className="px-2.5 py-1.5">日志变更</th>
                      </tr>
                    </thead>
                    <tbody>
                      {status.physical_files.map((file) => (
                        <tr key={file.file_name} className="border-t border-[#22291f] text-[#cad8c2]">
                          <td className="px-2.5 py-1.5 break-all">{file.file_name}</td>
                          <td className="px-2.5 py-1.5 whitespace-nowrap">
                            {file.is_planned ? '是' : '否'}
                          </td>
                          <td className="px-2.5 py-1.5 whitespace-nowrap">
                            {file.is_changed_by_journal ? '是' : '否'}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              </div>
            )}

            {status.unknown_files.length > 0 && (
              <div className="border border-[#7a5a1a] bg-[#2a2212] p-3 text-[#f2d388] space-y-1">
                <div className="font-bold flex items-center gap-1.5">
                  <AlertTriangle size={14} />
                  <span>存在未知磁盘文件（{status.unknown_files.length}）</span>
                </div>
                <div className="font-mono-code text-[11px] break-all">
                  {status.unknown_files.join('、')}
                </div>
              </div>
            )}

            {status.risks.length > 0 && (
              <div className="border border-[#7a4833] bg-[#291b16] p-3.5 space-y-2.5 text-[#e8c3b5]">
                <div className="font-bold text-[#e5aa95] flex items-center gap-1.5">
                  <ShieldAlert size={15} />
                  <span>恢复风险确认</span>
                </div>
                <ul className="list-disc pl-5 space-y-1 text-[11px]">
                  {status.risks.map((risk, idx) => (
                    <li key={`${risk.code}-${idx}`}>{risk.message}</li>
                  ))}
                </ul>
                <label className="flex items-center gap-2 cursor-pointer pt-1 font-medium text-[#f7d6cc]">
                  <input
                    type="checkbox"
                    checked={acknowledgedRisks}
                    onChange={(e) => setAcknowledgedRisks(e.target.checked)}
                    className="accent-[#e5aa95]"
                  />
                  <span>我已核对以上文件与风险说明，确认执行所选恢复操作</span>
                </label>
              </div>
            )}
          </>
        )}
      </div>
    </WorkspaceDialog>
  );
};
