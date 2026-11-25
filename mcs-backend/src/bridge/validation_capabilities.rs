//! Acceptance criteria for the validation lab, not an artifact selection policy.
//! Keep identifiers stable. Bump a criterion's revision when its meaning changes;
//! do not promote a protocol hello flag into an observed test result.
use serde::Serialize;

#[derive(Serialize)]
pub struct Capability {
    pub id: &'static str,
    pub label: &'static str,
    pub revision: u32,
}

macro_rules! catalog {
    ($(($id:literal, $label:literal, $revision:literal)),+ $(,)?) => {
        pub fn catalog() -> &'static [Capability] {
            &[$(Capability { id: $id, label: $label, revision: $revision }),+]
        }
    };
}

catalog![
    ("ipc.handshake", "目标身份与 IPC 握手", 1),
    ("telemetry.tps", "TPS 采样", 1),
    ("telemetry.mspt", "MSPT 采样", 1),
    ("telemetry.jvm", "JVM 运行指标", 1),
    ("players.list", "在线玩家信息", 1),
    ("dimensions.list", "已加载维度", 1),
    ("command.execute", "命令执行与结果", 1),
    ("command.complete", "命令补全", 1),
    ("event.chat", "玩家聊天事件", 1),
    ("event.server_chat", "服务端聊天事件", 1),
    ("event.player_join", "玩家加入事件", 1),
    ("event.player_leave", "玩家离开事件", 1),
    ("event.player_death", "玩家死亡事件", 1),
    ("event.player_advancement", "玩家进度事件", 1),
];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_ids_must_be_unique() {
        let mut seen = std::collections::HashSet::new();
        for cap in catalog() {
            assert!(seen.insert(cap.id) && cap.revision > 0 && !cap.label.is_empty());
        }
    }
}
