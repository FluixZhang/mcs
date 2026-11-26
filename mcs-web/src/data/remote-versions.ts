// 服务端版本元数据接口客户端（后端是唯一口径，不再进行浏览器直连上游降级）
import type {
  McPolicySummary,
  McSupportTier,
  McVersionPolicyEvaluation,
} from '../utils/mc-version-policy';

export interface RemoteGameVersion {
  id: string;
  type: 'release' | 'snapshot' | string;
  url: string;
  recommendedJava?: number;
  supported?: boolean;
  support_tier?: McSupportTier;
  bridge_supported?: boolean;
}

export interface OfficialMcVersionsResponse {
  items: RemoteGameVersion[];
  policy?: McPolicySummary;
  historical_count?: number;
}

export type VersionChannel = 'release' | 'preview' | 'unknown';

export interface ServerMcItem {
  version: string;
  release_time?: string | null;
  release_time_utc?: number | null;
  raw_type?: string | null;
  channel: VersionChannel;
  nonstandard: boolean;
  reason: string;
  java_major?: number | null;
  java_source: 'mojang' | 'rule_fallback' | 'unknown' | string;
  has_server_download: boolean;
  detail_status: string;
  mojang_detail_url?: string | null;
  supported?: boolean;
  support_tier?: McSupportTier;
  bridge_supported?: boolean;
  unsupported_reason?: string | null;
}

export interface ServerMcPage {
  generation: number;
  total: number;
  items: ServerMcItem[];
  next_cursor?: string | null;
  policy?: McPolicySummary;
  historical_count?: number;
}

export interface ServerLoaderItem {
  loader: 'forge' | 'neoforge' | 'fabric' | string;
  version: string;
  release_time?: string | null;
  release_time_utc?: number | null;
  raw_type?: string | null;
  official_stable?: boolean | null;
  recommended?: boolean | null;
  channel: VersionChannel;
  nonstandard: boolean;
  reason: string;
  installable: boolean;
  uninstallable_reason?: string | null;
}

export interface ServerLoadersMeta {
  mc_version: string;
  mc_release_time?: string | null;
  fabric_cutoff_utc?: string | null;
  fabric_delay_hours: number;
  excluded_missing_time_count: number;
  excluded_before_cutoff_count: number;
  fabric_answer_status?: string | null;
  mc_policy?: McVersionPolicyEvaluation;
}

export interface ServerLoadersPage {
  generation: number;
  answer_rev?: number | null;
  total: number;
  items: ServerLoaderItem[];
  next_cursor?: string | null;
  meta: ServerLoadersMeta;
}

export class ServerVersionApiError extends Error {
  status: number;
  code: string;

  constructor(status: number, code: string, message: string) {
    super(message);
    this.name = 'ServerVersionApiError';
    this.status = status;
    this.code = code;
  }
}

async function parseError(res: Response, fallback: string): Promise<ServerVersionApiError> {
  const body = await res.json().catch(() => null);
  const code = typeof body?.error === 'string' ? body.error : `http_${res.status}`;
  const msg = typeof body?.message === 'string' && body.message.trim() ? body.message.trim() : fallback;
  return new ServerVersionApiError(res.status, code, msg);
}

/**
 * 新版 Minecraft 列表查询（后端过滤、排序与游标分页）。
 */
export async function fetchServerMcVersions(options: {
  releaseOnly?: boolean;
  includeHistorical?: boolean;
  limit?: number;
  cursor?: string | null;
  signal?: AbortSignal;
} = {}): Promise<ServerMcPage> {
  const params = new URLSearchParams();
  params.set('release_only', String(options.releaseOnly ?? true));
  params.set('include_historical', String(options.includeHistorical ?? false));
  if (options.limit != null) params.set('limit', String(options.limit));
  if (options.cursor) params.set('cursor', options.cursor);

  const res = await fetch(`/api/server-versions/minecraft?${params.toString()}`, {
    credentials: 'include',
    cache: 'no-store',
    signal: options.signal,
  });
  if (!res.ok) {
    throw await parseError(res, `读取 Minecraft 版本目录失败（HTTP ${res.status}）`);
  }
  const data = (await res.json()) as ServerMcPage;
  if (!data || !Array.isArray(data.items)) {
    throw new ServerVersionApiError(502, 'invalid_payload', '后端返回的 Minecraft 版本目录格式无效');
  }
  return data;
}

/**
 * 新版 Loader 候选查询（必须提供 mc；后端执行精确依赖、Fabric 120h 截止与正式版过滤）。
 */
