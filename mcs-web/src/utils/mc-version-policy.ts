/**
 * Centralized application-layer Minecraft version policy (>= 1.20 and 26.x+).
 *
 * Mirrors `mcs-backend/src/server_versions/policy.rs` so client fallbacks,
 * dropdown filtering, Bridge validation exclusion, and legacy instance hints
 * all share a single extensible rule source.
 */

export const MIN_SUPPORTED_MC_VERSION = '1.20';

export type McSupportTier = 'supported' | 'historical_unsupported';

export interface McPolicySummary {
  min_mc_version: string;
  supported_schemes: string[];
}

export interface McVersionPolicyEvaluation {
  supported: boolean;
  tier: McSupportTier;
  bridge_supported: boolean;
  validation_supported: boolean;
  min_supported_version: string;
  reason_code: string | null;
  reason: string | null;
}

export const DEFAULT_MC_POLICY_SUMMARY: McPolicySummary = {
  min_mc_version: MIN_SUPPORTED_MC_VERSION,
  supported_schemes: ['1.20+', '26.x+'],
};

export interface McVersionPolicyRule {
  id: string;
  scheme: string;
  matches: (segments: readonly number[]) => boolean;
}

/**
 * Extensible allowlist of numeric MC release schemes.
 * Add future versioning schemes or floor adjustments here.
 */
export const MC_VERSION_POLICY_RULES: readonly McVersionPolicyRule[] = [
  {
    id: 'classic_1_20_plus',
    scheme: '1.20+',
    matches: ([major, minor = 0]) => major === 1 && minor >= 20,
  },
  {
    id: 'mojang_year_26_plus',
    scheme: '26.x+',
    matches: ([major]) => major >= 26,
  },
];

const RELEASE_PATTERN = /^\d+(?:\.\d+)+$/;
const MAX_VERSION_LEN = 32;

/** True only for canonical numeric dotted Minecraft releases (e.g. `1.20.2`, `1.21`, `26.1.2`). */
export function isReleaseMcVersion(v: string): boolean {
  const trimmed = v.trim();
  return trimmed.length > 0 && trimmed.length <= MAX_VERSION_LEN && RELEASE_PATTERN.test(trimmed);
}

/** Parse dotted numeric segments for release versions; returns null for non-release strings. */
export function parseReleaseMcSegments(v: string): number[] | null {
  const trimmed = v.trim();
  if (!isReleaseMcVersion(trimmed)) return null;
  const parts = trimmed.split('.').map((seg) => Number(seg));
  if (parts.some((n) => !Number.isSafeInteger(n) || n < 0)) return null;
  return parts;
}

/**
 * Returns whether a Minecraft version is within the supported application floor
 * (`>= 1.20.2` or `26.x+`). Honors authoritative backend `serverSupported` when supplied.
 */
export function isSupportedMcVersion(v: string, serverSupported?: boolean): boolean {
  if (typeof serverSupported === 'boolean') return serverSupported;
  const segments = parseReleaseMcSegments(v);
  if (!segments) return false;
  return MC_VERSION_POLICY_RULES.some((rule) => rule.matches(segments));
}

/**
 * Evaluate full policy metadata for a Minecraft version, preferring authoritative
 * backend evaluation fields when provided.
 */
export function evaluateMcVersion(
  v: string,
  serverEval?: Partial<McVersionPolicyEvaluation> | null,
): McVersionPolicyEvaluation {
  if (serverEval && typeof serverEval.supported === 'boolean') {
    const supported = serverEval.supported;
    return {
      supported,
      tier: serverEval.tier ?? (supported ? 'supported' : 'historical_unsupported'),
      bridge_supported: serverEval.bridge_supported ?? supported,
      validation_supported: serverEval.validation_supported ?? (supported && isReleaseMcVersion(v)),
      min_supported_version: serverEval.min_supported_version ?? MIN_SUPPORTED_MC_VERSION,
      reason_code: serverEval.reason_code ?? (supported ? null : 'mc_below_min_supported'),
      reason:
        serverEval.reason ??
        (supported
          ? null
          : `MC ${v.trim() || '未知版本'} 低于 ${MIN_SUPPORTED_MC_VERSION}，不支持官方 Bridge 兼容验证`),
    };
  }

  const trimmed = v.trim();
  const isRelease = isReleaseMcVersion(trimmed);
  const supported = isSupportedMcVersion(trimmed);
  return {
    supported,
    tier: supported ? 'supported' : 'historical_unsupported',
    bridge_supported: supported,
    validation_supported: supported && isRelease,
    min_supported_version: MIN_SUPPORTED_MC_VERSION,
    reason_code: supported ? null : isRelease ? 'mc_below_min_supported' : 'non_release_mc_version',
    reason: supported
      ? null
      : isRelease
        ? `MC ${trimmed} 低于 ${MIN_SUPPORTED_MC_VERSION}，不支持官方 Bridge 兼容验证`
        : `MC ${trimmed || '未知版本'} 非受支持正式版（需 ${MIN_SUPPORTED_MC_VERSION}+ 或 26.x+）`,
  };
}

/**
 * Descending comparator for Minecraft version strings (newest first: `26.3 > 26.1.2 > 26.1 > 1.21.4 > 1.20.2 > 1.7.10`).
 * Numeric releases sort ahead of non-release strings; ties fall back deterministically.
 */
export function compareMcVersionsDesc(a: string, b: string): number {
  const pa = parseReleaseMcSegments(a);
  const pb = parseReleaseMcSegments(b);
  if (pa && pb) {
    const maxLen = Math.max(pa.length, pb.length);
    for (let i = 0; i < maxLen; i += 1) {
      const va = pa[i] ?? 0;
      const vb = pb[i] ?? 0;
      if (va !== vb) return vb - va;
    }
    if (pa.length !== pb.length) return pb.length - pa.length;
    return b.localeCompare(a, 'en', { numeric: true });
  }
  if (pa && !pb) return -1;
  if (!pa && pb) return 1;
  return b.localeCompare(a, 'en', { numeric: true });
}

/**
 * Splits a list of version items into `{ supported, historical }` while preserving
 * each item's original relative order.
 */
export function partitionMcVersions<T>(
  items: readonly T[],
  getVersion: (item: T) => string,
  getServerSupported?: (item: T) => boolean | undefined,
): { supported: T[]; historical: T[] } {
  const supported: T[] = [];
  const historical: T[] = [];
  for (const item of items) {
    const version = getVersion(item);
    const serverSupported = getServerSupported?.(item);
    if (isSupportedMcVersion(version, serverSupported)) {
      supported.push(item);
    } else {
      historical.push(item);
    }
  }
  return { supported, historical };
}
