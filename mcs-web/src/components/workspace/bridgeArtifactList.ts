// Bridge manifests use dotted releases (missing segments are zero), not semver.
function compareRelease(a: string, b: string): number | undefined {
  const segments = (v: string) => /^v?\d+(\.\d+)*$/.test(v) ? v.replace(/^v/, '').split('.').map(BigInt) : null;
  const left = segments(a), right = segments(b);
  if (!left || !right) return undefined;
  for (let i = 0; i < Math.max(left.length, right.length); i++) {
    const x = left[i] ?? 0, y = right[i] ?? 0;
    if (x < y) return -1;
    if (x > y) return 1;
  }
  return 0;
}

function matchesMc(spec: string, mc: string) {
  return spec.trim().split(/\s+/).every(token => {
    const match = /^(>=|<=|>|<|=)?(v?\d+(?:\.\d+)*)$/.exec(token);
    if (!match) return false;
    const order = compareRelease(mc, match[2]);
    if (order === undefined) return false;
    switch (match[1]) {
      case '>=': return order >= 0;
      case '<=': return order <= 0;
      case '>': return order > 0;
      case '<': return order < 0;
      default: return order === 0;
    }
  });
}

export function groupBridgeArtifacts<T extends { mc_versions: string[]; bridge_version: string; artifact_id: string }>(artifacts: T[], mc: string) {
  const current: T[] = [], other: T[] = [];
  for (const artifact of artifacts) {
    (artifact.mc_versions.some(spec => matchesMc(spec, mc.trim())) ? current : other).push(artifact);
  }
  const newestFirst = (a: T, b: T) => (compareRelease(b.bridge_version, a.bridge_version) ?? b.bridge_version.localeCompare(a.bridge_version)) || a.artifact_id.localeCompare(b.artifact_id);
  return { current: current.sort(newestFirst), other: other.sort(newestFirst) };
}
