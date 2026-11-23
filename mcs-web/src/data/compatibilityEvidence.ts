// Scope: the 24 official MC releases in doc/bridge-compatibility-matrix.md.
// A witness is an observation for particular release bytes, not a loader range.
// See the named mc-bridge reports for JAR digests, JVMs and probe assertions.
// HomePanel consumes /metrics; ConsolePanel uses the stdin-first dispatcher and
// /console/complete; GameMessagesPanel consumes negotiated events, not log text.
// These are witnesses for the data those paths need, not per-tuple browser tests.
export const versions: string[] = [
  '1.20', '1.20.1', '1.20.2', '1.20.3', '1.20.4', '1.20.5', '1.20.6',
  '1.21', '1.21.1', '1.21.2', '1.21.3', '1.21.4', '1.21.5', '1.21.6',
  '1.21.7', '1.21.8', '1.21.9', '1.21.10', '1.21.11',
  '26.1', '26.1.1', '26.1.2', '26.2', '26.3',
];

type Loader = 'forge' | 'fabric' | 'neoforge';
type Cell = { status: '支持' | '未验证' | '不支持'; note: string };
const observed = {
  ticks: '采样窗口已测得 TPS 和 MSPT。',
  jvm: '遥测帧含 JVM 已用堆及堆容量；不是操作系统的 RSS。',
  players: '有玩家在线时，遥测中有实际人数及具名名单。',
  dimensions: '遥测含维度及已加载区块、实体数；不是存档区块总数。',
  command: 'Bridge IPC 实际执行了命令。控制台优先使用 stdin；无 stdin 的回退不会把 IPC 返回文本写入运行日志。',
  complete: '游戏返回了 Tab 补全候选；面板通过 /console/complete 请求，需连接 Bridge。',
  chat: '观测到公开玩家聊天和服务端 say 广播，不含私聊；发送成功不等于已收录。',
  joinLeave: '有实际玩家加入及离开两个事件。',
  death: '实际玩家死亡后收到公开死亡消息。',
  advancement: '实际授予公开进度后收到进度事件；不等于记录所有解锁。',
};
type Feature = keyof typeof observed;
const missing: Record<Feature, string> = {
  ticks: '收到遥测不等于已核对有效的 TPS / MSPT 样本。',
  jvm: '报告未核对首页所需的已用堆和堆容量。',
  players: '未核实有玩家时的遥测名单；空服或收到加入事件都不能代替名单。',
  dimensions: '未核实维度内的区块和实体数字。',
  command: '未核实实际的 IPC 命令执行。',
  complete: '未核实游戏返回的补全候选。',
  chat: '未验证公开玩家聊天；只观察服务端广播或握手能力不足为证。',
  joinLeave: '未核实真实玩家的加入和离开两个事件。',
  death: '未核实实际死亡后产生的公开消息。',
  advancement: '未核实实际授予进度后产生的公开消息。',
};
const ipc: Feature[] = ['command', 'complete'];
const core: Feature[] = [...ipc, 'ticks', 'dimensions'];
const parity: Feature[] = [...core, 'jvm'];
const gameplay: Feature[] = ['chat', 'joinLeave', 'death', 'advancement'];
const occupied: Feature[] = [...gameplay, 'players'];

type Sample = { features: Feature[]; reference: string };
const samples = new Map<string, Sample[]>();
function record(loader: Loader, source: string, features: Feature[], pairs: Record<string, string>, bridge = '0.1.19') {
  for (const [mc, pins] of Object.entries(pairs)) {
    const key = `${loader}/${mc}`;
    const java = mc.startsWith('26.') ? 25 : ['1.20', '1.20.1', '1.20.2', '1.20.3', '1.20.4'].includes(mc) ? 17 : 21;
    const reference = `${loader} ${pins}，Java ${java}，Bridge ${bridge}（mc-bridge/${source}）`;
    samples.set(key, [...(samples.get(key) ?? []), { features, reference }]);
  }
}

const fabric = 'bridge-fabric/tests/evidence/019-profiles.json';
record('fabric', fabric, core, {
  '1.20': '0.20.1', '1.20.3': '0.20.1', '1.20.4': '0.20.1', '1.20.5': '0.19.3', '1.20.6': '0.20.1',
  '1.21': '0.20.1', '1.21.1': '0.20.1', '1.21.2': '0.19.3', '1.21.3': '0.20.1', '1.21.4': '0.20.1',
  '1.21.5': '0.20.1', '1.21.6': '0.20.1', '1.21.7': '0.19.3', '1.21.9': '0.19.3', '1.21.10': '0.20.1',
  '26.1': '0.20.1', '26.1.1': '0.20.1', '26.1.2': '0.20.1', '26.2': '0.20.1',
});
record('fabric', fabric, [...core, ...occupied], {
  '1.20.1': '0.14.21', '1.20.2': '0.14.21', '1.21.8': '0.18.3', '1.21.11': '0.16.14', '26.3': '0.18.4',
});
record('fabric', 'tests/parity-evidence/fabric-26.3.json', [...parity, ...occupied], { '26.3': '0.20.1' });

