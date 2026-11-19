import { useMemo } from 'react';
import { Check } from 'lucide-react';
import {
  computeGitDiff,
  MAX_DIFF_LINES,
  type GitDiffHunk,
  type GitDiffLine,
  type GitDiffResult,
} from './gitDiff.ts';

export interface GitDiffViewerProps {
  original: string;
  changed: string;
  originalTitle?: string;
  changedTitle?: string;
}

export function GitDiffViewer({
  original,
  changed,
  originalTitle = '目标现有',
  changedTitle = '传入新项',
}: GitDiffViewerProps) {
  const result: GitDiffResult = useMemo(
    () => computeGitDiff(original, changed),
    [original, changed],
  );

  if (result.identical) {
    return (
      <div
        className="file-git-diff-empty font-mono-code"
        data-testid="git-diff-identical"
      >
        <div className="flex items-center justify-center gap-2 text-[#89e589] font-semibold text-[13px] mb-1">
          <Check size={16} />
          <span>两边文本内容完全一致</span>
        </div>
        <div className="text-[#9eb094] text-[11.5px]">
          源文件与目标文件文本内容完全相同，无差异改动。
        </div>
      </div>
    );
  }

  return (
    <div
      className="file-git-diff-container font-mono-code text-[11.5px]"
      data-testid="git-diff-container"
    >
      <div className="file-git-diff-header">
        <div className="flex items-center gap-3">
          <span className="text-[#e2ebdc] font-semibold">
            {originalTitle} <span className="text-[#7c8f72]">vs</span> {changedTitle}
          </span>
          <span className="text-[#89e589] font-semibold">+{result.totalAdded}</span>
          <span className="text-[#ff8080] font-semibold">-{result.totalDeleted}</span>
        </div>
        {result.truncated && (
          <span className="text-[#e5c158] text-[11px]">
            仅比较前 {MAX_DIFF_LINES} 行。{result.hunks.length === 0 && '差异位于预览范围之外。'}
          </span>
        )}
      </div>

      <div className="file-git-diff-hunks mc-scrollbar">
        {result.hunks.map((hunk: GitDiffHunk, hunkIdx: number) => (
          <div key={hunkIdx} className="file-git-diff-hunk">
            <div className="file-git-diff-hunk-tag select-none">
              @@ -{hunk.oldStart},{hunk.oldCount} +{hunk.newStart},{hunk.newCount} @@
            </div>
            <table className="file-git-diff-table">
              <tbody>
                {hunk.lines.map((line: GitDiffLine, lineIdx: number) => {
                  const isAdd = line.type === 'added';
                  const isDel = line.type === 'deleted';
                  const rowClass = isAdd
                    ? 'file-git-diff-row-added'
                    : isDel
                    ? 'file-git-diff-row-deleted'
                    : 'file-git-diff-row-context';

                  return (
                    <tr key={lineIdx} className={rowClass}>
                      <td className="file-git-diff-num old-num">
                        {line.oldLineNumber ?? ''}
                      </td>
                      <td className="file-git-diff-num new-num">
                        {line.newLineNumber ?? ''}
                      </td>
                      <td className="file-git-diff-sign">
                        {isAdd ? '+' : isDel ? '-' : ' '}
                      </td>
                      <td className="file-git-diff-content">
                        {line.text || ' '}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        ))}
      </div>
    </div>
  );
}
