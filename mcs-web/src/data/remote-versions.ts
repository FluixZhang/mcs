// 官方源实时获取版本与元数据

export interface RemoteGameVersion {
  id: string;
  type: 'release' | 'snapshot';
  url: string;
  recommendedJava?: number;
}

const recommendedJavaCache: Record<string, number> = {};

// 1. 从 Mojang 官方 LauncherMeta 实时拉取所有 Minecraft 正式发行版列表
export async function fetchOfficialMcVersions(): Promise<RemoteGameVersion[]> {
  try {
    // 优先调用后端实时代理接口 /api/mc/versions，避免前端直接外网跨域或网络差异
    try {
      const res = await fetch('/api/mc/versions');
      if (res.ok) {
        const data = await res.json();
        if (Array.isArray(data) && data.length > 0) return data;
      }
    } catch (_) {}

    // 降级前端直连
    const fallbackRes = await fetch('https://piston-meta.mojang.com/mc/game/version_manifest_v2.json');
    if (fallbackRes.ok) {
      const data = await fallbackRes.json();
      return (data.versions || [])
        .filter((v: any) => v.type === 'release')
        .map((v: any) => ({ id: v.id, type: v.type, url: v.url }));
    }
    throw new Error('All manifest endpoints failed');
  } catch (e) {
    console.error('Failed to fetch official Minecraft versions from backend /api/mc/versions:', e);
    // 严禁写死伪数据，抛出异常或返回空数组由调用方提示加载失败
    return [];
  }
}

// 2. 从后端接口 GET /api/mc/versions/:id/java 获取该 MC 版本对应的 Java 主版本。
// 后端是唯一来源：接口返回 { mc_version, java_major, source }；
// 失败或 404 时返回 undefined，绝不使用本地规则猜测或保底。
export async function fetchRecommendedJava(versionId: string): Promise<number | undefined> {
  if (!versionId) return undefined;
  if (recommendedJavaCache[versionId] !== undefined) {
    return recommendedJavaCache[versionId];
  }

  try {
    const res = await fetch(`/api/mc/versions/${encodeURIComponent(versionId)}/java`);
    if (!res.ok) return undefined; // 404 / 5xx：后端无此版本信息，前端不得推断
    const data = await res.json();
    const javaMajor = data?.java_major;
    if (typeof javaMajor === 'number' && Number.isFinite(javaMajor)) {
      recommendedJavaCache[versionId] = javaMajor;
      return javaMajor;
    }
    return undefined;
  } catch (e) {
    console.warn(`Failed to fetch recommended Java for MC ${versionId} from backend:`, e);
    return undefined;
  }
}

// 3. 统一拉取特定 Loader 在指定 MC 版本下的官方适配版本列表
// 优先调用后端代理接口 /api/loaders/:loader/:mcVersion（避开跨域与请求头限制）
export async function fetchLoaderVersions(loader: 'neoforge' | 'forge' | 'fabric', mcVersion: string): Promise<string[]> {
  if (!mcVersion) return [];

  try {
    const res = await fetch(`/api/loaders/${loader}/${encodeURIComponent(mcVersion)}`);
    if (res.ok) {
      const list = await res.json();
      if (Array.isArray(list)) return list;
    }
  } catch (e) {
    console.warn(`Backend loader API failed for ${loader}/${mcVersion}, fallback to direct endpoints:`, e);
  }

  // 前端直接网络降级路径
  if (loader === 'fabric') {
    try {
      const res = await fetch(`https://meta.fabricmc.net/v2/versions/loader/${mcVersion}`);
      if (res.ok) {
        const items = await res.json();
        return (items || []).map((it: any) => it.loader?.version).filter(Boolean);
      }
    } catch (e) {
      console.warn('Direct Fabric meta fetch failed:', e);
    }
  } else if (loader === 'neoforge') {
    try {
      const res = await fetch('https://maven.neoforged.net/releases/net/neoforged/neoforge/maven-metadata.xml');
      if (res.ok) {
        const text = await res.text();
        const parser = new DOMParser();
        const xmlDoc = parser.parseFromString(text, 'text/xml');
        const nodes = xmlDoc.getElementsByTagName('version');
        const all: string[] = [];
        for (let i = 0; i < nodes.length; i++) {
          const v = nodes[i].textContent;
          if (v) all.push(v);
        }
        const parts = mcVersion.split('.').map(p => parseInt(p, 10) || 0);
        const minor = parts[1] || 0;
        const patch = parts[2] || 0;
        if (minor === 20 && patch === 1) {
          return all.filter(v => v.startsWith('20.1.') || v.startsWith('47.1.')).reverse();
        } else if (minor >= 20) {
          return all.filter(v => v.startsWith(`${minor}.${patch}.`)).reverse();
        }
      }
    } catch (e) {
      console.warn('Direct NeoForge maven fetch failed:', e);
    }
  }

  return [];
}
