export interface GitDiffLine {
  type: 'context' | 'added' | 'deleted';
  text: string;
  oldLineNumber?: number;
  newLineNumber?: number;
}

export interface GitDiffHunk {
  oldStart: number;
  oldCount: number;
  newStart: number;
  newCount: number;
  lines: GitDiffLine[];
}

export interface GitDiffResult {
  identical: boolean;
  truncated: boolean;
  totalAdded: number;
  totalDeleted: number;
  hunks: GitDiffHunk[];
}

export const MAX_DIFF_LINES = 3000;
export const MAX_DIFF_EDITS = 1200;
export const CONTEXT_LINES = 3;

function splitLines(text: string): string[] {
  if (text === '') return [];
  return text.split(/\r?\n/);
}

/**
 * Standard Myers diff algorithm bounded by line count and maximum edit distance.
 * Preserves unchanged lines as context lines instead of marking entire spans as changed.
 */
export function computeGitDiff(
  originalText: string,
  changedText: string,
  options: { maxLines?: number; maxEdits?: number; context?: number } = {},
): GitDiffResult {
  const maxLines = options.maxLines ?? MAX_DIFF_LINES;
  const maxEdits = options.maxEdits ?? MAX_DIFF_EDITS;
  const context = options.context ?? CONTEXT_LINES;

  if (originalText === changedText) {
    return {
      identical: true,
      truncated: false,
      totalAdded: 0,
      totalDeleted: 0,
      hunks: [],
    };
  }

  let origLines = splitLines(originalText);
  let newLines = splitLines(changedText);
  let truncated = false;

  if (origLines.length > maxLines || newLines.length > maxLines) {
    origLines = origLines.slice(0, maxLines);
    newLines = newLines.slice(0, maxLines);
    truncated = true;
  }

  const n = origLines.length;
  const m = newLines.length;

  // Trim common prefix
  let prefix = 0;
  while (prefix < n && prefix < m && origLines[prefix] === newLines[prefix]) {
    prefix++;
  }

  // Trim common suffix
  let suffix = 0;
  while (
    suffix < n - prefix &&
    suffix < m - prefix &&
    origLines[n - suffix - 1] === newLines[m - suffix - 1]
  ) {
    suffix++;
  }

  const midA = origLines.slice(prefix, n - suffix);
  const midB = newLines.slice(prefix, m - suffix);
  const midN = midA.length;
  const midM = midB.length;

  interface EditStep {
    type: 'equal' | 'delete' | 'insert';
    aIndex: number;
    bIndex: number;
  }

  const editSteps: EditStep[] = [];

  // Prefix equals
  for (let i = 0; i < prefix; i++) {
    editSteps.push({ type: 'equal', aIndex: i, bIndex: i });
  }

  if (midN > 0 || midM > 0) {
    // Myers diff on the middle modified segment
    const maxD = Math.min(midN + midM, maxEdits);
    const offset = maxD;
    const v = new Int32Array(2 * maxD + 1);
    v.fill(-1);
    v[offset + 1] = 0;

    const trace: Int32Array[] = [];
    let reached = false;

    for (let d = 0; d <= maxD; d++) {
      const vCopy = new Int32Array(v);
      trace.push(vCopy);

      for (let k = -d; k <= d; k += 2) {
        let x: number;
        if (k === -d || (k !== d && v[offset + k - 1] < v[offset + k + 1])) {
          x = v[offset + k + 1];
        } else {
          x = v[offset + k - 1] + 1;
        }
        let y = x - k;

        while (x < midN && y < midM && midA[x] === midB[y]) {
          x++;
          y++;
        }

        v[offset + k] = x;

        if (x >= midN && y >= midM) {
          reached = true;
          break;
        }
      }

      if (reached) break;
    }

    if (reached) {
      // Backtrack
      const midEdits: EditStep[] = [];
      let x = midN;
      let y = midM;

      for (let d = trace.length - 1; d > 0; d--) {
        const vPrev = trace[d];
        const k = x - y;
        let prevK: number;

        if (k === -d || (k !== d && vPrev[offset + k - 1] < vPrev[offset + k + 1])) {
          prevK = k + 1;
        } else {
          prevK = k - 1;
        }

        const prevX = vPrev[offset + prevK];
        const prevY = prevX - prevK;

        while (x > prevX && y > prevY) {
          x--;
          y--;
          midEdits.push({ type: 'equal', aIndex: prefix + x, bIndex: prefix + y });
        }

        if (d > 0) {
          if (x === prevX) {
            y--;
            midEdits.push({ type: 'insert', aIndex: prefix + x, bIndex: prefix + y });
          } else {
            x--;
            midEdits.push({ type: 'delete', aIndex: prefix + x, bIndex: prefix + y });
          }
        }
      }

      while (x > 0 && y > 0) {
        x--;
        y--;
        midEdits.push({ type: 'equal', aIndex: prefix + x, bIndex: prefix + y });
      }

      midEdits.reverse();
      editSteps.push(...midEdits);
    } else {
      // Exceeded max edits boundary: treat middle segment as replacement
      for (let i = 0; i < midN; i++) {
        editSteps.push({ type: 'delete', aIndex: prefix + i, bIndex: prefix });
      }
      for (let j = 0; j < midM; j++) {
        editSteps.push({ type: 'insert', aIndex: prefix + midN, bIndex: prefix + j });
      }
    }
  }

  // Suffix equals
  for (let s = 0; s < suffix; s++) {
    const aIdx = n - suffix + s;
    const bIdx = m - suffix + s;
    editSteps.push({ type: 'equal', aIndex: aIdx, bIndex: bIdx });
  }

  // Convert steps to GitDiffLine array
  const diffLines: GitDiffLine[] = [];
  let totalAdded = 0;
  let totalDeleted = 0;

  for (const step of editSteps) {
    if (step.type === 'equal') {
      diffLines.push({
        type: 'context',
        text: origLines[step.aIndex],
        oldLineNumber: step.aIndex + 1,
        newLineNumber: step.bIndex + 1,
      });
    } else if (step.type === 'delete') {
      totalDeleted++;
      diffLines.push({
        type: 'deleted',
        text: origLines[step.aIndex],
        oldLineNumber: step.aIndex + 1,
      });
    } else if (step.type === 'insert') {
      totalAdded++;
      diffLines.push({
        type: 'added',
        text: newLines[step.bIndex],
        newLineNumber: step.bIndex + 1,
      });
    }
  }

  // Group diffLines into hunks with context
  const hunks: GitDiffHunk[] = [];
  const changeIndices: number[] = [];

  for (let i = 0; i < diffLines.length; i++) {
    if (diffLines[i].type !== 'context') {
      changeIndices.push(i);
    }
  }

  if (changeIndices.length === 0) {
    return {
      identical: !truncated,
      truncated,
      totalAdded: 0,
      totalDeleted: 0,
      hunks: [],
    };
  }

  // Identify hunk ranges
  interface Range {
    start: number;
    end: number;
  }
  const ranges: Range[] = [];
  let currentRange: Range = {
    start: Math.max(0, changeIndices[0] - context),
    end: Math.min(diffLines.length - 1, changeIndices[0] + context),
  };

  for (let c = 1; c < changeIndices.length; c++) {
    const idx = changeIndices[c];
    const rangeStart = Math.max(0, idx - context);
    const rangeEnd = Math.min(diffLines.length - 1, idx + context);

    if (rangeStart <= currentRange.end + 1) {
      currentRange.end = Math.max(currentRange.end, rangeEnd);
    } else {
      ranges.push(currentRange);
      currentRange = { start: rangeStart, end: rangeEnd };
    }
  }
  ranges.push(currentRange);

  for (const range of ranges) {
    const lines = diffLines.slice(range.start, range.end + 1);
    let oldStart = 0;
    let oldCount = 0;
    let newStart = 0;
    let newCount = 0;

    for (const line of lines) {
      if (line.type === 'context') {
        if (!oldStart) oldStart = line.oldLineNumber!;
        if (!newStart) newStart = line.newLineNumber!;
        oldCount++;
        newCount++;
      } else if (line.type === 'deleted') {
        if (!oldStart) oldStart = line.oldLineNumber!;
        oldCount++;
      } else if (line.type === 'added') {
        if (!newStart) newStart = line.newLineNumber!;
        newCount++;
      }
    }

    hunks.push({
      oldStart: oldStart || (n === 0 ? 0 : 1),
      oldCount,
      newStart: newStart || (m === 0 ? 0 : 1),
      newCount,
      lines,
    });
  }

  return {
    identical: false,
    truncated,
    totalAdded,
    totalDeleted,
    hunks,
  };
}

