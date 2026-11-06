// 整合包与通用安装数据模型

export type InstallTargetType = 'modpack' | 'vanilla' | 'neoforge' | 'forge' | 'fabric' | 'paper';

export type ModpackSourceProvider = 'modrinth' | 'curseforge' | 'local';

export interface ModpackItem {
  id: string;
  provider: ModpackSourceProvider;
  slug: string;
  name: string;
  summary: string;
  iconUrl?: string;
  downloadCount: number;
  gameVersions: string[];
  loaders: string[];
  authors?: string[];
  serverPackKind?: 'standalone' | 'linked' | 'client_manifest';
}

export interface ModpackVersionItem {
  versionId: string;
  versionName: string;
  versionNumber: string;
  channel: 'release' | 'beta' | 'alpha';
  gameVersions: string[];
  loaders: string[];
  publishedAt: string;
  downloadUrl?: string;
  isDownloadRestricted?: boolean;
  filename: string;
  sizeBytes: number;
  isServerPack: boolean;
}

export interface BaseServerVersionMeta {
  mcVersion: string;
  recommendedJava: number;
  releaseType: 'release' | 'snapshot';
  loaders: {
    neoforge?: string[];
    forge?: string[];
    fabric?: string[];
    paper?: string[];
  };
}


export interface InstallPipelineStep {
  id: string;
  title: string;
  status: 'pending' | 'running' | 'success' | 'failed' | 'blocked';
  message?: string;
}

export interface InstallEventLog {
  timestamp: string;
  stage: string;
  level: 'INFO' | 'WARN' | 'ERROR';
  message: string;
  isCacheHit?: boolean;
}
