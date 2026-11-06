import { ModpackItem, ModpackVersionItem, BaseServerVersionMeta } from '../types/installer';

// 常见 MC 版本与推荐 Java 及可用 Loader 规则库
export const MC_VERSIONS_META: BaseServerVersionMeta[] = [
  {
    mcVersion: '1.20.4',
    recommendedJava: 17,
    releaseType: 'release',
    loaders: {
      neoforge: ['20.4.237', '20.4.234', '20.4.190'],
      fabric: ['0.15.7', '0.15.6', '0.15.3'],
      paper: ['build-498', 'build-495', 'build-450'],
    }
  },
  {
    mcVersion: '1.20.1',
    recommendedJava: 17,
    releaseType: 'release',
    loaders: {
      forge: ['47.2.20', '47.2.0', '47.1.0'],
      neoforge: ['47.1.106', '47.1.84'],
      fabric: ['0.15.7', '0.14.25'],
      paper: ['build-196', 'build-190'],
    }
  },
  {
    mcVersion: '1.19.4',
    recommendedJava: 17,
    releaseType: 'release',
    loaders: {
      forge: ['45.2.0', '45.1.0'],
      fabric: ['0.14.24'],
      paper: ['build-550'],
    }
  },
  {
    mcVersion: '1.18.2',
    recommendedJava: 17,
    releaseType: 'release',
    loaders: {
      forge: ['40.2.14', '40.2.0'],
      fabric: ['0.14.24'],
      paper: ['build-388'],
    }
  },
  {
    mcVersion: '1.16.5',
    recommendedJava: 8,
    releaseType: 'release',
    loaders: {
      forge: ['36.2.39', '36.2.0'],
      fabric: ['0.14.21'],
      paper: ['build-794'],
    }
  },
  {
    mcVersion: '1.12.2',
    recommendedJava: 8,
    releaseType: 'release',
    loaders: {
      forge: ['14.23.5.2860', '14.23.5.2859', '14.23.5.2847'],
      paper: ['build-1618'],
    }
  },
  {
    mcVersion: '1.7.10',
    recommendedJava: 8,
    releaseType: 'release',
    loaders: {
      forge: ['10.13.4.1614', '10.13.4.1558'],
    }
  },
];

// 预设热门整合包示范数据 (符合 Modrinth & CurseForge 格式规范)
export const POPULAR_MODPACKS: ModpackItem[] = [
  {
    id: 'atm-9',
    provider: 'curseforge',
    slug: 'all-the-mods-9',
    name: 'All the Mods 9 - ATM9',
    summary: '最火爆的全能大型科技与魔法模组包，包含 GregTech、Applied Energistics 2、Create 及深度魔改任务线。',
    iconUrl: 'https://media.forgecdn.net/avatars/848/712/638258354782298718.png',
    downloadCount: 3820000,
    gameVersions: ['1.20.1'],
    loaders: ['neoforge', 'forge'],
    authors: ['ATMTeam'],
    serverPackKind: 'standalone',
  },
  {
    id: 'cobblemon-official',
    provider: 'modrinth',
    slug: 'cobblemon-official',
    name: 'Cobblemon Official Modpack',
    summary: '宝可梦开放世界生存！基于 Fabric 与 NeoForge，极致的原生 MC 风格建模与动作动画，开箱即玩的官方服务端包。',
    iconUrl: 'https://cdn.modrinth.com/data/lhGA9TYQ/2a4b862dff9dd380d32bb3eb13ffadcb24855938.png',
    downloadCount: 1640000,
    gameVersions: ['1.20.1'],
    loaders: ['fabric', 'neoforge'],
    authors: ['Cobblemon Mod Team'],
    serverPackKind: 'standalone',
  },
  {
    id: 'create-perfect-world',
    provider: 'curseforge',
    slug: 'create-perfect-world',
    name: 'Create: Perfect World',
    summary: '由知名主播 Dejojo 深度定制的机械动力纯享整合包，精炼的自动化科技体验，专为多人联机与低配置服务器优化。',
    iconUrl: 'https://media.forgecdn.net/avatars/906/115/638363715875225130.png',
    downloadCount: 920000,
    gameVersions: ['1.20.1'],
    loaders: ['forge'],
    authors: ['Dejojo'],
    serverPackKind: 'linked',
  },
  {
    id: 'better-mc-neoforge-1-20-4',
    provider: 'curseforge',
    slug: 'better-mc-neoforge',
    name: 'Better MC [NEOFORGE] - BMC4',
    summary: 'RPG 动作冒险体验！全新世界生成、数百个地牢与Boss、重制维度与技能系统，支持最新 NeoForge 20.4+。',
    iconUrl: 'https://media.forgecdn.net/avatars/880/381/638318260782381283.png',
    downloadCount: 1450000,
    gameVersions: ['1.20.4'],
    loaders: ['neoforge'],
    authors: ['SHXRKIE'],
    serverPackKind: 'standalone',
  },
  {
    id: 'fabulously-optimized',
    provider: 'modrinth',
    slug: 'fabulously-optimized',
    name: 'Fabulously Optimized',
    summary: '极致纯净性能优化整合包，完全替代 OptiFine，TPS/FPS 暴增且高度稳定。',
    iconUrl: 'https://cdn.modrinth.com/data/1KVo5zza/758c5a043db9968a35b0b00c3b8893d18e87ad62.png',
    downloadCount: 4200000,
    gameVersions: ['1.20.4', '1.20.1', '1.19.4'],
    loaders: ['fabric'],
    authors: ['RobotKoer'],
    serverPackKind: 'client_manifest',
  },
  {
    id: 'gt-new-horizons',
    provider: 'curseforge',
    slug: 'gt-new-horizons',
    name: 'GT New Horizons',
    summary: '传奇 1.7.10 硬核工业整合包，格雷科技5无尽魔改，历经数年打磨的究极工业长跑。',
    iconUrl: 'https://media.forgecdn.net/avatars/101/805/636322961817740266.png',
    downloadCount: 880000,
    gameVersions: ['1.7.10'],
    loaders: ['forge'],
    authors: ['DreamMasterXXL'],
    serverPackKind: 'standalone',
  }
];

