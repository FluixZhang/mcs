import type { Directory, FileEntry, MutationOutcome } from './api';

export type LeaveGuard = (next: () => void) => boolean;

export type FileOperation = {
  kind: 'file' | 'directory' | 'upload' | 'delete' | 'rename' | 'move';
  entry?: FileEntry;
  parent: Directory;
};

export type OperationOutcomeState = {
  outcome: MutationOutcome;
  destination: string;
  unknown?: boolean;
};

export const sizeLabel = (size?: number) =>
  typeof size !== 'number' || !Number.isFinite(size)
    ? '—'
    : size < 1024
      ? `${size} B`
      : size < 1048576
        ? `${(size / 1024).toFixed(1)} KB`
        : `${(size / 1048576).toFixed(1)} MB`;

export const isDirectory = (entry: FileEntry) => entry.kind === 'directory';

export const UNKNOWN_MUTATION_WARNING = '请求已发出，但提交结果未知，请核对；请勿重复提交';
