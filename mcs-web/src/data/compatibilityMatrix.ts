import { versions, lookupEvidence, missingLoaderRelease } from './compatibilityEvidence.ts';

export { versions };
export const loaders = ['forge', 'fabric', 'neoforge'] as const;
type Loader = typeof loaders[number];
type Cell = { status: '支持' | '未验证' | '不支持'; note: string };
type Feature = { id: string; menu: string; label: string };

// Menu names and order follow WORKSPACE_TABS in App.tsx. A platform row describes
// what the management service implements, not a live test of every loader build.
// Source paths in platform notes are relative to mcs-backend/src unless qualified.
const catalog: [menu: string, id: string, label: string, platformNote?: string][] = [
  ['首页', 'basic', '实例资料与删除', '平台管理实例记录和本地图标；删除须满足停服等条件（HomePanel.tsx、InstanceBasicInfoEdit.tsx）。'],
  ['首页', 'lifecycle', '启动、关停与重启', '平台监管实例进程，提供正常关停、重启与崩溃确认；前提是实例已有可用的 Java 和服务端（instance/manager.rs）。'],
  ['首页', 'bridge', 'Bridge 状态与制品管理', '平台按完整加载器版本选择受管制品，停服时可变更；不保证每个加载器小版本都有匹配包（api_bridge.rs、doc/bridge-compatibility-matrix.md）。'],
  ['首页', 'ticks', 'TPS / MSPT'],
  ['首页', 'jvm', 'JVM 堆内存'],
  ['首页', 'players', '在线玩家与名单'],
  ['首页', 'dimensions', '维度、区块与实体指标'],
  ['控制台', 'consoleLog', '实时输出与日志尾部', '平台采集受管进程的 stdout/stderr 并按运行保留日志，不依赖 Bridge（api_console.rs）。'],
  ['控制台', 'stdin', '输入服务端命令', '运行中优先写入子进程 stdin，命令由游戏处理；无 stdin 才尝试 Bridge（instance/manager.rs：dispatch_command）。'],
  ['控制台', 'command', '无 stdin 时的 Bridge 命令执行'],
  ['控制台', 'complete', 'Tab 命令补全'],
  ['游戏消息', 'chat', '玩家公开聊天'],
  ['游戏消息', 'serverChat', '面板发言与服务器广播回显'],
  ['游戏消息', 'joinLeave', '加入与离开'],
  ['游戏消息', 'death', '死亡消息'],
  ['游戏消息', 'advancement', '进度消息'],
  ['游戏消息', 'messageHistory', '历史消息与保留设置', '平台按运行读取已归档消息，并管理保留数量和容量；不从旧控制台日志重建缺失消息（api_messages.rs、messages.rs）。'],
  ['服务配置', 'properties', '常用配置、全部配置与原始文件', '平台读写 server.properties；可视化字段、选项和校验按 MC 版本筛选，不保证所有版本都有同一字段（api_properties.rs、properties_schema.rs）。'],
  ['启动参数', 'jvmFlags', '堆内存与 JVM 调优参数', '平台管理实例的启动参数，需停服并完成恢复后编辑；不是运行时堆遥测（instance/jvm_parameters.rs）。'],
  ['启动参数', 'java', '查看与切换推荐 Java', '平台按版本选择 Java；切换还需可用或可下载的运行环境（jvm/rule_engine.rs、JvmParametersPanel.tsx）。'],
  ['世界管理', 'squaremap', '识别已安装的 squaremap 模组'],
  ['世界管理', 'worldTiles', '浏览已发布的地图瓦片', '平台从实例默认 squaremap/web/tiles/ 读取有效的投影、索引及 PNG；有合规发布数据即可浏览，不要求当前运行 squaremap，也不保证能生成瓦片（api_instance_files/world.rs、world/status.rs）。'],
  ['世界管理', 'worldData', '区块分布、存档浏览与 NBT 编辑', '平台直接读取可识别的维度目录、Region 和 NBT；停服且无待恢复操作才可保存受支持格式，不代表区块正在加载（world_occupancy.rs、instance_files/nbt）。'],
  ['模组管理', 'modInfo', '信息同步与依赖诊断', '平台根据 JAR 和已匹配的发布资料分析；缺少描述或上游证据时显示未知，不保证每个依赖可解析（mod_scanner、mod_enrichment）。'],
  ['模组管理', 'modChanges', '社区安装、上传、启停与删除', '平台校验候选文件、实例版本与加载器，受管变更要求停服；不保证第三方模组可运行（api_mods/additions、api_mods/operations）。'],
  ['备份管理', 'backup', '停服世界备份、定期备份设置与保留', '平台管理备份计划和 world/ 的 ZIP 归档，不是整服快照；运行中执行计划另受刷盘条件限制（application/service/backups.rs、backup_scheduler.rs）。'],
  ['备份管理', 'onlineBackup', '运行中公告、刷盘与备份'],
  ['备份管理', 'restore', '从 ZIP 回滚世界', '平台在停服后校验归档并暂存恢复，只接受支持的世界目录布局（application/service/backups/storage.rs）。'],
  ['定时重启', 'restartSchedule', '每日重启时间与倒计时', '平台按 Asia/Shanghai 调度；未运行或有冲突时跳过，并非保证实例能再次启动（application/service/restart_scheduler.rs）。'],
  ['实例文件', 'files', '目录、上传下载、搜索与文件操作', '平台在实例根目录及授权范围内操作，受保护目录和运行状态限制写入（api_instance_files.rs、api_instance_files/transfer.rs）。'],
  ['实例文件', 'fileEditor', '文本编辑、图片与 NBT 查看', '按文件类型、大小和安全限制打开，支持的 NBT 才可编辑；世界文件的写入走世界管理（instance_files/viewers.rs、instance_files/nbt）。'],
  ['实例文件', 'patch', '整合包 Patch 上传、预览与应用', '平台在隔离目录解包 ZIP，展示冲突和变更计划；仅停服且无待恢复操作时可应用（api_patches.rs、patch_fs.rs）。'],
  ['操作与事件', 'operations', '操作记录与历史事件流', '平台读取该实例持久化的任务进度、结果与事件，不要求游戏在线（api_operations.rs、api_events.rs）。'],
  ['操作与事件', 'logs', '历史运行日志', '读取已由平台采集的运行记录；无记录不等于游戏没有运行过（api_logs.rs）。'],
];

