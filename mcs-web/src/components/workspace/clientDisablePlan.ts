export type DisablePreview = {
  report_id: string;
  requires_ack: boolean;
  unknown: string[];
  candidate_count: number;
  cascade_count: number;
  total_count: number;
  files: {
    file: string;
    reason: 'client_candidate' | 'mandatory_dependency';
    causes: { file: string; dependency: string }[];
  }[];
  confirmation_token: string;
};

// The backend commits to these fields along with the exact plan. Never infer
// that an omitted, malformed or contradictory risk summary means no risk.
export function hasRiskSummary(plan: DisablePreview): boolean {
  return !!plan && Array.isArray(plan.unknown) && plan.unknown.every(reason => typeof reason === 'string' && !!reason.trim()) &&
    plan.requires_ack === (plan.unknown.length > 0);
}

/** Never offer confirmation for an incomplete, unexplained or stale plan. */
export function matchesClientScope(plan: DisablePreview, reportId: string | undefined, roots: Set<string>, enabled: Set<string>): boolean {
  if (!hasRiskSummary(plan) || typeof plan.confirmation_token !== 'string' || !plan.confirmation_token.trim() || !reportId || plan.report_id !== reportId || !Array.isArray(plan.files)) return false;
  const planned = new Set(plan.files.map(item => item?.file));
  if (!roots.size || planned.size !== plan.files.length || plan.total_count !== planned.size ||
      plan.candidate_count !== roots.size || plan.cascade_count !== planned.size - roots.size) return false;
  for (const root of roots) if (!planned.has(root)) return false;
  return plan.files.every(item => item && enabled.has(item.file) && Array.isArray(item.causes) &&
    (roots.has(item.file) ? item.reason === 'client_candidate' : item.reason === 'mandatory_dependency' && item.causes.length > 0) &&
    item.causes.every(cause => cause && planned.has(cause.file) && typeof cause.dependency === 'string' && !!cause.dependency.trim()));
}
