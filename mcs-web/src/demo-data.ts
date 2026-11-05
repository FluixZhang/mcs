// 模拟配置项类型
export interface ConfigItem {
  key: string;
  label: string;
  desc: string;
  type: 'boolean' | 'number' | 'string' | 'select';
  value: string | number | boolean;
  options?: string[];
  scope: 'SERVER' | 'COMMON' | 'NATIVE';
  restartNeeded: boolean;
}

// 模拟背包物品
export interface InventorySlot {
  index: number;
  name: string;
  id: string;
  count: number;
  icon: string;
  lore: string[];
  enchants?: string[];
  rarity?: 'common' | 'rare' | 'epic';
}

export interface LogEntry {
  id: number;
  time: string;
  level: string;
  msg: string;
}

export const INITIAL_LOGS: LogEntry[] = [
  { id: 1, time: '14:20:01', level: 'INFO', msg: '[NeoForge] Loading mods from /mods: 148 mods found' },
  { id: 2, time: '14:20:03', level: 'INFO', msg: '[Create] Initialized kinetic stress network v0.5.1' },
  { id: 3, time: '14:20:06', level: 'INFO', msg: '[Server thread/INFO] Preparing start region for dimension minecraft:overworld' },
  { id: 4, time: '14:20:09', level: 'INFO', msg: '[Server thread/INFO] Time elapsed: 4892 ms' },
  { id: 5, time: '14:20:10', level: 'INFO', msg: '[Server thread/INFO] Done (11.832s)! For help, type "help"' },
  { id: 6, time: '14:21:15', level: 'INFO', msg: 'Player Steve[127.0.0.1:54321] logged in with entity id 128' },
  { id: 7, time: '14:21:40', level: 'INFO', msg: '<Steve> 大家好，工业区发电机已经连上了' },
  { id: 8, time: '14:22:02', level: 'WARN', msg: '[Create] Large stress capacity network updated at [104, 64, -208]' },
];

export const INITIAL_CONFIGS: ConfigItem[] = [
  { key: 'maxStress', label: '应力发生上限 (Stress Capacity)', desc: '每个转子网络可承载的最大动能负荷', type: 'number', value: 2048, scope: 'SERVER', restartNeeded: false },
  { key: 'fanPushDistance', label: '鼓风机最大吹送距离', desc: '鼓风机推进实体和气流的最大方块格数', type: 'number', value: 16, scope: 'SERVER', restartNeeded: false },
  { key: 'enableSchematicannon', label: '启用蓝图大炮 (Schematicannon)', desc: '允许玩家使用蓝图大炮快速自动构建大型工程', type: 'boolean', value: true, scope: 'COMMON', restartNeeded: true },
  { key: 'trainMaxSpeed', label: '蒸汽列车最大速度 (Blocks/s)', desc: '自定义组装列车在轨道上的极限行进速度', type: 'number', value: 36, scope: 'SERVER', restartNeeded: false },
  { key: 'waterWheelRPM', label: '水轮基础转速', desc: '单个水轮接触流水时产生的旋转速度', type: 'number', value: 8, scope: 'SERVER', restartNeeded: true },
];

export const INVENTORY_ITEMS: InventorySlot[] = [
  { index: 0, name: '下界合金剑', id: 'minecraft:netherite_sword', count: 1, icon: '🗡️', rarity: 'epic', enchants: ['锋利 V', '耐久 III', '经验修补', '横扫之刃 III'], lore: ['主手攻击伤害: +12', '攻击速度: 1.6', '来自下界深处坚不可摧的合金'] },
  { index: 1, name: '附魔金苹果', id: 'minecraft:enchanted_golden_apple', count: 64, icon: '🍎', rarity: 'epic', enchants: ['再生 II (0:20)', '伤害吸收 IV (2:00)', '抗性提升 (5:00)'], lore: ['神话中散发着异彩的金苹果'] },
  { index: 2, name: '下界合金镐', id: 'minecraft:netherite_pickaxe', count: 1, icon: '⛏️', rarity: 'rare', enchants: ['效率 V', '时运 III', '耐久 III'], lore: ['挖掘速度: 极快'] },
  { index: 3, name: '鞘翅 (Elytra)', id: 'minecraft:elytra', count: 1, icon: '🪶', rarity: 'rare', enchants: ['耐久 III', '经验修补'], lore: ['耐久度: 428/432', '在苍穹中自由滑翔'] },
  { index: 4, name: '潜影盒 (青色)', id: 'minecraft:cyan_shulker_box', count: 1, icon: '📦', rarity: 'common', lore: ['内含 27 格矿物资源'] },
  { index: 5, name: '精密构件 (Precision Mechanism)', id: 'create:precision_mechanism', count: 32, icon: '⚙️', rarity: 'rare', lore: ['机械动力核心传动构件', '装配成功率: 80%'] },
  { index: 8, name: '熟牛肉', id: 'minecraft:cooked_beef', count: 64, icon: '🥩', rarity: 'common', lore: ['提供 8 点饥饿值与 12.8 饱和度'] },
];