export const DEMO_MODPACK_VERSIONS: Record<string, ModpackVersionItem[]> = {
  'atm-9': [
    {
      versionId: 'atm9-0.2.59',
      versionName: 'All the Mods 9 - v0.2.59',
      versionNumber: '0.2.59',
      channel: 'release',
      gameVersions: ['1.20.1'],
      loaders: ['neoforge'],
      publishedAt: '2024-03-20',
      filename: 'ATM9-Server-v0.2.59.zip',
      sizeBytes: 812000000,
      isServerPack: true,
      downloadUrl: 'https://mock.cf/atm9/server-0.2.59.zip',
    },
    {
      versionId: 'atm9-0.2.58',
      versionName: 'All the Mods 9 - v0.2.58',
      versionNumber: '0.2.58',
      channel: 'release',
      gameVersions: ['1.20.1'],
      loaders: ['neoforge'],
      publishedAt: '2024-03-12',
      filename: 'ATM9-Server-v0.2.58.zip',
      sizeBytes: 809000000,
      isServerPack: true,
      downloadUrl: 'https://mock.cf/atm9/server-0.2.58.zip',
    }
  ],
  'better-mc-neoforge-1-20-4': [
    {
      versionId: 'bmc4-v26',
      versionName: 'Better MC NeoForge v26',
      versionNumber: 'v26',
      channel: 'release',
      gameVersions: ['1.20.4'],
      loaders: ['neoforge'],
      publishedAt: '2024-04-02',
      filename: 'BMC4-NeoForge-Server-v26.zip',
      sizeBytes: 645000000,
      isServerPack: true,
      downloadUrl: 'https://mock.cf/bmc4/server-v26.zip',
    }
  ],
  'cobblemon-official': [
    {
      versionId: 'cobblemon-1.5.2',
      versionName: 'Cobblemon Official 1.5.2 (Fabric/NeoForge)',
      versionNumber: '1.5.2',
      channel: 'release',
      gameVersions: ['1.20.1'],
      loaders: ['fabric', 'neoforge'],
      publishedAt: '2024-03-15',
      filename: 'Cobblemon-Fabric-1.5.2.mrpack',
      sizeBytes: 154000000,
      isServerPack: true,
      downloadUrl: 'https://mock.modrinth/cobblemon.mrpack',
    }
  ],
  'gt-new-horizons': [
    {
      versionId: 'gtnh-2.6.1',
      versionName: 'GT New Horizons 2.6.1 Server',
      versionNumber: '2.6.1',
      channel: 'release',
      gameVersions: ['1.7.10'],
      loaders: ['forge'],
      publishedAt: '2024-02-18',
      filename: 'GT_New_Horizons_2.6.1_Server_Java_8.zip',
      sizeBytes: 742000000,
      isServerPack: true,
      downloadUrl: 'https://mock.cf/gtnh/server-2.6.1.zip',
    }
  ]
};
