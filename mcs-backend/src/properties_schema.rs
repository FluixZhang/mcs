//! Static, documented schema of Minecraft `server.properties` keys.
//!
//! This table is the single source of truth for the per-instance properties API
//! ([`crate::api_properties`]). It drives the structured editor, per-key
//! validation, version gating and the "常用配置" (important) tab. It is
//! deliberately data-only: no IO, no process state, so it is trivially testable
//! and cannot drift into owning an instance.
//!
//! # Fields
//! * `key` / `label` / `description` — the exact property name, a short Chinese
//!   name and a Chinese explanation of what the value actually does.
//! * `group` — the UI section (`network` | `gameplay` | `world` | `security` |
//!   `performance` | `advanced`).
//! * `ty` — `bool` | `int` | `string` | `enum`. `int` entries carry inclusive
//!   `min`/`max`; `enum` entries carry `options` with Chinese labels.
//! * `default` — the value a fresh vanilla server writes. Purely informational.
//! * `important` — shown in the "常用配置" tab.
//! * `sensitive` — the value must never be echoed back in plaintext (masked as
//!   `value: null` + `has_value` by the API). Currently only `rcon.password`.
//! * `since` — the minimum Minecraft release in which the key is meaningful.
//!
//! # Honesty about versions
//! The platform baseline is **1.7.10**: every key that predates it uses that as
//! its `since`. Where the exact release a key was introduced is uncertain, the
//! entry carries an inline comment saying so; a conservative value plus an
//! explicit note is preferred over invented precision. `since` is used to mark
//! an entry `supported: false` for an older instance, never to hide it. Keys
//! that were later *removed* from vanilla `server.properties` are reported by
//! [`key_removed`]/[`key_removed_in`] and gated the same way.
//!
//! # Version-dependent value formats
//! Key *existence* is not the only thing that changed between releases: the
//! accepted *value format* of several keys did too. Those keys resolve their
//! option set, description, default and validation through the version-aware
//! helpers in this module ([`enum_options_for`], [`description_for`],
//! [`default_for`], [`validate_enum_value`]) instead of the static table. The
//! Minecraft Wiki `server.properties` history is the source of truth:
//! * **1.14 (18w48a):** "`difficulty` and `gamemode` settings now accept string
//!   names; integer values are still allowed as legacy option." → ≤ 1.13.2 is
//!   numeric, names are only guaranteed from 1.14 (numeric stays accepted).
//! * **1.8:** `gamemode` value `3` (spectator) is introduced.
//! * **1.13:** the `customized` `level-type` "is now the same as default".
//! * **1.16:** removed the `buffet`, `default_1_1` and `customized`
//!   `level-type` options.
//! * **1.19 (22w11a):** "`level-type`'s now accept world preset ID instead."
//!
//!
//! # `requires_restart`
//! The vanilla dedicated server reads `server.properties` once at startup and
//! never watches the file, so a *file* edit is only observed after a restart for
//! every key. `requires_restart` is therefore `true` throughout; the UI still
//! shows it so an operator editing a running server knows the change is not
//! live yet.

use serde::Serialize;

/// UI section a property belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PropertyGroup {
    Network,
    Gameplay,
    World,
    Security,
    Performance,
    Advanced,
}

/// Value type, which selects the editor control and the validation rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PropertyType {
    Bool,
    Int,
    String,
    Enum,
}

/// One allowed value of an `enum` property, with its Chinese display label.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct EnumOption {
    pub value: &'static str,
    pub label: &'static str,
}

/// A single documented `server.properties` key.
#[derive(Debug, Clone, Copy)]
pub struct PropertySpec {
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub group: PropertyGroup,
    pub ty: PropertyType,
    pub default: &'static str,
    pub important: bool,
    pub requires_restart: bool,
    pub since: &'static str,
    pub sensitive: bool,
    /// Inclusive lower bound, only meaningful for [`PropertyType::Int`].
    pub min: Option<i64>,
    /// Inclusive upper bound, only meaningful for [`PropertyType::Int`].
    pub max: Option<i64>,
    /// Allowed values, only meaningful for [`PropertyType::Enum`]. This is the
    /// *canonical* (newest) set; for keys whose accepted format changed between
    /// releases, use [`enum_options_for`], which returns the set for a given
    /// Minecraft version.
    pub options: &'static [EnumOption],
}

// The option sets below are *per version band*. `server.properties` changed the
// accepted value format of these three keys (see the module docs for the wiki
// citations); the version-aware helpers further down select the right band.

/// Numeric `gamemode` values for 1.7.10–1.7.x (spectator did not exist yet).
const GAMEMODE_NUMERIC_3: &[EnumOption] = &[
    EnumOption { value: "0", label: "生存（survival）" },
    EnumOption { value: "1", label: "创造（creative）" },
    EnumOption { value: "2", label: "冒险（adventure）" },
];

/// Numeric `gamemode` values for 1.8–1.13.2 (spectator = 3 added in 1.8).
const GAMEMODE_NUMERIC_4: &[EnumOption] = &[
    EnumOption { value: "0", label: "生存（survival）" },
    EnumOption { value: "1", label: "创造（creative）" },
    EnumOption { value: "2", label: "冒险（adventure）" },
    EnumOption { value: "3", label: "旁观（spectator，自 1.8 起）" },
];

/// String `gamemode` names for 1.14+ (18w48a).
const GAMEMODE_NAMES: &[EnumOption] = &[
    EnumOption { value: "survival", label: "生存" },
    EnumOption { value: "creative", label: "创造" },
    EnumOption { value: "adventure", label: "冒险" },
    EnumOption { value: "spectator", label: "旁观" },
];

/// Numeric `difficulty` values for ≤ 1.13.2.
const DIFFICULTY_NUMERIC: &[EnumOption] = &[
    EnumOption { value: "0", label: "和平（peaceful）" },
    EnumOption { value: "1", label: "简单（easy）" },
    EnumOption { value: "2", label: "普通（normal）" },
    EnumOption { value: "3", label: "困难（hard）" },
];

/// String `difficulty` names for 1.14+ (18w48a).
const DIFFICULTY_NAMES: &[EnumOption] = &[
    EnumOption { value: "peaceful", label: "和平" },
    EnumOption { value: "easy", label: "简单" },
    EnumOption { value: "normal", label: "普通" },
    EnumOption { value: "hard", label: "困难" },
];

