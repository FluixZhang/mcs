import React, { useMemo } from 'react';
import { AlertCircle, CheckCircle2, Loader2 } from 'lucide-react';
import type { BatchView, SelectionItem, IssueView, AcquisitionFile } from './batchTypes';

/** Only suppress a duplicate action alert when the selection body actually displays it. */
export function selectionShowsIssue(batch: BatchView | null, message: string): boolean {
  if (batch?.phase !== 'selection_ready') return false;
  return batch.issues.some(issue => issue.message === message && (issue.item_ids.length
    ? batch.items.some(item => issue.item_ids.includes(item.item_id))
    : issue.severity === 'blocker'));
}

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

    const referenceId = item.project_id || item.declared_version_id;
    const metadataHint = item.metadata_state === 'failed'
      ? `依赖信息解析失败${referenceId ? `（${item.project_id ? '项目' : '版本'} ${referenceId}）` : ''}`
      : item.role === 'optional' && !item.selected && item.metadata_state === 'unresolved'
        ? '勾选后将解析此依赖的版本和文件。' : null;
    // Priority 1: Trusted item name from backend
    if (item.name && item.name.trim().length > 0) {
      return {
        displayName: item.name.trim(),
        subInfo: fileLabel ?? metadataHint,
      };
    }

    // Priority 2: Filename from batch.files
    if (matchedFile?.filename) {
      return {
        displayName: matchedFile.filename,
        subInfo: matchedFile.expected_size ? `${(matchedFile.expected_size / 1048576).toFixed(2)} MiB` : null,
      };
    }

    // Unselected dependencies may only have a declared reference, not a resolved identity.
    const provider = item.identity?.provider ?? rootItem?.identity?.provider;
    const project = item.identity?.project_id || item.project_id;
    const version = item.identity?.version_id || item.declared_version_id;
    const platform = provider === 'curseforge' ? 'CurseForge ' : provider === 'modrinth' ? 'Modrinth ' : '';
    const projectLabel = project ? `项目 ${provider === 'curseforge' ? '#' : ''}${project}` : '';
    const versionLabel = version ? (provider === 'curseforge' ? `文件 #${version}` : `版本 ${version}`) : '';
    const reference = projectLabel && versionLabel ? `${projectLabel}（${versionLabel}）` : projectLabel || versionLabel;
    return {
      displayName: reference ? `${platform}${reference}` : '名称待确认',
      subInfo: metadataHint,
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
            <span>暂时无法下载</span>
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
            <span>服务器环境不兼容</span>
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
              <span className="font-pixel text-sm text-[#e5c158] break-words">
                {rootInfo.displayName}
              </span>
            </div>
            <span className="border border-[#446b33] bg-[#1e2e17] px-2 py-0.5 text-[10px] text-[#9bd983] shrink-0 font-medium">
              主模组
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
      {requiredItems.length > 0 && <div className="space-y-2.5">
        <div className="flex items-center justify-between text-xs font-bold text-[#cad8c2] border-b border-[#2b3b23] pb-1.5">
          <span>必需前置 ({requiredItems.length} 项)</span>
          <span className="text-[10px] text-[#8e9988] font-normal">
            随主模组一起安装
          </span>
        </div>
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
                      .map(id => itemsById.get(id))
                      .map(parent => parent ? resolveItemInfo(parent).displayName : '其他模组');
                    return (
                      <div className="text-[10px] text-[#718465] pl-6">
                        {parentNames.join('、')} 需要此模组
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
      </div>}

      {/* Optional Dependencies */}
      {optionalItems.length > 0 && <div className="space-y-2.5">
        <div className="flex items-center justify-between text-xs font-bold text-[#cad8c2] border-b border-[#2b3b23] pb-1.5">
          <span>可选模组 ({optionalItems.length} 项)</span>
          <span className="text-[10px] text-[#8e9988] font-normal">
            按需勾选，所需前置会一起选中
          </span>
        </div>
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
                          其他模组需要
                        </span>
                      )}
                      <span className="border border-[#33566b] bg-[#162732] px-1.5 py-0.2 text-[10px] text-[#86c5e8]">
                        可选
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
      </div>}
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
  const alreadyMatchedCount = useMemo(
    () => selectedItems.filter(i => i.installed_state === 'verified_cached_match' || i.needs_acquisition === false).length,
    [selectedItems]
  );
  const needDownloadCount = Math.max(0, selectedItems.length - alreadyMatchedCount);
  const canAcquire = batch.capabilities.can_acquire && !isSubmitting;

  return (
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
              {needDownloadCount > 0 ? `开始下载 (${needDownloadCount} 项)` : '检查文件'}
            </>
          )}
        </button>
  );
}