// live.py --players verifies IPC and all four message families. Before 26.x
// it does NOT assert occupied player telemetry. A nonempty dimensions array
// doesn't prove chunk/entity counts. Add richer parity witnesses separately.
const forgePlayer: Feature[] = [...ipc, ...gameplay];
const srg = 'bridge-forge-srg/evidence';
record('forge', srg, forgePlayer, { '1.20': '46.0.14', '1.20.2': '48.1.0', '1.20.3': '49.0.2', '1.20.4': '49.2.13' });
record('forge', `${srg}/parity`, parity, { '1.20': '46.0.14', '1.20.2': '48.1.0', '1.20.3': '49.0.2' });
const forge = 'bridge-forge-modern/tests/evidence-0.1.19.json';
record('forge', forge, forgePlayer, {
  '1.20.1': '47.3.0', '1.20.6': '50.1.0、50.2.15', '1.21': '51.0.33', '1.21.1': '52.0.0、52.1.20',
  '1.21.3': '53.1.16', '1.21.4': '54.1.22', '1.21.5': '55.1.18', '1.21.6': '56.0.9', '1.21.7': '57.0.3',
  '1.21.8': '58.0.0、58.1.26', '1.21.9': '59.0.4', '1.21.10': '60.1.18', '1.21.11': '61.0.0、61.2.4',
});
record('forge', forge, ['ticks', 'jvm', 'dimensions'], {
  '1.20.1': '47.3.0', '1.20.6': '50.2.15', '1.21.5': '55.1.18', '1.21.11': '61.2.4',
});
record('forge', 'bridge-forge-26-runtime/tests/evidence-0.1.19.json', [...parity, ...occupied], {
  '26.1': '62.0.0、62.0.9', '26.1.1': '63.0.0、63.0.1、63.0.2', '26.1.2': '64.0.0、64.1.6',
  '26.2': '65.0.0、65.1.6', '26.3': '66.0.0、66.1.9',
});

record('neoforge', 'bridge-neoforge-1.20.1/verified.json', parity, { '1.20.1': '47.1.106' });
record('neoforge', 'bridge-neoforge-chat/tests/evidence-0.1.20.json', parity, { '1.20.2': '20.2.86、20.2.93' }, '0.1.20');
record('neoforge', 'tests/parity-evidence/neoforge-1.20.4.json', parity, { '1.20.4': '20.4.237' });
record('neoforge', 'bridge-neoforge-chat/tests/evidence-0.1.19.json', ['command'], { '1.20.6': '20.6.144', '1.21.1': '21.1.250' });
const neo = 'bridge-neoforge-runtime/verified.json';
record('neoforge', neo, parity, {
  '1.20.3': '20.3.8-beta', '1.20.5': '20.5.21-beta', '1.21': '21.0.167', '1.21.1': '21.1.267',
  '1.21.2': '21.2.1-beta', '1.21.3': '21.3.100', '1.21.4': '21.4.161', '1.21.5': '21.5.101',
  '1.21.6': '21.6.20-beta', '1.21.7': '21.7.25-beta', '1.21.8': '21.8.57', '1.21.9': '21.9.16-beta',
  '1.21.10': '21.10.64', '1.21.11': '21.11.48',
});
// The exact-runtime summaries retain player-chat assertions and parity counts,
// not individual death/grant, join+leave or occupied-list payloads. Use the
// full --player transcript for those, not the advertised capability strings.
record('neoforge', neo, [...parity, 'chat'], {
  '26.1': '26.1.0.1-beta', '26.1.1': '26.1.1.0-beta', '26.1.2': '26.1.2.71、26.1.2.128',
  '26.2': '26.2.0.57', '26.3': '26.3.0.76、26.3.0.114',
});
record('neoforge', 'tests/parity-evidence/neoforge-26.3.json', occupied, { '26.3': '26.3.0.114' });

// Upstream catalog exclusions, not failed tests or missing Bridge JARs.
export function missingLoaderRelease(mc: string, loader: Loader): boolean {
  return (loader === 'neoforge' && mc === '1.20') || (loader === 'forge' && ['1.20.5', '1.21.2'].includes(mc));
}

export function lookupEvidence(mc: string, loader: Loader, feature: string): Cell | undefined {
  if (!versions.includes(mc) || !Object.prototype.hasOwnProperty.call(observed, feature)) return undefined;
  if (missingLoaderRelease(mc, loader)) {
    return { status: '不支持', note: '官方目录没有此 MC 对应的加载器发行版（doc/bridge-compatibility-matrix.md）。' };
  }
  const key = feature as Feature;
  const rows = samples.get(`${loader}/${mc}`);
  if (!rows) return undefined;
  const matches = rows.filter(row => row.features.includes(key));
  const references = [...new Set((matches.length ? matches : rows).map(row => row.reference))].join('；');
  const caveat = loader === 'forge' && mc === '1.21.9' ? '59.0.5 未能正常退出，不在通过名单。'
    : loader === 'neoforge' && mc === '1.20.2' ? '仅测两端；旧 Bridge 0.1.19 在 20.2.93 握手前失败。'
    : '';
  return matches.length
    ? { status: '支持', note: `${observed[key]}实测：${references}。${caveat}仅限报告中的组合，不涵盖整个加载器区间或任意模组包。` }
    : { status: '未验证', note: `${missing[key]}已查：${references}。${caveat}其他版本、旧包或能力声明不作为该制品的实测。` };
}
