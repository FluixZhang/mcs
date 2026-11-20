import React, { useMemo } from 'react';
import { AlertCircle, CheckCircle2, Loader2 } from 'lucide-react';
import type { BatchView, SelectionItem, IssueView, AcquisitionFile } from './batchTypes';

interface BatchSelectionStageProps {
  batch: BatchView;
  onToggleOptional: (optionalIds: string[]) => void;
  isSubmitting: boolean;
}

export const BatchSelectionStage: React.FC<BatchSelectionStageProps> = ({
  batch,
  onToggleOptional,
  isSubmitting,
}) => {
  const rootItem = useMemo(() => batch.items.find(i => i.role === 'root'), [batch.items]);
  const requiredItems = useMemo(() => batch.items.filter(i => i.role === 'required'), [batch.items]);
  const optionalItems = useMemo(() => batch.items.filter(i => i.role === 'optional'), [batch.items]);

  const itemsById = useMemo(() => {
    const map = new Map<string, SelectionItem>();
    for (const item of batch.items) {
      map.set(item.item_id, item);
    }
    return map;
  }, [batch.items]);

  const filesByFileId = useMemo(() => {
    const map = new Map<string, AcquisitionFile>();
    for (const f of batch.files) {
      map.set(f.file_id, f);
    }
    return map;
  }, [batch.files]);

  // Index issues by item_id
  const issuesByItem = useMemo(() => {
    const map = new Map<string, IssueView[]>();
    for (const issue of batch.issues) {
      for (const id of issue.item_ids) {
        const list = map.get(id) || [];
        list.push(issue);
        map.set(id, list);
      }
    }
    return map;
  }, [batch.issues]);

  const globalBlockers = useMemo(
    () => batch.issues.filter(i => i.severity === 'blocker' && i.item_ids.length === 0),
    [batch.issues]
  );

  // Friendly name and file info resolution without exposing raw internal UUIDs
  const resolveItemInfo = (item: SelectionItem): { displayName: string; subInfo: string | null } => {
    const matchedFile = item.file_id ? filesByFileId.get(item.file_id) : undefined;
    const fileLabel = matchedFile
      ? `${matchedFile.filename}${matchedFile.expected_size ? ` · ${(matchedFile.expected_size / 1048576).toFixed(2)} MiB` : ''}`
      : null;

    // Priority 1: Trusted item name from backend
    if (item.name && item.name.trim().length > 0) {
      return {
        displayName: item.name.trim(),
        subInfo: fileLabel,
      };
    }

    // Priority 2: Filename from batch.files
    if (matchedFile?.filename) {
      return {
        displayName: matchedFile.filename,
        subInfo: matchedFile.expected_size ? `${(matchedFile.expected_size / 1048576).toFixed(2)} MiB` : null,
      };
    }

    // Priority 3: Platform project reference if identity exists
    if (item.identity) {
      const p = item.identity.provider;
      const pid = item.identity.project_id;
      const vid = item.identity.version_id;
      if (p === 'curseforge') {
        const title = vid ? `CurseForge 项目 #${pid}（文件 #${vid}）` : `CurseForge 项目 #${pid}`;
        return { displayName: title, subInfo: fileLabel || '（暂无名称）' };
      }
      if (p === 'modrinth') {
        const title = vid ? `Modrinth 项目 ${pid}（版本 ${vid}）` : `Modrinth 项目 ${pid}`;
        return { displayName: title, subInfo: fileLabel || '（暂无名称）' };
      }
    }

    // Priority 4: Neutral fallback (never display raw internal UUID)
    return {
      displayName: '待解析依赖',
      subInfo: fileLabel,
    };
  };

  const handleOptionalChange = (itemId: string, checked: boolean) => {
    if (isSubmitting || !batch.capabilities.can_select) return;
    const currentOptionalSelected = new Set(
      batch.items.filter(i => i.role !== 'root' && i.user_selected).map(i => i.item_id)
    );
    if (checked) {
      currentOptionalSelected.add(itemId);
    } else {
      currentOptionalSelected.delete(itemId);
    }
    onToggleOptional(Array.from(currentOptionalSelected));
  };

  const rootInfo = rootItem ? resolveItemInfo(rootItem) : null;

  return (
    <div className="space-y-4 text-xs">
      {/* Global Blockers */}
      {globalBlockers.length > 0 && (
        <div role="alert" className="border-2 border-[#802f2f] bg-[#291414] p-3 text-[#f09c9c] space-y-1.5">
          <div className="flex items-center gap-2 font-bold text-[#f7adad]">
            <AlertCircle size={15} className="shrink-0" />
            <span>无法继续选择：存在环境或配置阻塞项</span>
          </div>
          <ul className="list-disc pl-5 space-y-0.5 text-[11px]">
            {globalBlockers.map((b, idx) => (
              <li key={idx}>{b.message}</li>
            ))}
          </ul>
        </div>
      )}

      {/* Actionable Environment Incompatibilities ONLY */}
      {batch.environment_checks.some(c => c.state === 'incompatible') && (
        <div role="alert" className="border-2 border-[#802f2f] bg-[#291414] p-3 text-[#f09c9c] space-y-1">
          <div className="flex items-center gap-1.5 font-bold text-sm text-[#f7adad]">
            <AlertCircle size={15} className="shrink-0" />
            <span>环境不兼容（阻断安装）：</span>
          </div>
          {batch.environment_checks
            .filter(c => c.state === 'incompatible')
            .map((c, idx) => (
              <div key={idx} className="text-[11px] pl-5">
                • {c.message}
              </div>
            ))}
        </div>
      )}

      {/* Target Mod Card */}
      {rootItem && rootInfo && (
        <div className="border-2 border-black bg-[#1d231b] p-3.5 space-y-2">
          <div className="flex items-center justify-between gap-3">
            <div className="flex items-center gap-2.5">
              <input
                type="checkbox"
                checked={true}
                disabled={true}
                aria-label="主模组已锁定勾选"
                className="accent-[#87cf69] cursor-not-allowed"
              />
              <span className="font-pixel text-sm text-[#e5c158] break-words">
                {rootInfo.displayName}
              </span>
            </div>
            <span className="border border-[#446b33] bg-[#1e2e17] px-2 py-0.5 text-[10px] text-[#9bd983] shrink-0 font-medium">
              主模组 · 锁定安装
            </span>
          </div>
          {rootInfo.subInfo && (
            <div className="font-mono-code text-[10px] text-[#8e9988]">
              {rootInfo.subInfo}
            </div>
          )}
          {/* Root item issues */}
          {issuesByItem.get(rootItem.item_id)?.map((issue, idx) => (
            <div
              key={idx}
              className={`p-2 border text-[11px] ${
                issue.severity === 'blocker'
                  ? 'border-[#802f2f] bg-[#291414] text-[#f09c9c]'
                  : 'border-[#685333] bg-[#2b251a] text-[#ebd29a]'
              }`}
            >
              {issue.message}
            </div>
          ))}
        </div>
      )}

      {/* Required Dependencies */}
      <div className="border-2 border-black bg-[#1a2017] p-3.5 space-y-2.5">
        <div className="flex items-center justify-between text-xs font-bold text-[#cad8c2] border-b border-[#2b3b23] pb-1.5">
          <span>必需依赖 ({requiredItems.length} 项)</span>
          <span className="text-[10px] text-[#8e9988] font-normal">
            这些依赖必须一并选中
          </span>
        </div>
        {requiredItems.length === 0 ? (
          <p className="text-[11px] text-[#8e9988] py-1">无必需前置依赖。</p>
        ) : (
          <div className="space-y-1.5">
            {requiredItems.map(item => {
              const issues = issuesByItem.get(item.item_id) || [];
              const depInfo = resolveItemInfo(item);
              return (
                <div
                  key={item.item_id}
                  className="flex flex-col gap-1 border border-[#2b3b23] bg-[#141812] p-2.5"
                >
                  <div className="flex items-center justify-between gap-2">
                    <div className="flex items-center gap-2 min-w-0">
                      <input
                        type="checkbox"
                        checked={true}
                        disabled={true}
                        aria-label="必需依赖已锁定勾选"
                        className="accent-[#87cf69] cursor-not-allowed"
                      />
                      <span className="font-medium text-[#cad8c2] truncate">
                        {depInfo.displayName}
                      </span>
                    </div>
                    <div className="flex items-center gap-2 shrink-0">
                      {item.installed_state === 'verified_cached_match' && (
                        <span className="border border-[#2e4d25] bg-[#142312] px-1.5 py-0.2 text-[10px] text-[#87cf69]">
                          本地已有
                        </span>
                      )}
                      <span className="border border-[#446b33] bg-[#1e2e17] px-1.5 py-0.2 text-[10px] text-[#9bd983]">
                        必需
                      </span>
                    </div>
                  </div>
                  {depInfo.subInfo && (
                    <div className="font-mono-code text-[10px] text-[#8e9988] pl-6">
                      {depInfo.subInfo}
                    </div>
                  )}
                  {item.locked_by.length > 0 && (() => {
                    const parentNames = item.locked_by
                      .map(id => itemsById.get(id)?.name || itemsById.get(id)?.file_id || id)
                      .filter(Boolean);
                    return (
                      <div className="text-[10px] text-[#718465] pl-6">
                        由 {parentNames.join('、')} 必需引用
                      </div>
                    );
                  })()}
                  {issues.map((issue, idx) => (
                    <div
                      key={idx}
                      className={`mt-1 p-1.5 border text-[10px] ${
                        issue.severity === 'blocker'
                          ? 'border-[#802f2f] bg-[#291414] text-[#f09c9c]'
                          : 'border-[#685333] bg-[#2b251a] text-[#ebd29a]'
                      }`}
                    >
                      {issue.message}
                    </div>
                  ))}
                </div>
              );
            })}
          </div>
        )}
      </div>

      {/* Optional Dependencies */}
      <div className="border-2 border-black bg-[#1a2017] p-3.5 space-y-2.5">
        <div className="flex items-center justify-between text-xs font-bold text-[#cad8c2] border-b border-[#2b3b23] pb-1.5">
          <span>可选推荐依赖 ({optionalItems.length} 项)</span>
          <span className="text-[10px] text-[#8e9988] font-normal">
            默认不勾选，可按需选装；勾选后其子必需依赖会自动闭包锁定
          </span>
        </div>
        {optionalItems.length === 0 ? (
          <p className="text-[11px] text-[#8e9988] py-1">无可选推荐依赖。</p>
        ) : (
          <div className="space-y-1.5">
            {optionalItems.map(item => {
              const issues = issuesByItem.get(item.item_id) || [];
              const isLockedByParent = item.locked && !item.user_selected;
              const optInfo = resolveItemInfo(item);
              return (
                <div
                  key={item.item_id}
                  className={`flex flex-col gap-1 border p-2.5 transition-colors ${
                    item.selected
                      ? 'border-[#38532f] bg-[#162113]'
                      : 'border-[#2b3b23] bg-[#141812]'
                  }`}
                >
                  <label className="flex items-center justify-between gap-2 cursor-pointer">
                    <div className="flex items-center gap-2 min-w-0">
                      <input
                        type="checkbox"
                        checked={item.selected}
                        disabled={item.locked || isSubmitting || !batch.capabilities.can_select}
                        onChange={e => handleOptionalChange(item.item_id, e.target.checked)}
                        className="accent-[#87cf69]"
                      />
                      <span className="font-medium text-[#cad8c2] truncate">
                        {optInfo.displayName}
                      </span>
                    </div>
                    <div className="flex items-center gap-2 shrink-0">
                      {isLockedByParent && (
                        <span className="border border-[#446b33] bg-[#1e2e17] px-1.5 py-0.2 text-[10px] text-[#9bd983]">
                          前置闭包锁定
                        </span>
                      )}
                      <span className="border border-[#33566b] bg-[#162732] px-1.5 py-0.2 text-[10px] text-[#86c5e8]">
                        可选推荐
                      </span>
                    </div>
                  </label>
                  {optInfo.subInfo && (
                    <div className="font-mono-code text-[10px] text-[#8e9988] pl-6">
                      {optInfo.subInfo}
                    </div>
                  )}
                  {issues.map((issue, idx) => (
                    <div
                      key={idx}
                      className={`mt-1 p-1.5 border text-[10px] ${
                        issue.severity === 'blocker'
                          ? 'border-[#802f2f] bg-[#291414] text-[#f09c9c]'
                          : 'border-[#685333] bg-[#2b251a] text-[#ebd29a]'
                      }`}
                    >
                      {issue.message}
                    </div>
                  ))}
                </div>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
};

/** Dialog-level acquisition action; keep optional-item controls in the selection body. */
export function BatchSelectionFooter({ batch, onConfirmAcquire, isSubmitting }: {
  batch: BatchView;
  onConfirmAcquire: () => void;
  isSubmitting: boolean;
}) {
  // Selection counts: distinguish new downloads from already-matched installed items
  const selectedItems = useMemo(() => batch.items.filter(i => i.selected), [batch.items]);
  const totalSelectedCount = selectedItems.length;
  const alreadyMatchedCount = useMemo(
    () => selectedItems.filter(i => i.installed_state === 'verified_cached_match' || i.needs_acquisition === false).length,
    [selectedItems]
  );
  const needDownloadCount = Math.max(0, totalSelectedCount - alreadyMatchedCount);
  const canAcquire = batch.capabilities.can_acquire && !isSubmitting;

  return (
      <div className="flex w-full flex-wrap items-center justify-between gap-3">
        <div className="text-[11px] text-[#8e9988]">
          已选拟安装：<span className="font-bold text-[#e5c158]">{totalSelectedCount}</span> 项
          {totalSelectedCount > 0 && (
            <span className="ml-2 font-mono-code text-[10px]">
              （需新增下载 <span className="text-[#87cf69]">{needDownloadCount}</span> 项
              {alreadyMatchedCount > 0 && ` · 本地已匹配 ${alreadyMatchedCount} 项无需下载`}）
            </span>
          )}
        </div>
        <button
          type="button"
          disabled={!canAcquire}
          onClick={onConfirmAcquire}
          className="ui-btn mc-btn mc-btn-green"
        >
          {isSubmitting ? (
            <>
              <Loader2 size={14} className="animate-spin" />
              正在提交选择…
            </>
          ) : (
            <>
              <CheckCircle2 size={14} />
              {needDownloadCount > 0 ? `确认选择并开始下载 (${needDownloadCount} 项)` : '确认选择并继续'}
            </>
          )}
        </button>
      </div>
  );
}