export async function fetchServerLoaderVersions(options: {
  mc: string;
  loader?: 'forge' | 'neoforge' | 'fabric';
  releaseOnly?: boolean;
  limit?: number;
  cursor?: string | null;
  signal?: AbortSignal;
}): Promise<ServerLoadersPage> {
  const mc = options.mc.trim();
  if (!mc) {
    throw new ServerVersionApiError(400, 'invalid_request', '请先选择 Minecraft 版本');
  }
  const params = new URLSearchParams();
  params.set('mc', mc);
  if (options.loader) params.set('loader', options.loader);
  params.set('release_only', String(options.releaseOnly ?? true));
  if (options.limit != null) params.set('limit', String(options.limit));
  if (options.cursor) params.set('cursor', options.cursor);

  const res = await fetch(`/api/server-versions/loaders?${params.toString()}`, {
    credentials: 'include',
    cache: 'no-store',
    signal: options.signal,
  });
  if (!res.ok) {
    throw await parseError(res, `读取 Loader 版本列表失败（HTTP ${res.status}）`);
  }
  const data = (await res.json()) as ServerLoadersPage;
  if (!data || !Array.isArray(data.items)) {
    throw new ServerVersionApiError(502, 'invalid_payload', '后端返回的 Loader 列表格式无效');
  }
  return data;
}

const recommendedJavaCache: Record<string, number> = {};

// 兼容 ModpackPicker 等调用方：仅调用后端 `/api/mc/versions`，支持返回数组或带 policy 元数据的对象。
export async function fetchOfficialMcVersionsWithMeta(options: {
  includeHistorical?: boolean;
  signal?: AbortSignal;
} = {}): Promise<OfficialMcVersionsResponse> {
  try {
    const params = new URLSearchParams();
    params.set('include_historical', String(options.includeHistorical ?? false));
    const res = await fetch(`/api/mc/versions?${params.toString()}`, {
      credentials: 'include',
      signal: options.signal,
    });
    if (!res.ok) return { items: [] };
    const data = await res.json();
    if (Array.isArray(data)) {
      return { items: data as RemoteGameVersion[] };
    }
    if (data && typeof data === 'object') {
      const record = data as Record<string, unknown>;
      const rawItems = Array.isArray(record.items)
        ? record.items
        : Array.isArray(record.versions)
          ? record.versions
          : [];
      return {
        items: rawItems as RemoteGameVersion[],
        policy: record.policy as McPolicySummary | undefined,
        historical_count:
          typeof record.historical_count === 'number' && Number.isFinite(record.historical_count)
            ? record.historical_count
            : undefined,
      };
    }
    return { items: [] };
  } catch {
    return { items: [] };
  }
}

export async function fetchOfficialMcVersions(
  signal?: AbortSignal,
  options?: { includeHistorical?: boolean },
): Promise<RemoteGameVersion[]> {
  const { items } = await fetchOfficialMcVersionsWithMeta({
    includeHistorical: options?.includeHistorical ?? false,
    signal,
  });
  return items;
}

// 从后端接口 GET /api/mc/versions/:id/java 获取该 MC 版本对应的 Java 主版本。
export async function fetchRecommendedJava(versionId: string, signal?: AbortSignal): Promise<number | undefined> {
  if (!versionId) return undefined;
  if (recommendedJavaCache[versionId] !== undefined) {
    return recommendedJavaCache[versionId];
  }

  try {
    const res = await fetch(`/api/mc/versions/${encodeURIComponent(versionId)}/java`, {
      credentials: 'include',
      signal,
    });
    if (!res.ok) return undefined;
    const data = await res.json();
    const javaMajor = data?.java_major;
    if (typeof javaMajor === 'number' && Number.isFinite(javaMajor)) {
      recommendedJavaCache[versionId] = javaMajor;
      return javaMajor;
    }
    return undefined;
  } catch {
    return undefined;
  }
}

// 兼容调用方：仅走后端 `/api/loaders/:loader/:mcVersion`，不再直连上游。
export async function fetchLoaderVersions(
  loader: 'neoforge' | 'forge' | 'fabric',
  mcVersion: string,
  signal?: AbortSignal,
): Promise<string[]> {
  if (!mcVersion) return [];
  const res = await fetch(`/api/loaders/${loader}/${encodeURIComponent(mcVersion)}`, {
    credentials: 'include',
    signal,
  });
  if (!res.ok) {
    throw await parseError(res, `读取 ${loader} 版本列表失败（HTTP ${res.status}）`);
  }
  const list = await res.json();
  if (!Array.isArray(list)) {
    throw new ServerVersionApiError(502, 'invalid_payload', 'Loader 列表格式无效');
  }
  return list;
}