/// Legacy `level-type` names for 1.7.10–1.15.2. `CUSTOMIZED` (equal to
/// `DEFAULT` since 1.13), `BUFFET` and `DEFAULT_1_1` were only removed in 1.16
/// (wiki history), so this full set is both displayed and accepted for the
/// whole band.
const LEVEL_TYPE_LEGACY_7: &[EnumOption] = &[
    EnumOption { value: "DEFAULT", label: "默认" },
    EnumOption { value: "FLAT", label: "超平坦" },
    EnumOption { value: "LARGEBIOMES", label: "大型生物群系" },
    EnumOption { value: "AMPLIFIED", label: "放大化" },
    EnumOption { value: "CUSTOMIZED", label: "自定义" },
    EnumOption { value: "BUFFET", label: "单一生物群系（buffet）" },
    EnumOption { value: "DEFAULT_1_1", label: "默认（1.1 世界类型）" },
];

/// Legacy `level-type` names for 1.16–1.18.2. The wiki history says 1.16
/// "Removed the buffet/default_1_1/customized option for level-type", so only
/// these four remain and `CUSTOMIZED` is no longer accepted in this band.
const LEVEL_TYPE_LEGACY_4: &[EnumOption] = &[
    EnumOption { value: "DEFAULT", label: "默认" },
    EnumOption { value: "FLAT", label: "超平坦" },
    EnumOption { value: "LARGEBIOMES", label: "大型生物群系" },
    EnumOption { value: "AMPLIFIED", label: "放大化" },
];

/// World preset IDs for 1.19+ (22w11a).
const LEVEL_TYPE_PRESET: &[EnumOption] = &[
    EnumOption { value: "minecraft:normal", label: "默认" },
    EnumOption { value: "minecraft:flat", label: "超平坦" },
    EnumOption { value: "minecraft:large_biomes", label: "大型生物群系" },
    EnumOption { value: "minecraft:amplified", label: "放大化" },
    EnumOption { value: "minecraft:single_biome_surface", label: "单一生物群系" },
];

