// Group adjacent releases with the same signature. The UI retains per-release evidence.
// Input is a catalog of consecutive official releases in display order.
export function equalReleaseRanges(releases: readonly string[], signature: (mc: string) => string): string[][] {
  const ranges: string[][] = [];
  let previous: string | undefined;
  for (const mc of releases) {
    const current = signature(mc);
    if (ranges.length && current === previous) ranges[ranges.length - 1].push(mc);
    else ranges.push([mc]);
    previous = current;
  }
  return ranges.filter(range => range.length > 1);
}