export const features: Feature[] = catalog.map(([menu, id, label]) => ({ id, menu, label }));
const platformNotes = new Map(catalog.map(([, id, , note]) => [id, note]));

export function getCell(mc: string, loader: Loader, feature: Feature): Cell {
  // Official catalog gaps precede *every* rule, even filesystem-only features.
  if (missingLoaderRelease(mc, loader)) {
    return { status: '不支持', note: '官方目录无此 MC 对应的加载器发行版，不能建立该组合的实例（doc/bridge-compatibility-matrix.md）。' };
  }
  if (!versions.includes(mc)) return { status: '未验证', note: '此 MC 版本未纳入本次兼容性记录。' };

  if (feature.id === 'serverChat') {
    // The chat witness requires BOTH observed public player chat and server say.
    const chat = lookupEvidence(mc, loader, 'chat');
    if (chat?.status === '支持') {
      return { status: '支持', note: `面板通过 say 发言，须协商 event_server_chat。${chat.note}` };
    }
    // Server-only tests can verify a say echo without proving player chat.
    const serverOnlyReports: [string[], string][] = [
      [['1.20.1'], 'bridge-neoforge-1.20.1/verified.json'],
      [['1.20.2', '1.20.4', '1.20.6'], 'bridge-neoforge-chat/README.md'],
      [['1.20.3', '1.20.5', '1.21', '1.21.1', '1.21.2', '1.21.3', '1.21.4', '1.21.5', '1.21.6', '1.21.7', '1.21.8', '1.21.9', '1.21.10', '1.21.11'], 'bridge-neoforge-runtime/verified.json'],
    ];
    const report = loader === 'neoforge' && serverOnlyReports.find(([tested]) => tested.includes(mc));
    return report
      ? { status: '支持', note: `真服记录包含物理 stdin 与 IPC 的 say 广播；面板须协商 event_server_chat。精确构建见 mc-bridge/${report[1]}。` }
      : { status: '未验证', note: '未找到此版本的服务器广播事件证据，不能从命令成功推断产生了广播回显。' };
  }
  if (feature.id === 'squaremap') {
    if (loader !== 'fabric') return { status: '不支持', note: '安装识别只检查 Fabric 的 fabric.mod.json；这不限制已有合法瓦片的只读浏览（api_instance_files/world/status.rs）。' };
    return mc === '26.3'
      ? { status: '支持', note: 'Fabric 26.3 + squaremap 1.4.4 的浏览器验收读到 installed: true；不代表模组当前在线（doc/world-management.md：http-smoke.iwgV20sg）。' }
      : { status: '未验证', note: '有 Fabric 模组识别实现，未找到此 MC 版本的 squaremap 安装识别验收（doc/world-management.md）。' };
  }
  if (feature.id === 'onlineBackup') {
    return mc === '1.20.6' && loader === 'neoforge'
      ? { status: '支持', note: 'NeoForge 20.6.144 / Java 21 真服通过在线备份、停服回滚与重新开服；见 doc/deployment.md 所列 world-backups/live-final.log 及 mcs-backend/tests/support/backup_live.rs。' }
      : { status: '未验证', note: '运行中备份必须收到游戏刷盘确认；通用归档代码不证明此版本的服务端反馈已经过验证（application/service/backups/game.rs）。' };
  }
  const note = platformNotes.get(feature.id);
  if (note) return { status: '支持', note };
  return lookupEvidence(mc, loader, feature.id) ?? { status: '未验证', note: '未找到此版本与加载器的该项功能证据。' };
}