/// The documented schema. Order is the display order within a group; the
/// "常用配置" tab keeps the relative order of the `important` entries.
pub static SCHEMA: &[PropertySpec] = &[
    // ---------------------------------------------------------------- network
    PropertySpec {
        key: "server-port",
        label: "监听端口",
        description: "服务器监听的 TCP 端口。客户端通过该端口连接；修改后需重启，并确保防火墙与端口映射已放行。",
        group: PropertyGroup::Network,
        ty: PropertyType::Int,
        default: "25565",
        important: true,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: Some(1),
        max: Some(65535),
        options: &[],
    },
    PropertySpec {
        key: "server-ip",
        label: "绑定地址",
        description: "服务器绑定的本机 IP 地址；留空表示监听所有网卡。通常无需修改。",
        group: PropertyGroup::Network,
        ty: PropertyType::String,
        default: "",
        important: false,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "network-compression-threshold",
        label: "网络压缩阈值",
        description: "数据包大于该字节数时才启用压缩；-1 表示禁用压缩，0 表示全部压缩。默认 256。",
        group: PropertyGroup::Network,
        ty: PropertyType::Int,
        default: "256",
        important: false,
        requires_restart: true,
        // 网络压缩大约随 1.8 引入；此处取 1.8，若确有更早版本可下调。
        since: "1.8",
        sensitive: false,
        min: Some(-1),
        max: Some(2147483647),
        options: &[],
    },
    PropertySpec {
        key: "enable-query",
        label: "启用查询协议",
        description: "是否启用 GameSpy4 查询协议，供第三方工具读取服务器信息。",
        group: PropertyGroup::Network,
        ty: PropertyType::Bool,
        default: "false",
        important: false,
        requires_restart: true,
        // Query 协议引入版本存疑，保守使用平台基线。
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "query.port",
        label: "查询端口",
        description: "GameSpy4 查询协议监听的端口。",
        group: PropertyGroup::Network,
        ty: PropertyType::Int,
        default: "25565",
        important: false,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: Some(1),
        max: Some(65535),
        options: &[],
    },
    PropertySpec {
        key: "enable-rcon",
        label: "启用 RCON",
        description: "是否启用远程控制台（RCON）。开启前请务必设置强 rcon.password。",
        group: PropertyGroup::Network,
        ty: PropertyType::Bool,
        default: "false",
        important: false,
        requires_restart: true,
        // RCON 引入版本存疑，保守使用平台基线。
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "rcon.port",
        label: "RCON 端口",
        description: "RCON 远程控制台监听的 TCP 端口。",
        group: PropertyGroup::Network,
        ty: PropertyType::Int,
        default: "25575",
        important: false,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: Some(1),
        max: Some(65535),
        options: &[],
    },
    PropertySpec {
        key: "rcon.password",
        label: "RCON 密码",
        description: "RCON 连接密码。留空会禁用 RCON（即使 enable-rcon=true）。请使用强密码；该值不会在界面上明文显示。",
        group: PropertyGroup::Network,
        ty: PropertyType::String,
        default: "",
        important: false,
        requires_restart: true,
        since: "1.7.10",
        sensitive: true,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "prevent-proxy-connections",
        label: "阻止代理连接",
        description: "是否启用 Mojang 的代理检测，阻止通过代理/VPN 的连接。部分正常玩家也可能被误判。",
        group: PropertyGroup::Network,
        ty: PropertyType::Bool,
        default: "false",
        important: false,
        requires_restart: true,
        // 1.11（16w38a）引入 prevent-proxy-connections；1.10.2 及以前无此键。
        since: "1.11",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "enable-status",
        label: "公开服务器状态",
        description: "是否在服务器列表中公开服务器状态（在线人数、MOTD 等）。关闭后服务器仍可连接，但列表显示为离线。",
        group: PropertyGroup::Network,
        ty: PropertyType::Bool,
        default: "true",
        important: false,
        requires_restart: true,
        // 1.16（20w18a）引入 enable-status；1.13/1.14 均无此键。
        since: "1.16",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    // --------------------------------------------------------------- gameplay
    PropertySpec {
        key: "max-players",
        label: "玩家数量上限",
        description: "允许同时在线的最大玩家数（包含 OP）。达到上限后新玩家会被拒绝进入。",
        group: PropertyGroup::Gameplay,
        ty: PropertyType::Int,
        default: "20",
        important: true,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: Some(0),
        max: Some(2147483647),
        options: &[],
    },
    PropertySpec {
        key: "motd",
        label: "服务器描述",
        description: "显示在多人游戏列表中的服务器描述（MOTD）。支持 § 颜色代码。",
        group: PropertyGroup::Gameplay,
        ty: PropertyType::String,
        default: "A Minecraft Server",
        important: true,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "difficulty",
        label: "游戏难度",
        description: "世界的默认游戏难度。影响怪物伤害与饥饿机制。",
        group: PropertyGroup::Gameplay,
        ty: PropertyType::Enum,
        default: "easy",
        important: true,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: DIFFICULTY_NAMES,
    },
    PropertySpec {
        key: "gamemode",
        label: "默认游戏模式",
        description: "玩家首次进入服务器时的默认游戏模式。旁观模式自 1.8 起可用。",
        group: PropertyGroup::Gameplay,
        ty: PropertyType::Enum,
        default: "survival",
        important: true,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: GAMEMODE_NAMES,
    },
    PropertySpec {
        key: "pvp",
        label: "允许玩家对战",
        description: "是否允许玩家之间互相造成伤害（PVP）。",
        group: PropertyGroup::Gameplay,
        ty: PropertyType::Bool,
        default: "true",
        important: true,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "allow-flight",
        label: "允许飞行",
        description: "是否允许玩家在生存模式下飞行。关闭时使用飞行类模组可能被判定为作弊而踢出。",
        group: PropertyGroup::Gameplay,
        ty: PropertyType::Bool,
        default: "false",
        important: true,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "enable-command-block",
        label: "启用命令方块",
        description: "是否允许使用命令方块。关闭后命令方块不会执行。",
        group: PropertyGroup::Gameplay,
        ty: PropertyType::Bool,
        default: "false",
        important: true,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "spawn-animals",
        label: "生成动物",
        description: "是否自然生成动物（被动型生物）。",
        group: PropertyGroup::Gameplay,
        ty: PropertyType::Bool,
        default: "true",
        important: true,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "spawn-monsters",
        label: "生成怪物",
        description: "是否自然生成敌对生物（怪物）。",
        group: PropertyGroup::Gameplay,
        ty: PropertyType::Bool,
        default: "true",
        important: true,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "spawn-npcs",
        label: "生成村民",
        description: "是否生成村民等 NPC。",
        group: PropertyGroup::Gameplay,
        ty: PropertyType::Bool,
        default: "true",
        important: true,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "player-idle-timeout",
        label: "玩家挂机踢出",
        description: "玩家无操作超过该分钟数后被自动踢出；0 表示不踢出。",
        group: PropertyGroup::Gameplay,
        ty: PropertyType::Int,
        default: "0",
        important: true,
        requires_restart: true,
        // player-idle-timeout 约在 1.7.6 引入，基线 1.7.10 已包含。
        since: "1.7.10",
        sensitive: false,
        min: Some(0),
        max: Some(2147483647),
        options: &[],
    },
    PropertySpec {
        key: "hide-online-players",
        label: "隐藏在线玩家",
        description: "是否在服务器列表中隐藏在线玩家名单（自 1.18 起）。",
        group: PropertyGroup::Gameplay,
        ty: PropertyType::Bool,
        default: "false",
        important: true,
        requires_restart: true,
        // 1.18（21w44a）引入 hide-online-players；1.17.1 无此键。
        since: "1.18",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "force-gamemode",
        label: "强制游戏模式",
        description: "是否强制玩家进入服务器时使用默认游戏模式，忽略其上次的模式。",
        group: PropertyGroup::Gameplay,
        ty: PropertyType::Bool,
        default: "false",
        important: false,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "hardcore",
        label: "极限模式",
        description: "是否开启极限模式：玩家死亡后转为旁观者。",
        group: PropertyGroup::Gameplay,
        ty: PropertyType::Bool,
        default: "false",
        important: false,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "spawn-protection",
        label: "出生点保护边长",
        description: "出生点保护区的边长（实际保护区为 2x+1 的正方形），非 OP 无法在此区域破坏或放置方块；0 表示关闭保护（自 1.5 / 13w05a 起）。",
        group: PropertyGroup::Gameplay,
        ty: PropertyType::Int,
        default: "16",
        important: false,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: Some(0),
        max: Some(2147483647),
        options: &[],
    },
    PropertySpec {
        key: "broadcast-console-to-ops",
        label: "向 OP 广播控制台",
        description: "是否将控制台命令的输出广播给在线 OP。",
        group: PropertyGroup::Gameplay,
        ty: PropertyType::Bool,
        default: "true",
        important: false,
        requires_restart: true,
        // 1.8 引入 broadcast-console-to-ops；1.7.10 无此键。
        since: "1.8",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "broadcast-rcon-to-ops",
        label: "向 OP 广播 RCON",
        description: "是否将 RCON 命令的输出广播给在线 OP。",
        group: PropertyGroup::Gameplay,
        ty: PropertyType::Bool,
        default: "true",
        important: false,
        requires_restart: true,
        // 引入版本存疑，保守使用平台基线。
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    // ------------------------------------------------------------------ world
    PropertySpec {
        key: "level-name",
        label: "世界名称",
        description: "世界名称固定为 world，不允许修改。缺省时也使用 world；其他值会阻止启动，原始配置仅允许恢复为 world。",
        group: PropertyGroup::World,
        ty: PropertyType::String,
        default: "world",
        important: true,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "level-seed",
        label: "世界种子",
        description: "生成世界所用的种子；留空则随机生成。仅在生成新世界时生效。",
        group: PropertyGroup::World,
        ty: PropertyType::String,
        default: "",
        important: true,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "level-type",
        label: "世界类型",
        description: "世界生成器类型。1.16 起使用命名空间小写值（minecraft:normal 等），1.15 及以前使用大写旧值（DEFAULT 等）。",
        group: PropertyGroup::World,
        ty: PropertyType::Enum,
        default: "minecraft:normal",
        important: true,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: LEVEL_TYPE_PRESET,
    },
    PropertySpec {
        key: "generate-structures",
        label: "生成结构",
        description: "是否在世界中生成村庄、要塞等结构。",
        group: PropertyGroup::World,
        ty: PropertyType::Bool,
        default: "true",
        important: true,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "allow-nether",
        label: "允许下界",
        description: "是否允许玩家进入下界（地狱）维度。",
        group: PropertyGroup::World,
        ty: PropertyType::Bool,
        default: "true",
        important: true,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "max-world-size",
        label: "世界边界半径",
        description: "世界边界（World Border）的最大半径，单位为方块。",
        group: PropertyGroup::World,
        ty: PropertyType::Int,
        default: "29999984",
        important: true,
        requires_restart: true,
        // 世界边界大约随 1.8 引入；版本存疑，保守取 1.8。
        since: "1.8",
        sensitive: false,
        min: Some(1),
        max: Some(29999984),
        options: &[],
    },
    PropertySpec {
        key: "generator-settings",
        label: "自定义生成器设置",
        description: "用于自定义世界生成的 JSON 字符串；格式随版本与 level-type 变化（1.8–1.15 为超平坦层设置，1.16+ 为世界预设参数），留空使用默认。",
        group: PropertyGroup::World,
        ty: PropertyType::String,
        default: "",
        important: false,
        requires_restart: true,
        // Wiki 历史称 1.8（14w17a）引入，但实测 1.7.10 服务端 jar 的
        // DedicatedServer 类（lt.class）在读取 level-type 之后即以
        // properties.get("generator-settings", "") 读取该键，且本机 1.7.10 实例
        // 由服务端生成的 server.properties 已含该键，故 since 取 1.7.10。
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "max-build-height",
        label: "最大建筑高度",
        description: "世界最大建筑高度。1.13 起该值被固定为 256，1.17（20w49a）已从 server.properties 中移除本项。",
        group: PropertyGroup::World,
        ty: PropertyType::Int,
        default: "256",
        important: false,
        requires_restart: true,
        // 1.2.1（12w07a）引入，1.17（20w49a）移除（见 key_removed_in）。
        since: "1.7.10",
        sensitive: false,
        min: Some(0),
        max: Some(2147483647),
        options: &[],
    },
    // --------------------------------------------------------------- security
    PropertySpec {
        key: "online-mode",
        label: "正版验证",
        description: "是否通过 Mojang 会话服务验证玩家正版身份。开启后离线/未验证客户端无法进入。",
        group: PropertyGroup::Security,
        ty: PropertyType::Bool,
        default: "true",
        important: true,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "white-list",
        label: "启用白名单",
        description: "是否仅允许白名单中的玩家进入服务器。需配合 whitelist.json 使用。",
        group: PropertyGroup::Security,
        ty: PropertyType::Bool,
        default: "false",
        important: true,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "enforce-whitelist",
        label: "强制白名单",
        description: "重新加载白名单或向白名单添加玩家时，是否立即踢出不在白名单中的在线玩家。",
        group: PropertyGroup::Security,
        ty: PropertyType::Bool,
        default: "false",
        important: true,
        requires_restart: true,
        // 1.13 引入 enforce-whitelist；1.12.2 无此键。
        since: "1.13",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "enforce-secure-profile",
        label: "强制安全聊天签名",
        description: "是否要求玩家使用 Mojang 签名的公钥才能聊天（自 1.19 起）。关闭后未签名客户端也能聊天。",
        group: PropertyGroup::Security,
        ty: PropertyType::Bool,
        default: "true",
        important: true,
        requires_restart: true,
        since: "1.19",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "op-permission-level",
        label: "OP 权限等级",
        description: "授予 OP 时使用的默认权限等级（1~4）。",
        group: PropertyGroup::Security,
        ty: PropertyType::Int,
        default: "4",
        important: false,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: Some(0),
        max: Some(4),
        options: &[],
    },
    PropertySpec {
        key: "function-permission-level",
        label: "函数权限等级",
        description: "数据包函数执行时使用的默认权限等级（自 1.14.4 起）。",
        group: PropertyGroup::Security,
        ty: PropertyType::Int,
        default: "2",
        important: false,
        requires_restart: true,
        // 1.14.4（Pre-Release 4）引入 function-permission-level；1.13.2 无此键。
        since: "1.14.4",
        sensitive: false,
        min: Some(1),
        max: Some(4),
        options: &[],
    },
    PropertySpec {
        key: "log-ips",
        label: "记录玩家 IP",
        description: "是否在服务器日志中记录玩家 IP 地址。",
        group: PropertyGroup::Security,
        ty: PropertyType::Bool,
        default: "true",
        important: false,
        requires_restart: true,
        // 1.20.2（23w31a）引入 log-ips；1.20.1 无此键。
        since: "1.20.2",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    // ------------------------------------------------------------ performance
    PropertySpec {
        key: "view-distance",
        label: "视距",
        description: "服务器发送给客户端的区块视距（以区块为单位），影响带宽与性能。",
        group: PropertyGroup::Performance,
        ty: PropertyType::Int,
        default: "10",
        important: true,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: Some(3),
        max: Some(32),
        options: &[],
    },
    PropertySpec {
        key: "simulation-distance",
        label: "模拟距离",
        description: "服务器模拟实体与方块刻的区块距离（自 1.18 起），影响性能。默认与视距相同。",
        group: PropertyGroup::Performance,
        ty: PropertyType::Int,
        default: "10",
        important: true,
        requires_restart: true,
        since: "1.18",
        sensitive: false,
        min: Some(3),
        max: Some(32),
        options: &[],
    },
    PropertySpec {
        key: "sync-chunk-writes",
        label: "同步区块写入",
        description: "是否同步（阻塞）将区块数据写入磁盘。关闭可提升性能，但崩溃时可能丢失最近的数据。",
        group: PropertyGroup::Performance,
        ty: PropertyType::Bool,
        default: "true",
        important: true,
        requires_restart: true,
        // 1.16（20w14a）引入 sync-chunk-writes；1.13/1.14 均无此键。
        since: "1.16",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "max-tick-time",
        label: "最大单刻耗时",
        description: "单次 tick 超过该毫秒数时服务器判定为卡死并关闭；-1（以及自 1.8 / 14w32a 起的 1）表示禁用看门狗。",
        group: PropertyGroup::Performance,
        ty: PropertyType::Int,
        default: "60000",
        important: false,
        requires_restart: true,
        // 1.8 引入；1.7.10 无此键。
        since: "1.8",
        sensitive: false,
        min: Some(-1),
        // Wiki 明确其取值范围为 -1 或 0–(2^63-1)（Java long）。
        max: Some(i64::MAX),
        options: &[],
    },
    PropertySpec {
        key: "use-native-transport",
        label: "使用本地网络传输",
        description: "是否启用针对 Linux 优化的 epoll 网络传输。",
        group: PropertyGroup::Performance,
        ty: PropertyType::Bool,
        default: "true",
        important: false,
        requires_restart: true,
        // 1.8 引入 use-native-transport；1.7.10 无此键。
        since: "1.8",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    // ---------------------------------------------------------------- advanced
    PropertySpec {
        key: "pause-when-empty-seconds",
        label: "空服暂停秒数",
        description: "服务器在无玩家在线并经过该秒数后暂停（停止 tick 并停止读取控制台）。平台会在启动时确保本实例的值为 0，使空服仍持续处理控制台命令与遥测数据；请勿手动改回大于 0 的值，否则实例会停止响应控制台。",
        group: PropertyGroup::Advanced,
        ty: PropertyType::Int,
        default: "60",
        important: true,
        requires_restart: true,
        since: "1.21.2",
        sensitive: false,
        min: Some(0),
        max: Some(2147483647),
        options: &[],
    },
    PropertySpec {
        key: "enable-jmx-monitoring",
        label: "启用 JMX 监控",
        description: "是否暴露 JMX 监控 MBean。",
        group: PropertyGroup::Advanced,
        ty: PropertyType::Bool,
        default: "false",
        important: false,
        requires_restart: true,
        // 引入版本存疑，暂取 1.16。
        since: "1.16",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "resource-pack",
        label: "资源包地址",
        description: "提示客户端下载的资源包 URL；留空表示不使用服务器资源包。资源包大小上限随版本变化（1.15 前 50 MiB、1.15 起 100 MiB、1.18 RC1 起 250 MiB）。",
        group: PropertyGroup::Advanced,
        ty: PropertyType::String,
        default: "",
        important: false,
        requires_restart: true,
        since: "1.7.10",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
    PropertySpec {
        key: "resource-pack-sha1",
        label: "资源包 SHA1",
        description: "资源包文件的 SHA1 校验值（小写十六进制），用于客户端校验下载完整性。",
        group: PropertyGroup::Advanced,
        ty: PropertyType::String,
        default: "",
        important: false,
        requires_restart: true,
        // 1.9 引入 resource-pack-sha1；1.8.9 无此键。
        since: "1.9",
        sensitive: false,
        min: None,
        max: None,
        options: &[],
    },
];

/// The minimum Minecraft version for which the structured widget is offered.
pub const BASELINE_VERSION: (u32, u32, u32) = (1, 7, 10);

/// Look up a documented key. `None` means the key is unknown to the schema and
/// must be rejected by the structured API (it stays editable only as raw text).
pub fn find_spec(key: &str) -> Option<&'static PropertySpec> {
    SCHEMA.iter().find(|spec| spec.key == key)
}

/// Parse a dotted release version into `(major, minor, patch)`. A missing minor
/// or patch defaults to `0`; anything that is not a 1–3 segment numeric version
/// (e.g. an empty string or a snapshot suffix) returns `None`.
pub fn parse_version(version: &str) -> Option<(u32, u32, u32)> {
    let mut parts = version.trim().split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// The release in which `spec` was removed from vanilla `server.properties`,
/// if any. Source: Minecraft Wiki `server.properties` history (see the module
/// docs). Keys that still exist return `None`.
pub fn key_removed_in(spec: &PropertySpec) -> Option<&'static str> {
    match spec.key {
        // 1.17 (20w49a) removed `max-build-height` (fixed at 256 since 1.13).
        "max-build-height" => Some("1.17"),
        // 1.21.2 (24w33a) removed `spawn-animals` and `spawn-npcs`.
        "spawn-animals" | "spawn-npcs" => Some("1.21.2"),
        // 1.21.9 (25w35a) moved `allow-nether`, `enable-command-block`, `pvp`
        // and `spawn-monsters` to game rules.
        "allow-nether" | "enable-command-block" | "pvp" | "spawn-monsters" => Some("1.21.9"),
        _ => None,
    }
}

/// True when `spec` had already been removed in `version`.
pub fn key_removed(spec: &PropertySpec, version: (u32, u32, u32)) -> bool {
    key_removed_in(spec)
        .and_then(parse_version)
        .is_some_and(|removed| version >= removed)
}

/// True when `spec` exists in the given (already parsed) Minecraft version.
pub fn key_supported(spec: &PropertySpec, version: (u32, u32, u32)) -> bool {
    let since_ok = parse_version(spec.since).is_some_and(|since| version >= since);
    since_ok && !key_removed(spec, version)
}

/// Version-appropriate option set for an `enum` key. Only `gamemode`,
/// `difficulty` and `level-type` changed their accepted value format; every
/// other key falls back to its canonical [`PropertySpec::options`].
pub fn enum_options_for(spec: &PropertySpec, version: (u32, u32, u32)) -> &'static [EnumOption] {
    match spec.key {
        "gamemode" => {
            if version >= (1, 14, 0) {
                // 1.14 (18w48a): string names.
                GAMEMODE_NAMES
            } else if version >= (1, 8, 0) {
                GAMEMODE_NUMERIC_4
            } else {
                GAMEMODE_NUMERIC_3
            }
        }
        "difficulty" => {
            if version >= (1, 14, 0) {
                DIFFICULTY_NAMES
            } else {
                DIFFICULTY_NUMERIC
            }
        }
        "level-type" => {
            if version >= (1, 19, 0) {
                LEVEL_TYPE_PRESET
            } else if version >= (1, 16, 0) {
                // 1.16 removed CUSTOMIZED/BUFFET/DEFAULT_1_1 (wiki history), so
                // only the four remaining names are displayed and accepted.
                LEVEL_TYPE_LEGACY_4
            } else {
                // < 1.16 (1.7.10–1.15.2): CUSTOMIZED stayed valid from 1.13
                // (it became equal to DEFAULT), and BUFFET/DEFAULT_1_1 until
                // 1.16. Displaying all seven keeps the dropdown in step with
                // what [`validate_enum_value`] accepts for this band.
                LEVEL_TYPE_LEGACY_7
            }
        }
        _ => spec.options,
    }
}

/// Version-appropriate description. Only the three format-changing keys differ;
/// every other key keeps its static [`PropertySpec::description`].
pub fn description_for(spec: &PropertySpec, version: (u32, u32, u32)) -> &'static str {
    match spec.key {
        "gamemode" => {
            if version >= (1, 14, 0) {
                "玩家首次进入服务器时的默认游戏模式。自 1.14（18w48a）起使用名称 survival/creative/adventure/spectator；为兼容旧配置，数值 0/1/2/3 仍被接受（服务器会静默转换为对应名称）。"
            } else if version >= (1, 8, 0) {
                "玩家首次进入服务器时的默认游戏模式。1.13.2 及以前使用数值：0=生存、1=创造、2=冒险、3=旁观（旁观自 1.8 起可用）。自 1.14（18w48a）起才支持字符串名称。"
            } else {
                "玩家首次进入服务器时的默认游戏模式。1.7.10 使用数值：0=生存、1=创造、2=冒险（旁观模式自 1.8 起才存在）。自 1.14（18w48a）起才支持字符串名称。"
            }
        }
        "difficulty" => {
            if version >= (1, 14, 0) {
                "世界的默认游戏难度。自 1.14（18w48a）起使用名称 peaceful/easy/normal/hard；数值 0/1/2/3 仍被接受（旧版写法，服务器会静默转换）。"
            } else {
                "世界的默认游戏难度。1.13.2 及以前使用数值：0=和平、1=简单、2=普通、3=困难。自 1.14（18w48a）起才支持字符串名称。"
            }
        }
        "level-type" => {
            if version >= (1, 19, 0) {
                "世界生成器类型，使用世界预设 ID（1.19 / 22w11a 起）。内置预设：minecraft:normal、minecraft:flat、minecraft:large_biomes、minecraft:amplified、minecraft:single_biome_surface；也可填写任意 namespace:path 形式的自定义预设 ID（例如模组提供的 bclib:normal），minecraft: 命名空间可省略。"
            } else if version >= (1, 16, 0) {
                "世界生成器类型（旧版大写名称）。1.16 移除了 buffet、default_1_1、customized；自 1.19（22w11a）起改为世界预设 ID。"
            } else if version >= (1, 13, 0) {
                "世界生成器类型（旧版大写名称）。1.13 起 CUSTOMIZED 与 DEFAULT 等价（此前用于生成完全自定义的世界）；buffet、default_1_1、customized 直到 1.16 才被移除。自 1.19（22w11a）起改为世界预设 ID。"
            } else {
                "世界生成器类型（旧版大写名称）。buffet（单一生物群系）、default_1_1 与 customized 在 1.16 前有效；1.16 移除了它们，自 1.19（22w11a）起改为世界预设 ID。"
            }
        }
        _ => spec.description,
    }
}

/// Version-appropriate default value. A fresh server of an older release writes
/// the numeric/legacy form; corroborated by real 1.7.10 (`gamemode=0`,
/// `difficulty=1`, `level-type=DEFAULT`) and 1.20.1 files.
pub fn default_for(spec: &PropertySpec, version: (u32, u32, u32)) -> &'static str {
    match spec.key {
        "gamemode" => {
            if version >= (1, 14, 0) {
                "survival"
            } else {
                "0"
            }
        }
        "difficulty" => {
            if version >= (1, 14, 0) {
                "easy"
            } else {
                "1"
            }
        }
        "level-type" => {
            if version >= (1, 19, 0) {
                "minecraft:normal"
            } else {
                "DEFAULT"
            }
        }
        _ => spec.default,
    }
}

/// Validate an `enum` value against the option set for `version`, returning the
/// value to write. A value that is valid for one release but not another is
/// rejected with a Chinese reason naming the version. Documented legacy aliases
/// stay accepted:
/// * 1.14+ `gamemode`/`difficulty`: the numeric values (18w48a).
/// * 1.19+ `level-type`: a namespaced `namespace:path` custom preset id (or a
///   bare vanilla preset path, since the `minecraft:` namespace may be omitted).
///
/// The 1.13–1.15.2 `level-type` legacy values (`CUSTOMIZED`/`BUFFET`/
/// `DEFAULT_1_1`) are part of that band's option set itself (see
/// [`enum_options_for`]), so they need no separate alias here.
pub fn validate_enum_value(
    spec: &PropertySpec,
    version: (u32, u32, u32),
    raw: &str,
) -> Result<String, String> {
    let trimmed = raw.trim();
    let options = enum_options_for(spec, version);
    // 1) Canonical option (case-insensitive) → normalize to the canonical form.
    if let Some(option) = options.iter().find(|option| option.value.eq_ignore_ascii_case(trimmed)) {
        return Ok(option.value.to_string());
    }
    // 2) Documented legacy aliases / custom ids.
    match spec.key {
        "gamemode" | "difficulty" if version >= (1, 14, 0) => {
            if matches!(trimmed, "0" | "1" | "2" | "3") {
                return Ok(trimmed.to_string());
            }
        }
        "level-type" if version >= (1, 19, 0) => {
            if is_resource_location(trimmed) || is_known_bare_preset(trimmed) {
                return Ok(trimmed.to_string());
            }
        }
        _ => {}
    }
    // 3) Reject, naming the version in the (Chinese) reason.
    let allowed: Vec<&str> = options.iter().map(|option| option.value).collect();
    let extra = if spec.key == "level-type" && version >= (1, 19, 0) {
        "，或自定义命名空间 ID（namespace:path）"
    } else if (spec.key == "gamemode" || spec.key == "difficulty") && version >= (1, 14, 0) {
        "（旧版数值 0/1/2/3 也接受）"
    } else {
        ""
    };
    Err(format!(
        "该值不适用于当前 Minecraft 版本 {}：必须是以下值之一：{}{}",
        format_version(version),
        allowed.join("、"),
        extra
    ))
}

/// Render a parsed version as `major.minor.patch`.
pub fn format_version(version: (u32, u32, u32)) -> String {
    format!("{}.{}.{}", version.0, version.1, version.2)
}

/// A Minecraft resource location `namespace:path` (lowercase `[a-z0-9_.-]`
/// namespace, `[a-z0-9/._-]` path). Used to accept modded world-preset ids.
fn is_resource_location(value: &str) -> bool {
    let Some((namespace, path)) = value.split_once(':') else {
        return false;
    };
    !namespace.is_empty()
        && !path.is_empty()
        && namespace
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'))
        && path
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-' | '/'))
}

/// A vanilla preset id with the `minecraft:` namespace omitted (the wiki notes
/// "The vanilla namespace (minecraft:) can be omitted").
fn is_known_bare_preset(value: &str) -> bool {
    matches!(
        value,
        "normal" | "flat" | "large_biomes" | "amplified" | "single_biome_surface"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_has_no_duplicate_keys_and_all_required_keys() {
        let mut seen = std::collections::HashSet::new();
        for spec in SCHEMA {
            assert!(seen.insert(spec.key), "duplicate schema key {}", spec.key);
        }
        for required in [
            "max-players",
            "server-port",
            "online-mode",
            "motd",
            "difficulty",
            "gamemode",
            "pvp",
            "white-list",
            "enforce-whitelist",
            "allow-flight",
            "enable-command-block",
            "view-distance",
            "level-name",
            "level-seed",
            "level-type",
            "spawn-animals",
            "spawn-monsters",
            "spawn-npcs",
            "generate-structures",
            "allow-nether",
            "max-world-size",
            "player-idle-timeout",
            "simulation-distance",
            "hide-online-players",
            "enforce-secure-profile",
            "pause-when-empty-seconds",
            "sync-chunk-writes",
        ] {
            let spec = find_spec(required).unwrap_or_else(|| panic!("missing required key {required}"));
            assert!(spec.important, "{required} must be important");
        }
        for key in ["server-ip", "network-compression-threshold", "enable-query", "query.port", "enable-rcon", "rcon.port", "rcon.password"] {
            assert!(!find_spec(key).unwrap().important, "{key} must not appear in common settings");
        }
    }

    #[test]
    fn int_entries_have_bounds_and_enum_entries_have_options() {
        for spec in SCHEMA {
            match spec.ty {
                PropertyType::Int => {
                    assert!(spec.min.is_some(), "int {} needs min", spec.key);
                    assert!(spec.max.is_some(), "int {} needs max", spec.key);
                }
                PropertyType::Enum => assert!(!spec.options.is_empty(), "enum {} needs options", spec.key),
                _ => {}
            }
        }
        assert!(find_spec("rcon.password").unwrap().sensitive);
    }

    #[test]
    fn version_parsing_and_support_gating() {
        assert_eq!(parse_version("1.7.10"), Some((1, 7, 10)));
        assert_eq!(parse_version("1.20"), Some((1, 20, 0)));
        assert_eq!(parse_version("26.3"), Some((26, 3, 0)));
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("abc"), None);
        assert_eq!(parse_version("1.20.4.1"), None);

        let simulation = find_spec("simulation-distance").unwrap();
        assert!(!key_supported(simulation, (1, 7, 10)));
        assert!(key_supported(simulation, (1, 18, 0)));

        let max_players = find_spec("max-players").unwrap();
        assert!(key_supported(max_players, (1, 7, 10)));
        assert!(key_supported(max_players, (26, 3, 0)));
    }

    fn option_values(key: &str, version: &str) -> Vec<&'static str> {
        let spec = find_spec(key).unwrap();
        enum_options_for(spec, parse_version(version).unwrap())
            .iter()
            .map(|option| option.value)
            .collect()
    }

    /// Exact option sets at every documented boundary (wiki history is the
    /// source of truth; see the module docs).
    #[test]
    fn enum_options_are_version_aware_at_boundaries() {
        // gamemode: numeric ≤ 1.13.2 (`3` only from 1.8); names from 1.14.
        assert_eq!(option_values("gamemode", "1.7.10"), vec!["0", "1", "2"]);
        assert_eq!(option_values("gamemode", "1.8"), vec!["0", "1", "2", "3"]);
        assert_eq!(option_values("gamemode", "1.12.2"), vec!["0", "1", "2", "3"]);
        assert_eq!(option_values("gamemode", "1.13.2"), vec!["0", "1", "2", "3"]);
        assert_eq!(
            option_values("gamemode", "1.14"),
            vec!["survival", "creative", "adventure", "spectator"]
        );
        assert_eq!(
            option_values("gamemode", "1.20.1"),
            vec!["survival", "creative", "adventure", "spectator"]
        );

        // difficulty: numeric ≤ 1.13.2; names from 1.14.
        assert_eq!(option_values("difficulty", "1.7.10"), vec!["0", "1", "2", "3"]);
        assert_eq!(option_values("difficulty", "1.13.2"), vec!["0", "1", "2", "3"]);
        assert_eq!(
            option_values("difficulty", "1.14"),
            vec!["peaceful", "easy", "normal", "hard"]
        );
        assert_eq!(
            option_values("difficulty", "1.20.1"),
            vec!["peaceful", "easy", "normal", "hard"]
        );

        // level-type bands.
        let legacy7 = vec![
            "DEFAULT",
            "FLAT",
            "LARGEBIOMES",
            "AMPLIFIED",
            "CUSTOMIZED",
            "BUFFET",
            "DEFAULT_1_1",
        ];
        let legacy4 = vec!["DEFAULT", "FLAT", "LARGEBIOMES", "AMPLIFIED"];
        let presets = vec![
            "minecraft:normal",
            "minecraft:flat",
            "minecraft:large_biomes",
            "minecraft:amplified",
            "minecraft:single_biome_surface",
        ];
        assert_eq!(option_values("level-type", "1.7.10"), legacy7);
        assert_eq!(option_values("level-type", "1.8"), legacy7);
        assert_eq!(option_values("level-type", "1.12.2"), legacy7);
        // 1.13–1.15.2 still accepts CUSTOMIZED (equal to DEFAULT since 1.13),
        // BUFFET and DEFAULT_1_1, so the dropdown must show all seven: the wiki
        // history only removes them in 1.16.
        assert_eq!(option_values("level-type", "1.13.2"), legacy7);
        assert_eq!(option_values("level-type", "1.14"), legacy7);
        assert_eq!(option_values("level-type", "1.15.2"), legacy7);
        // 1.16–1.18.2: only the four remaining names (CUSTOMIZED removed).
        assert_eq!(option_values("level-type", "1.16"), legacy4);
        assert_eq!(option_values("level-type", "1.17.1"), legacy4);
        assert_eq!(option_values("level-type", "1.18.2"), legacy4);
        assert_eq!(option_values("level-type", "1.19"), presets);
        assert_eq!(option_values("level-type", "1.20.1"), presets);
    }

    /// `allow-cheats` is a Bedrock Edition key: absent from the Java wiki
    /// section and from every Java server jar 1.7.10–1.21.9 (checked against a
    /// per-jar string dump). It must never be offered for a Java server.
    #[test]
    fn schema_excludes_bedrock_only_keys() {
        assert!(find_spec("allow-cheats").is_none());
    }

    /// `generator-settings` `since` follows the jar evidence: the real 1.7.10
    /// `DedicatedServer` class (`lt.class`) reads
    /// `properties.get("generator-settings", "")` immediately after
    /// `level-type`, and the on-host 1.7.10 `server.properties` contains the
    /// key. The wiki history's "1.8 (14w17a)" claim is contradicted by both.
    #[test]
    fn generator_settings_since_matches_the_1_7_10_jar() {
        let spec = find_spec("generator-settings").unwrap();
        assert_eq!(spec.since, "1.7.10");
        assert!(key_supported(spec, (1, 7, 10)));
    }

    #[test]
    fn enum_defaults_are_version_aware() {
        let gamemode = find_spec("gamemode").unwrap();
        assert_eq!(default_for(gamemode, (1, 7, 10)), "0");
        assert_eq!(default_for(gamemode, (1, 20, 1)), "survival");
        let difficulty = find_spec("difficulty").unwrap();
        assert_eq!(default_for(difficulty, (1, 7, 10)), "1");
        assert_eq!(default_for(difficulty, (1, 20, 1)), "easy");
        let level_type = find_spec("level-type").unwrap();
        assert_eq!(default_for(level_type, (1, 12, 2)), "DEFAULT");
        assert_eq!(default_for(level_type, (1, 19, 0)), "minecraft:normal");
    }

    /// A value that is valid for one release but not another is rejected with a
    /// Chinese reason naming the version.
    #[test]
    fn enum_validation_rejects_wrong_for_version_values() {
        let gamemode = find_spec("gamemode").unwrap();
        let err = validate_enum_value(gamemode, (1, 7, 10), "survival").unwrap_err();
        assert!(err.contains("1.7.10"), "{err}");
        assert!(
            err.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
            "reason must be Chinese: {err}"
        );
        // spectator (3) only exists from 1.8.
        assert!(validate_enum_value(gamemode, (1, 7, 10), "3").is_err());
        assert_eq!(validate_enum_value(gamemode, (1, 8, 0), "3").unwrap(), "3");
        // Numeric legacy accepted from 1.14 (18w48a), and case is normalized.
        assert_eq!(validate_enum_value(gamemode, (1, 20, 1), "0").unwrap(), "0");
        assert_eq!(validate_enum_value(gamemode, (1, 20, 1), "SURVIVAL").unwrap(), "survival");

        let difficulty = find_spec("difficulty").unwrap();
        assert!(validate_enum_value(difficulty, (1, 13, 2), "easy").is_err());
        assert_eq!(validate_enum_value(difficulty, (1, 13, 2), "1").unwrap(), "1");
        assert_eq!(validate_enum_value(difficulty, (1, 20, 1), "1").unwrap(), "1");

        let level_type = find_spec("level-type").unwrap();
        assert!(validate_enum_value(level_type, (1, 12, 2), "minecraft:normal").is_err());
        assert_eq!(validate_enum_value(level_type, (1, 12, 2), "DEFAULT").unwrap(), "DEFAULT");
        // 1.19+ rejects the legacy uppercase names.
        assert!(validate_enum_value(level_type, (1, 20, 1), "DEFAULT").is_err());
    }

    #[test]
    fn custom_preset_id_is_accepted_on_1_19_plus() {
        let level_type = find_spec("level-type").unwrap();
        assert_eq!(
            validate_enum_value(level_type, (1, 19, 0), "minecraft:normal").unwrap(),
            "minecraft:normal"
        );
        // Modded namespace:path is validated as a token, not an enum member.
        assert_eq!(
            validate_enum_value(level_type, (1, 19, 0), "bclib:normal").unwrap(),
            "bclib:normal"
        );
        // The vanilla namespace may be omitted.
        assert_eq!(validate_enum_value(level_type, (1, 19, 0), "normal").unwrap(), "normal");
        assert!(validate_enum_value(level_type, (1, 19, 0), "not a preset").is_err());
        assert!(validate_enum_value(level_type, (1, 19, 0), "BCLIB:NORMAL").is_err());
        // 1.13–1.15.2 still accepts the values only removed in 1.16.
        assert_eq!(validate_enum_value(level_type, (1, 13, 2), "CUSTOMIZED").unwrap(), "CUSTOMIZED");
        assert_eq!(validate_enum_value(level_type, (1, 15, 2), "BUFFET").unwrap(), "BUFFET");
        assert_eq!(validate_enum_value(level_type, (1, 15, 2), "DEFAULT_1_1").unwrap(), "DEFAULT_1_1");
        assert!(validate_enum_value(level_type, (1, 16, 0), "CUSTOMIZED").is_err());
    }

    #[test]
    fn removed_keys_are_gated_by_version() {
        let max_build = find_spec("max-build-height").unwrap();
        assert!(key_supported(max_build, (1, 16, 5)));
        assert!(!key_supported(max_build, (1, 17, 0)));
        assert!(key_removed(max_build, (1, 17, 0)));

        let spawn_animals = find_spec("spawn-animals").unwrap();
        assert!(key_supported(spawn_animals, (1, 21, 1)));
        assert!(!key_supported(spawn_animals, (1, 21, 2)));

        let pvp = find_spec("pvp").unwrap();
        assert!(key_supported(pvp, (1, 21, 2)));
        assert!(!key_supported(pvp, (1, 21, 9)));
    }
}
