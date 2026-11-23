import type { ModpackItem } from '../../types/installer';

/** An upgrade only seeds a new installation; it never targets the source directory. */
export interface PackUpgrade {
  pack: ModpackItem & { raw_id: string };
  sourceId: string;
  currentVersionId?: string | null;
  latestVersionId?: string;
}
