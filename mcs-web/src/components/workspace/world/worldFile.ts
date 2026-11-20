import type { FileEntry } from '../files/api';

/** Generic NBT availability is a size check, not a format association (even text files can pass it). */
export function hasWorldNbt(entry?: FileEntry): boolean {
  return (
    !!entry &&
    entry.kind === 'file' &&
    !!entry.revision &&
    entry.default_viewer === 'nbt' &&
    entry.viewers?.some((v) => v.id === 'nbt' && v.available) === true
  );
}
