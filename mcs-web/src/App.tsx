import React, { useState, useEffect, useRef } from 'react';
import { 
  Terminal, Settings, Database, Archive, Activity, 
  Play, RotateCw, Square, Skull, ShieldCheck, 
  Cpu, HardDrive, Users, CheckCircle2, AlertTriangle, 
  ExternalLink, Search, RefreshCw, FileText, ChevronRight
} from 'lucide-react';

// 模拟配置项类型
interface ConfigItem {
  key: string;
  label: string;
  desc: string;
  type: 'boolean' | 'number' | 'string' | 'select';
  value: any;
  options?: string[];
  scope: 'SERVER' | 'COMMON' | 'NATIVE';
  restartNeeded: boolean;
}

// 模拟背包物品
interface InventorySlot {
  index: number;
  name: string;
  id: string;
  count: number;
  icon: string;
  lore: string[];
  enchants?: string[];
  rarity?: 'common' | 'rare' | 'epic';
}

export default function App() {
  const [activeTab, setActiveTab] = useState<'console' | 'config' | 'data' | 'backup' | 'jobs'>('console');
  const [serverState, setServerState] = useState<'RUNNING' | 'STOPPED' | 'STARTING'>('RUNNING');
  const [selectedInstance, setSelectedInstance] = useState('neoforge-1.20.4-s1');
  
  // 控制台命令与日志状态
  const [consoleInput, setConsoleInput] = useState('');
  const [logs, setLogs] = useState<Array<{ id: number; time: string; level: string; msg: string }>>([
    { id: 1, time: '14:20:01', level: 'INFO', msg: '[NeoForge] Loading mods from /mods: 148 mods found' },
    { id: 2, time: '14:20:03', level: 'INFO', msg: '[Create] Initialized kinetic stress network v0.5.1' },
    { id: 3, time: '14:20:06', level: 'INFO', msg: '[Server thread/INFO] Preparing start region for dimension minecraft:overworld' },
    { id: 4, time: '14:20:09', level: 'INFO', msg: '[Server thread/INFO] Time elapsed: 4892 ms' },
    { id: 5, time: '14:20:10', level: 'INFO', msg: '[Server thread/INFO] Done (11.832s)! For help, type "help"' },
    { id: 6, time: '14:21:15', level: 'INFO', msg: 'Player Steve[127.0.0.1:54321] logged in with entity id 128' },
    { id: 7, time: '14:21:40', level: 'INFO', msg: '<Steve> 大家好，工业区发电机已经连上了' },
    { id: 8, time: '14:22:02', level: 'WARN', msg: '[Create] Large stress capacity network updated at [104, 64, -208]' },
  ]);
  const logEndRef = useRef<HTMLDivElement>(null);

  // 模态弹窗状态
  const [dialogInfo, setDialogInfo] = useState<{ open: boolean; title: string; desc: string; onConfirm?: () => void } | null>(null);
  const [toast, setToast] = useState<string | null>(null);

  // 配置中心状态
  const [configMode, setConfigMode] = useState<'form' | 'source'>('form');
  const [selectedConfigFile, setSelectedConfigFile] = useState('create-server.toml');
  const [configs, setConfigs] = useState<ConfigItem[]>([
    { key: 'maxStress', label: '应力发生上限 (Stress Capacity)', desc: '每个转子网络可承载的最大动能负荷', type: 'number', value: 2048, scope: 'SERVER', restartNeeded: false },
    { key: 'fanPushDistance', label: '鼓风机最大吹送距离', desc: '鼓风机推进实体和气流的最大方块格数', type: 'number', value: 16, scope: 'SERVER', restartNeeded: false },
    { key: 'enableSchematicannon', label: '启用蓝图大炮 (Schematicannon)', desc: '允许玩家使用蓝图大炮快速自动构建大型工程', type: 'boolean', value: true, scope: 'COMMON', restartNeeded: true },
    { key: 'trainMaxSpeed', label: '蒸汽列车最大速度 (Blocks/s)', desc: '自定义组装列车在轨道上的极限行进速度', type: 'number', value: 36, scope: 'SERVER', restartNeeded: false },
    { key: 'waterWheelRPM', label: '水轮基础转速', desc: '单个水轮接触流水时产生的旋转速度', type: 'number', value: 8, scope: 'SERVER', restartNeeded: true },
  ]);

  // 背包物品
  const [hoveredItem, setHoveredItem] = useState<InventorySlot | null>(null);
  const [tooltipPos, setTooltipPos] = useState({ x: 0, y: 0 });

  const inventoryItems: InventorySlot[] = [
    { index: 0, name: '下界合金剑', id: 'minecraft:netherite_sword', count: 1, icon: '🗡️', rarity: 'epic', enchants: ['锋利 V', '耐久 III', '经验修补', '横扫之刃 III'], lore: ['主手攻击伤害: +12', '攻击速度: 1.6', '来自下界深处坚不可摧的合金'] },
    { index: 1, name: '附魔金苹果', id: 'minecraft:enchanted_golden_apple', count: 64, icon: '🍎', rarity: 'epic', enchants: ['再生 II (0:20)', '伤害吸收 IV (2:00)', '抗性提升 (5:00)'], lore: ['神话中散发着异彩的金苹果'] },
    { index: 2, name: '下界合金镐', id: 'minecraft:netherite_pickaxe', count: 1, icon: '⛏️', rarity: 'rare', enchants: ['效率 V', '时运 III', '耐久 III'], lore: ['挖掘速度: 极快'] },
    { index: 3, name: '鞘翅 (Elytra)', id: 'minecraft:elytra', count: 1, icon: '🪶', rarity: 'rare', enchants: ['耐久 III', '经验修补'], lore: ['耐久度: 428/432', '在苍穹中自由滑翔'] },
    { index: 4, name: '潜影盒 (青色)', id: 'minecraft:cyan_shulker_box', count: 1, icon: '📦', rarity: 'common', lore: ['内含 27 格矿物资源'] },
    { index: 5, name: '精密构件 (Precision Mechanism)', id: 'create:precision_mechanism', count: 32, icon: '⚙️', rarity: 'rare', lore: ['机械动力核心传动构件', '装配成功率: 80%'] },
    { index: 8, name: '熟牛肉', id: 'minecraft:cooked_beef', count: 64, icon: '🥩', rarity: 'common', lore: ['提供 8 点饥饿值与 12.8 饱和度'] },
  ];

  // 快捷发送命令
  const sendCommand = (cmd: string) => {
    if (!cmd.trim()) return;
    const cleanCmd = cmd.startsWith('/') ? cmd : `/${cmd}`;
    const newLogs = [...logs, {
      id: Date.now(),
      time: new Date().toTimeString().split(' ')[0],
      level: 'INPUT',
      msg: `[Admin Command] ${cleanCmd}`
    }];

    // 模拟服务端回显
    if (cleanCmd.includes('tps')) {
      newLogs.push({
        id: Date.now() + 1,
        time: new Date().toTimeString().split(' ')[0],
        level: 'INFO',
        msg: 'TPS from last 1m, 5m, 15m: 20.00, 20.00, 19.98. MSPT: 14.8ms'
      });
    } else if (cleanCmd.includes('list')) {
      newLogs.push({
        id: Date.now() + 1,
        time: new Date().toTimeString().split(' ')[0],
        level: 'INFO',
        msg: '当前在线玩家 (4/40): Steve, Alex, Notch, Dinnerbone'
      });
    } else if (cleanCmd.includes('save-all')) {
      newLogs.push({
        id: Date.now() + 1,
        time: new Date().toTimeString().split(' ')[0],
        level: 'INFO',
        msg: 'Saved the game (all chunk data flushed to disk successfully)'
      });
    } else {
      newLogs.push({
        id: Date.now() + 1,
        time: new Date().toTimeString().split(' ')[0],
        level: 'INFO',
        msg: `执行指令: ${cleanCmd}`
      });
    }

    setLogs(newLogs);
    setConsoleInput('');
  };

  useEffect(() => {
    logEndRef.current?.scrollIntoView({ behavior: 'smooth' });
  }, [logs]);

  const showToastMsg = (msg: string) => {
    setToast(msg);
    setTimeout(() => setToast(null), 3000);
  };

  return (
    <div className="min-h-screen bg-[#121411] text-[#e8ece1] flex flex-col">
      {/* 顶部主导航栏 (Top Bar) */}
      <header className="bg-[#242823] border-b-4 border-[#10120f] shadow-md px-4 py-3 flex flex-wrap items-center justify-between gap-4">
        {/* 左侧：Logo 与实例切换 */}
        <div className="flex items-center gap-4">
          <div className="flex items-center gap-2.5">
            <div className="w-8 h-8 bg-[#447a32] border-2 border-black flex items-center justify-center shadow-inner font-pixel text-lg text-white">
              ⛏
            </div>
            <div>
              <div className="font-pixel text-sm text-[#e5c158] flex items-center gap-1.5">
                MCS
                <span className="text-[9px] bg-[#1a1c18] text-[#a4ad9f] px-1.5 py-0.5 border border-[#10120f]">PROTOTYPE</span>
              </div>
              <div className="text-[11px] text-[#8e9988] font-mono-code">Minecraft Server Console</div>
            </div>
          </div>

          <div className="h-6 w-[2px] bg-[#3b4238] hidden sm:block" />

          {/* 实例选择器 */}
          <div className="flex items-center gap-2">
            <span className="text-xs text-[#a0aa9b] font-pixel text-[10px]">实例:</span>
            <select 
              value={selectedInstance}
              onChange={(e) => setSelectedInstance(e.target.value)}
              className="mc-input text-xs py-1 px-2 border-2 border-black bg-[#1a1e18] text-[#f0f3eb] font-mono-code cursor-pointer"
            >
              <option value="neoforge-1.20.4-s1">NeoForge 1.20.4 - 生存一服 (主服)</option>
              <option value="neoforge-1.20.1-create">NeoForge 1.20.1 - 机械动力科技服</option>
              <option value="fabric-1.20.4-dev">Fabric 1.20.4 - 测试沙盒</option>
            </select>
          </div>

          {/* 运行状态指示器 */}
          <div className="flex items-center gap-2 bg-[#171a15] px-3 py-1 border-2 border-black">
            <span className="w-2.5 h-2.5 rounded-none bg-[#55ff55] animate-pulse" />
            <span className="font-pixel text-[10px] text-[#55ff55]">
              {serverState}
            </span>
            <span className="text-xs text-[#8e9988] font-mono-code ml-1">TPS 20.0 (14.2ms)</span>
          </div>
        </div>

        {/* 右侧：操作按钮与身份 */}
        <div className="flex items-center gap-3">
          {/* 服务器快捷控制 */}
          <div className="flex items-center gap-1.5">
            <button 
              disabled={serverState === 'RUNNING'}
              onClick={() => { setServerState('RUNNING'); showToastMsg('服务器已启动'); }}
              className="mc-btn mc-btn-green text-[10px] py-1.5 px-3 flex items-center gap-1"
            >
              <Play size={12} /> 启动
            </button>
            <button 
              onClick={() => {
                setDialogInfo({
                  open: true,
                  title: '确认重启服务器？',
                  desc: '将向游戏内发送优雅停服信号并在 45 秒内重启当前实例。',
                  onConfirm: () => {
                    setServerState('STARTING');
                    setTimeout(() => setServerState('RUNNING'), 2000);
                    showToastMsg('正在重启实例...');
                  }
                });
              }}
              className="mc-btn mc-btn-gray text-[10px] py-1.5 px-3 flex items-center gap-1"
            >
              <RotateCw size={12} /> 重启
            </button>
            <button 
              onClick={() => {
                setDialogInfo({
                  open: true,
                  title: '安全停服确认',
                  desc: '将保存世界数据并安全断开所有玩家连接。',
                  onConfirm: () => {
                    setServerState('STOPPED');
                    showToastMsg('服务器已安全停止');
                  }
                });
              }}
              className="mc-btn mc-btn-red text-[10px] py-1.5 px-3 flex items-center gap-1"
            >
              <Square size={12} /> 停止
            </button>
          </div>

          <div className="h-6 w-[2px] bg-[#3b4238]" />

          {/* Mini-Auth 管理员身份卡 */}
          <div className="flex items-center gap-2 bg-[#1b1f19] px-2.5 py-1 border border-[#3b4238]">
            <ShieldCheck size={16} className="text-[#e5c158]" />
            <div className="text-left">
              <div className="text-[11px] font-pixel text-[#e8ece1]">admin</div>
              <div className="text-[9px] text-[#6eb553] font-mono-code">MCS Administrator</div>
            </div>
            <a 
              href="https://auth.kczhang.x" 
              target="_blank" 
              rel="noreferrer"
              className="text-[#9aa495] hover:text-white ml-1"
              title="Mini-Auth IAM 中心"
            >
              <ExternalLink size={12} />
            </a>
          </div>
        </div>
      </header>

      {/* Tab 导航切换 (MC 物品栏标签页风格) */}
      <nav className="bg-[#1c201a] border-b-2 border-black px-4 pt-2 flex gap-1 overflow-x-auto">
        {[
          { id: 'console', label: '控制台与指标', icon: Terminal },
          { id: 'config', label: '配置中心', icon: Settings },
          { id: 'data', label: '游戏数据 & 玩家', icon: Database },
          { id: 'backup', label: '备份与快照', icon: Archive },
          { id: 'jobs', label: '长任务中心', icon: Activity },
        ].map((tab) => {
          const Icon = tab.icon;
          const isActive = activeTab === tab.id;
          return (
            <button
              key={tab.id}
              onClick={() => setActiveTab(tab.id as any)}
              className={`font-pixel text-[11px] px-4 py-2.5 flex items-center gap-2 transition-all border-t-2 border-x-2 border-black ${
                isActive 
                  ? 'bg-[#262b24] text-[#e5c158] shadow-[inset_1px_1px_0px_#545e4e] -mb-[2px] pb-3 z-10' 
                  : 'bg-[#181a17] text-[#939e8f] hover:bg-[#20241e] hover:text-[#e8ede3]'
              }`}
            >
              <Icon size={14} className={isActive ? 'text-[#e5c158]' : 'text-[#7d8679]'} />
              {tab.label}
            </button>
          );
        })}
      </nav>

      {/* 主体工作区域 */}
      <main className="flex-1 p-4 max-w-7xl w-full mx-auto flex flex-col gap-4">

        {/* 顶部指标快捷看板 */}
        <div className="grid grid-cols-2 md:grid-cols-4 gap-3">
          <div className="mc-panel p-3">
            <div className="flex items-center justify-between text-xs text-[#9aa495] font-pixel text-[10px]">
              <span>TICK 速率 (TPS)</span>
              <Activity size={14} className="text-[#55ff55]" />
            </div>
            <div className="text-xl font-pixel text-[#55ff55] mt-1.5">20.00</div>
            <div className="text-[10px] text-[#7d8679] font-mono-code mt-0.5">MSPT 14.2ms (无卡顿)</div>
          </div>

          <div className="mc-panel p-3">
            <div className="flex items-center justify-between text-xs text-[#9aa495] font-pixel text-[10px]">
              <span>JVM 堆内存</span>
              <Cpu size={14} className="text-[#e5c158]" />
            </div>
            <div className="text-xl font-pixel text-[#e8ede3] mt-1.5">7.42 GB</div>
            <div className="mt-1.5 mc-progress-bar">
              <div className="mc-progress-fill-green" style={{ width: '46%' }} />
            </div>
            <div className="text-[10px] text-[#7d8679] font-mono-code mt-1">配额: 16.00 GB (46%)</div>
          </div>

          <div className="mc-panel p-3">
            <div className="flex items-center justify-between text-xs text-[#9aa495] font-pixel text-[10px]">
              <span>在线玩家</span>
              <Users size={14} className="text-[#55ffff]" />
            </div>
            <div className="text-xl font-pixel text-[#55ffff] mt-1.5">4 / 40</div>
            <div className="text-[10px] text-[#7d8679] font-mono-code mt-0.5">主世界: 3 | 下界: 1 | 末地: 0</div>
          </div>

          <div className="mc-panel p-3">
            <div className="flex items-center justify-between text-xs text-[#9aa495] font-pixel text-[10px]">
              <span>世界磁盘占用</span>
              <HardDrive size={14} className="text-[#e5c158]" />
            </div>
            <div className="text-xl font-pixel text-[#e8ede3] mt-1.5">4.43 GB</div>
            <div className="text-[10px] text-[#7d8679] font-mono-code mt-0.5">已加载区块: 1,170 个</div>
          </div>
        </div>

        {/* Tab 1: 实时控制台 (Terminal) */}
        {activeTab === 'console' && (
          <div className="mc-panel flex-1 flex flex-col min-h-[460px]">
            {/* 控制台头 */}
            <div className="bg-[#1b1e19] px-3 py-2 border-b-2 border-black flex items-center justify-between">
              <div className="flex items-center gap-2">
                <Terminal size={14} className="text-[#55ff55]" />
                <span className="font-pixel text-[11px] text-[#f0f3eb]">SERVER CONSOLE STREAM</span>
                <span className="text-[10px] bg-[#121411] text-[#6eb553] px-1.5 py-0.5 border border-[#2b3327] font-mono-code">WebSocket Connected</span>
              </div>
              <div className="flex items-center gap-2">
                <button 
                  onClick={() => setLogs([])}
                  className="text-xs text-[#8e9988] hover:text-white px-2 py-0.5 border border-transparent hover:border-[#3b4238]"
                >
                  清屏
                </button>
              </div>
            </div>

            {/* 日志内容区域 */}
            <div className="flex-1 bg-[#0c0e0b] p-3 font-mono-code text-[12px] overflow-y-auto max-h-[440px] flex flex-col gap-1 leading-relaxed border-b-2 border-black select-text">
              {logs.map((log) => {
                let colorClass = 'text-[#b9c2b4]';
                if (log.level === 'WARN') colorClass = 'text-[#ffaa00]';
                if (log.level === 'ERROR') colorClass = 'text-[#ff5555] font-bold';
                if (log.level === 'INPUT') colorClass = 'text-[#55ffff] font-semibold';

                return (
                  <div key={log.id} className="flex items-start gap-2 hover:bg-[#151913] px-1 py-0.5">
                    <span className="text-[#5a6355] shrink-0">[{log.time}]</span>
                    <span className={`px-1 text-[10px] font-pixel shrink-0 ${
                      log.level === 'WARN' ? 'bg-[#402a00] text-[#ffaa00]' :
                      log.level === 'ERROR' ? 'bg-[#400000] text-[#ff5555]' :
                      log.level === 'INPUT' ? 'bg-[#002b33] text-[#55ffff]' : 'bg-[#1a2118] text-[#6eb553]'
                    }`}>
                      {log.level}
                    </span>
                    <span className={`break-all ${colorClass}`}>{log.msg}</span>
                  </div>
                );
              })}
              <div ref={logEndRef} />
            </div>

            {/* 快捷指令组 */}
            <div className="bg-[#1b1e19] px-3 py-1.5 border-b border-[#10120f] flex items-center gap-1.5 flex-wrap">
              <span className="text-[10px] font-pixel text-[#8e9988] mr-1">快捷命令:</span>
              {['/list', '/tps', '/spark health', '/save-all', '/gamerule keepInventory true', '/say [广播] 服务器将在 10 分钟后例行保存'].map((cmd) => (
                <button
                  key={cmd}
                  onClick={() => sendCommand(cmd)}
                  className="bg-[#242823] hover:bg-[#343b31] border border-[#10120f] text-[#cfd6c7] hover:text-[#55ff55] text-[11px] font-mono-code px-2 py-0.5"
                >
                  {cmd.split(' ')[0]}
                </button>
              ))}
            </div>

            {/* 命令行输入框 */}
            <form 
              onSubmit={(e) => { e.preventDefault(); sendCommand(consoleInput); }}
              className="p-2 bg-[#20241e] flex gap-2"
            >
              <div className="flex-1 relative flex items-center">
                <span className="absolute left-3 font-mono-code text-[#55ff55] font-bold text-sm">{'>'}</span>
                <input 
                  type="text"
                  value={consoleInput}
                  onChange={(e) => setConsoleInput(e.target.value)}
                  placeholder="在此输入 Minecraft 指令（支持 tab 补全提示，例如 /help, /tps, /say）..."
                  className="mc-input w-full pl-8 py-2 text-sm"
                />
              </div>
              <button type="submit" className="mc-btn mc-btn-green py-2 px-5 text-xs">
                发送指令
              </button>
            </form>
          </div>
        )}

        {/* Tab 2: 配置中心 (Config Center) */}
        {activeTab === 'config' && (
          <div className="grid grid-cols-1 md:grid-cols-4 gap-4 flex-1">
            {/* 左侧配置目录树 */}
            <div className="mc-panel p-3 flex flex-col gap-3">
              <div className="font-pixel text-[11px] text-[#e5c158] flex items-center gap-1.5 border-b-2 border-black pb-2">
                <FileText size={14} /> 配置文件树
              </div>
              <div className="flex flex-col gap-1 text-xs font-mono-code">
                <div className="text-[10px] font-pixel text-[#7d8679] mt-1 mb-0.5">原版与服务端</div>
                <button 
                  onClick={() => setSelectedConfigFile('server.properties')}
                  className={`text-left px-2.5 py-1.5 border border-black flex items-center justify-between ${
                    selectedConfigFile === 'server.properties' ? 'bg-[#3b4437] text-[#55ff55] font-bold' : 'bg-[#181a16] text-[#b3bcad] hover:bg-[#20241e]'
                  }`}
                >
                  <span>server.properties</span>
                  <span className="text-[9px] bg-[#121411] px-1 text-[#e5c158]">CORE</span>
                </button>

                <div className="text-[10px] font-pixel text-[#7d8679] mt-2 mb-0.5">COMMON 模组配置 (/config)</div>
                {[
                  { file: 'create-server.toml', tag: 'MOD' },
                  { file: 'mekanism.json', tag: 'MOD' },
                  { file: 'jei-client.ini', tag: 'CLIENT' },
                ].map((item) => (
                  <button
                    key={item.file}
                    onClick={() => setSelectedConfigFile(item.file)}
                    className={`text-left px-2.5 py-1.5 border border-black flex items-center justify-between ${
                      selectedConfigFile === item.file ? 'bg-[#3b4437] text-[#55ff55] font-bold' : 'bg-[#181a16] text-[#b3bcad] hover:bg-[#20241e]'
                    }`}
                  >
                    <span>{item.file}</span>
                    <span className="text-[9px] bg-[#121411] px-1 text-[#6eb553]">{item.tag}</span>
                  </button>
                ))}

                <div className="text-[10px] font-pixel text-[#7d8679] mt-2 mb-0.5">世界配置 (/serverconfig)</div>
                <button 
                  onClick={() => setSelectedConfigFile('forge-server.toml')}
                  className={`text-left px-2.5 py-1.5 border border-black flex items-center justify-between ${
                    selectedConfigFile === 'forge-server.toml' ? 'bg-[#3b4437] text-[#55ff55] font-bold' : 'bg-[#181a16] text-[#b3bcad] hover:bg-[#20241e]'
                  }`}
                >
                  <span>forge-server.toml</span>
                  <span className="text-[9px] bg-[#121411] px-1 text-[#55ffff]">WORLD</span>
                </button>
              </div>

              <div className="mt-auto bg-[#1a1e18] p-2.5 border border-black text-[11px] text-[#939e8f]">
                <div className="text-[#e5c158] font-pixel text-[10px] mb-1">💡 架构保障</div>
                使用 Rust `toml_edit` 引擎解析，保证保留原生注释、行尾空格与缩进排版。
              </div>
            </div>

            {/* 右侧配置编辑器 */}
            <div className="mc-panel p-4 md:col-span-3 flex flex-col gap-3">
              {/* 文件标题与模式切换 */}
              <div className="flex flex-wrap items-center justify-between gap-2 border-b-2 border-black pb-3">
                <div>
                  <div className="font-pixel text-sm text-[#f1f3ec] flex items-center gap-2">
                    {selectedConfigFile}
                    <span className="text-[10px] bg-[#1b2618] text-[#55ff55] px-2 py-0.5 border border-[#305224]">
                      已挂载生效
                    </span>
                  </div>
                  <div className="text-xs text-[#8e9988] font-mono-code mt-0.5">
                    文件路径: /instances/s1/config/{selectedConfigFile}
                  </div>
                </div>

                <div className="flex items-center gap-2">
                  <div className="flex border-2 border-black bg-[#151713]">
                    <button 
                      onClick={() => setConfigMode('form')}
                      className={`font-pixel text-[10px] px-3 py-1.5 ${configMode === 'form' ? 'bg-[#447a32] text-white' : 'text-[#8e9988]'}`}
                    >
                      结构化表单
                    </button>
                    <button 
                      onClick={() => setConfigMode('source')}
                      className={`font-pixel text-[10px] px-3 py-1.5 ${configMode === 'source' ? 'bg-[#447a32] text-white' : 'text-[#8e9988]'}`}
                    >
                      源码高亮 (Monaco)
                    </button>
                  </div>

                  <button 
                    onClick={() => showToastMsg(`配置 ${selectedConfigFile} 保存成功，已生成备份快照`)}
                    className="mc-btn mc-btn-green py-1.5 px-4 text-xs"
                  >
                    保存配置 (Ctrl+S)
                  </button>
                </div>
              </div>

              {/* 表单模式展示 */}
              {configMode === 'form' ? (
                <div className="flex flex-col gap-3 py-2 overflow-y-auto max-h-[500px]">
                  {configs.map((cfg, idx) => (
                    <div key={cfg.key} className="mc-panel-sub p-3.5 flex flex-col md:flex-row md:items-center justify-between gap-3">
                      <div className="flex-1">
                        <div className="flex items-center gap-2">
                          <span className="font-pixel text-xs text-[#f0f3eb]">{cfg.label}</span>
                          <span className="text-[10px] font-mono-code text-[#7d8679]">[{cfg.key}]</span>
                          {cfg.restartNeeded ? (
                            <span className="text-[9px] bg-[#331c00] text-[#ffaa00] px-1.5 py-0.5 border border-[#663800] font-pixel">
                              需重启
                            </span>
                          ) : (
                            <span className="text-[9px] bg-[#122415] text-[#55ff55] px-1.5 py-0.5 border border-[#214727] font-pixel">
                              热重载生效
                            </span>
                          )}
                        </div>
                        <div className="text-xs text-[#8e9988] mt-1 leading-relaxed">{cfg.desc}</div>
                      </div>

                      <div className="w-full md:w-60 flex justify-end">
                        {cfg.type === 'boolean' ? (
                          <button 
                            onClick={() => {
                              const newCfgs = [...configs];
                              newCfgs[idx].value = !newCfgs[idx].value;
                              setConfigs(newCfgs);
                            }}
                            className={`mc-btn text-[10px] py-1.5 px-4 ${cfg.value ? 'mc-btn-green' : 'mc-btn-gray'}`}
                          >
                            {cfg.value ? 'ENABLED (开)' : 'DISABLED (关)'}
                          </button>
                        ) : (
                          <input 
                            type="number" 
                            value={cfg.value}
                            onChange={(e) => {
                              const newCfgs = [...configs];
                              newCfgs[idx].value = Number(e.target.value);
                              setConfigs(newCfgs);
                            }}
                            className="mc-input w-full text-right"
                          />
                        )}
                      </div>
                    </div>
                  ))}
                </div>
              ) : (
                <div className="flex-1 bg-[#0d0f0c] p-3 border-2 border-black font-mono-code text-xs text-[#cfd8c7] overflow-auto h-[460px] leading-relaxed">
                  <pre className="select-text">
{`# Create Mod Configuration - ${selectedConfigFile}
# Generated by NeoForge Config Specification Engine

[stress]
  # Maximum stress capacity for kinetic networks
  # Range: 1 ~ 65536
  maxStress = ${configs[0].value}

  # Maximum distance for encased fan air pushing
  # Range: 4 ~ 64
  fanPushDistance = ${configs[1].value}

[schematics]
  # Enable Schematicannon automated construction
  enableSchematicannon = ${configs[2].value}

[logistics]
  # Trains maximum speed limit (blocks per second)
  trainMaxSpeed = ${configs[3].value}
  waterWheelRPM = ${configs[4].value}
`}
                  </pre>
                </div>
              )}
            </div>
          </div>
        )}

        {/* Tab 3: 数据与玩家 (Data & Players) */}
        {activeTab === 'data' && (
          <div className="grid grid-cols-1 md:grid-cols-3 gap-4 flex-1">
            {/* 玩家列表 */}
            <div className="mc-panel p-3.5 flex flex-col gap-3">
              <div className="font-pixel text-xs text-[#e5c158] flex items-center justify-between border-b-2 border-black pb-2">
                <span>在线玩家列表 (4/40)</span>
                <Users size={14} />
              </div>

              <div className="flex flex-col gap-2">
                {[
                  { name: 'Steve', uuid: 'e06c...f1b2', hp: 20, food: 20, xp: 48, ping: 24, dim: '主世界' },
                  { name: 'Alex', uuid: '98d2...a4e1', hp: 18, food: 19, xp: 32, ping: 35, dim: '主世界' },
                  { name: 'Notch', uuid: '069a...8033', hp: 20, food: 20, xp: 100, ping: 12, dim: '下界' },
                  { name: 'Dinnerbone', uuid: '616a...4a39', hp: 14, food: 16, xp: 15, ping: 58, dim: '主世界' },
                ].map((p, idx) => (
                  <div 
                    key={p.name}
                    className={`mc-panel-sub p-2.5 cursor-pointer border-2 ${idx === 0 ? 'border-[#55ff55] bg-[#22281e]' : 'border-black hover:border-[#4a5445]'}`}
                  >
                    <div className="flex items-center justify-between">
                      <div className="flex items-center gap-2">
                        <div className="w-6 h-6 bg-[#343e2e] border border-black flex items-center justify-center font-pixel text-[10px] text-[#e5c158]">
                          {p.name[0]}
                        </div>
                        <div>
                          <span className="font-pixel text-[11px] text-[#f1f3ec]">{p.name}</span>
                          <span className="text-[10px] text-[#7d8679] font-mono-code ml-1.5">LV.{p.xp}</span>
                        </div>
                      </div>
                      <span className="text-[10px] font-mono-code text-[#55ff55]">{p.ping}ms</span>
                    </div>

                    <div className="flex items-center justify-between text-[11px] font-mono-code text-[#8e9988] mt-2 pt-1 border-t border-[#293024]">
                      <span>❤️ {p.hp}/20  🍗 {p.food}/20</span>
                      <span className="text-[#a4ad9f]">{p.dim}</span>
                    </div>
                  </div>
                ))}
              </div>
            </div>

            {/* 玩家 NBT 背包实时检查器 */}
            <div className="mc-panel p-4 md:col-span-2 flex flex-col gap-3">
              <div className="flex items-center justify-between border-b-2 border-black pb-2">
                <div>
                  <div className="font-pixel text-xs text-[#55ff55]">玩家: Steve 的背包与末影箱</div>
                  <div className="text-[11px] text-[#7d8679] font-mono-code">UUID: e06c0753-488b-4a58-9a4f-cb5e1d52f1b2 (数据源: Bridge 实时快照)</div>
                </div>
                <div className="flex gap-2">
                  <button className="mc-btn mc-btn-gray text-[10px] py-1 px-2.5">
                    复制 NBT
                  </button>
                  <button className="mc-btn mc-btn-red text-[10px] py-1 px-2.5">
                    踢出玩家
                  </button>
                </div>
              </div>

              {/* 3x9 背包与快捷栏 */}
              <div className="bg-[#151713] p-4 border-2 border-black flex flex-col items-center gap-3">
                <div className="text-[10px] font-pixel text-[#8e9988] self-start">主物品栏 (INVENTORY 3x9)</div>
                <div className="grid grid-cols-9 gap-1.5">
                  {Array.from({ length: 27 }).map((_, i) => {
                    const item = inventoryItems.find((it) => it.index === i);
                    return (
                      <div 
                        key={i} 
                        className="mc-slot"
                        onMouseEnter={(e) => {
                          if (item) {
                            const rect = e.currentTarget.getBoundingClientRect();
                            setTooltipPos({ x: rect.right + 10, y: rect.top });
                            setHoveredItem(item);
                          }
                        }}
                        onMouseLeave={() => setHoveredItem(null)}
                      >
                        {item && (
                          <div className="flex flex-col items-center justify-center w-full h-full select-none">
                            <span className="text-xl">{item.icon}</span>
                            {item.count > 1 && (
                              <span className="absolute bottom-0.5 right-1 font-pixel text-[9px] text-white drop-shadow-[1px_1px_0px_#000]">
                                {item.count}
                              </span>
                            )}
                          </div>
                        )}
                      </div>
                    );
                  })}
                </div>

                <div className="text-[10px] font-pixel text-[#8e9988] self-start mt-2">底部快捷栏 (HOTBAR 1x9)</div>
                <div className="grid grid-cols-9 gap-1.5">
                  {Array.from({ length: 9 }).map((_, i) => (
                    <div key={`hotbar-${i}`} className="mc-slot">
                      {i === 0 && <span className="text-xl">🗡️</span>}
                      {i === 1 && <span className="text-xl">⛏️</span>}
                      {i === 2 && <span className="text-xl">🍎</span>}
                    </div>
                  ))}
                </div>
              </div>

              <div className="text-xs text-[#8e9988] font-mono-code bg-[#191d17] p-3 border border-[#2b3326]">
                <div className="text-[#55ffff] font-pixel text-[10px] mb-1">🎮 只读保护机制</div>
                根据系统设计规范，在线玩家 NBT 数据为只读快照，避免覆写内存导致丢档回档。修改玩家属性优先走游戏内指令通道。
              </div>
            </div>
          </div>
        )}

        {/* Tab 4: 备份管理 (Backup) */}
        {activeTab === 'backup' && (
          <div className="mc-panel p-4 flex flex-col gap-4">
            <div className="flex flex-wrap items-center justify-between gap-2 border-b-2 border-black pb-3">
              <div>
                <div className="font-pixel text-sm text-[#e5c158]">世界归档与灾难恢复</div>
                <div className="text-xs text-[#8e9988] font-mono-code mt-0.5">采用 Tar + Zstandard 多线程并发无损高压缩引擎</div>
              </div>
              <button 
                onClick={() => {
                  showToastMsg('正在创建停服备份: backup_s1_20261104.tar.zst ...');
                }}
                className="mc-btn mc-btn-green py-2 px-4 text-xs flex items-center gap-1.5"
              >
                <Archive size={14} /> 立即创建停服备份
              </button>
            </div>

            <div className="flex flex-col gap-2">
              {[
                { name: 'backup_neoforge_s1_20261104_1200.tar.zst', size: '1.42 GB', ratio: '3.12x', time: '2026-11-04 12:00:22', status: 'VERIFIED (校验通过)' },
                { name: 'backup_neoforge_s1_20261103_0400.tar.zst', size: '1.39 GB', ratio: '3.15x', time: '2026-11-03 04:00:00', status: 'VERIFIED (校验通过)' },
                { name: 'backup_neoforge_s1_20261102_0400.tar.zst', size: '1.35 GB', ratio: '3.20x', time: '2026-11-02 04:00:00', status: 'VERIFIED (校验通过)' },
              ].map((b) => (
                <div key={b.name} className="mc-panel-sub p-3 flex flex-wrap items-center justify-between gap-3">
                  <div>
                    <div className="font-pixel text-xs text-[#f1f3ec]">{b.name}</div>
                    <div className="text-xs text-[#7d8679] font-mono-code mt-1">
                      备份时间: {b.time} | 压缩率: {b.ratio} | 状态: <span className="text-[#55ff55]">{b.status}</span>
                    </div>
                  </div>

                  <div className="flex items-center gap-2">
                    <span className="font-pixel text-xs text-[#e5c158] mr-2">{b.size}</span>
                    <button 
                      onClick={() => showToastMsg(`下载备份 ${b.name}`)}
                      className="mc-btn mc-btn-gray text-[10px] py-1 px-3"
                    >
                      下载
                    </button>
                    <button 
                      onClick={() => {
                        setDialogInfo({
                          open: true,
                          title: '确认回滚世界存档？',
                          desc: `将使用 ${b.name} 覆盖当前世界文件。系统在回滚前将自动生成安全保护备份。`,
                          onConfirm: () => showToastMsg('已启动世界恢复任务流水线')
                        });
                      }}
                      className="mc-btn mc-btn-red text-[10px] py-1 px-3"
                    >
                      一键回滚
                    </button>
                  </div>
                </div>
              ))}
            </div>
          </div>
        )}

        {/* Tab 5: 任务中心 (Jobs) */}
        {activeTab === 'jobs' && (
          <div className="mc-panel p-4 flex flex-col gap-3">
            <div className="font-pixel text-sm text-[#e5c158] border-b-2 border-black pb-2">
              异步持久化长任务中心 (JobRunner)
            </div>
            <div className="flex flex-col gap-2">
              {[
                { id: 'job-101', name: 'CurseForge 整合包自动解压与Loader安装', status: 'SUCCEEDED', progress: 100, time: '2026-11-04 11:20:10' },
                { id: 'job-102', name: '全维度 Region 文件修剪与冗余清理', status: 'SUCCEEDED', progress: 100, time: '2026-11-03 23:00:00' },
                { id: 'job-103', name: '停服完整快照备份 (s1_world)', status: 'SUCCEEDED', progress: 100, time: '2026-11-03 04:00:15' },
              ].map((job) => (
                <div key={job.id} className="mc-panel-sub p-3 flex items-center justify-between">
                  <div>
                    <div className="font-pixel text-xs text-[#e8ece1]">{job.name}</div>
                    <div className="text-[11px] text-[#7d8679] font-mono-code mt-1">
                      任务ID: {job.id} | 完成时间: {job.time}
                    </div>
                  </div>
                  <div className="flex items-center gap-3">
                    <span className="text-[10px] font-pixel bg-[#162914] text-[#55ff55] px-2 py-1 border border-[#2b5927]">
                      {job.status}
                    </span>
                  </div>
                </div>
              ))}
            </div>
          </div>
        )}

      </main>

      {/* 底部版权与架构声明 */}
      <footer className="bg-[#171a15] border-t-2 border-black px-4 py-2.5 text-center text-xs text-[#737c6f] font-mono-code flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2">
          <span>MCS Prototype v0.1</span>
          <span>•</span>
          <span>Rust + React + Tailwind CSS</span>
          <span>•</span>
          <span className="text-[#55ff55]">NeoForge Bridge Ready</span>
        </div>
        <div className="text-[11px]">
          鉴权体系: <span className="text-[#e5c158]">Mini-Auth SSO (Domain=.kczhang.x)</span>
        </div>
      </footer>

      {/* 经典 Minecraft 物品 Tooltip */}
      {hoveredItem && (
        <div 
          className="mc-tooltip fixed pointer-events-none"
          style={{ left: `${tooltipPos.x}px`, top: `${tooltipPos.y}px` }}
        >
          <div className={`font-pixel text-xs mb-1 ${
            hoveredItem.rarity === 'epic' ? 'text-[#ff55ff]' :
            hoveredItem.rarity === 'rare' ? 'text-[#55ffff]' : 'text-[#ffffff]'
          }`}>
            {hoveredItem.name}
          </div>
          {hoveredItem.enchants && (
            <div className="flex flex-col text-[11px] text-[#aaaaff] font-mono-code mb-1">
              {hoveredItem.enchants.map((enc) => (
                <div key={enc}>{enc}</div>
              ))}
            </div>
          )}
          {hoveredItem.lore.map((l, i) => (
            <div key={i} className="text-[11px] text-[#aaaaaa] font-mono-code leading-relaxed">
              {l}
            </div>
          ))}
          <div className="text-[10px] text-[#555555] font-mono-code mt-1.5 pt-1 border-t border-[#331155]">
            {hoveredItem.id}
          </div>
        </div>
      )}

      {/* MC 风格通用确认模态框 */}
      {dialogInfo && dialogInfo.open && (
        <div className="fixed inset-0 bg-black/75 z-50 flex items-center justify-center p-4">
          <div className="mc-panel max-w-md w-full p-5 flex flex-col gap-4 animate-in fade-in zoom-in-95 duration-100">
            <div className="font-pixel text-sm text-[#e5c158] flex items-center gap-2 border-b-2 border-black pb-2">
              <AlertTriangle size={16} className="text-[#ffaa00]" />
              {dialogInfo.title}
            </div>
            <p className="text-xs text-[#cfd8c7] leading-relaxed font-mono-code">
              {dialogInfo.desc}
            </p>
            <div className="flex justify-end gap-2 mt-2">
              <button 
                onClick={() => setDialogInfo(null)}
                className="mc-btn mc-btn-gray py-2 px-4 text-xs"
              >
                取消
              </button>
              <button 
                onClick={() => {
                  dialogInfo.onConfirm?.();
                  setDialogInfo(null);
                }}
                className="mc-btn mc-btn-red py-2 px-4 text-xs"
              >
                确认执行
              </button>
            </div>
          </div>
        </div>
      )}

      {/* MC 风格 Toast 浮窗 */}
      {toast && (
        <div className="fixed bottom-12 right-6 z-50 mc-panel bg-[#1d2b1a] border-2 border-[#55ff55] p-3 flex items-center gap-2.5 shadow-2xl animate-in slide-in-from-bottom-2">
          <CheckCircle2 size={16} className="text-[#55ff55]" />
          <span className="font-pixel text-xs text-[#f1f3ec]">{toast}</span>
        </div>
      )}
    </div>
  );
}
