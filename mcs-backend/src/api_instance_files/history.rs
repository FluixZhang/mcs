//! Public history contains relative paths and business outcomes, never file bodies or tokens.
use super::*;

pub(super) fn label(action: &str) -> &'static str {
    match action {
        "edit" => "编辑文件", "world_text" => "编辑世界文本", "world_nbt" | "files_nbt" => "编辑 NBT 文件", "create" => "新建文件或目录", "upload" => "上传文件",
        "delete" => "删除文件或空目录", "move" => "重命名或移动", "copy" => "复制文件", "cut" => "剪切移动",
        _ => "文件操作",
    }
}

pub(super) fn summary(action: &str, path: Option<&str>, destination: Option<&str>, count: usize) -> Value {
    json!({"action": action, "path": path.filter(|p| fs::valid(p).is_ok()),
        "destination": destination.filter(|p| fs::valid(p).is_ok()), "item_count": count,
        "label": label(action)})
}

pub(super) fn message(action: &str, status: &str) -> String {
    format!("{}：{}", label(action), match status {
        "started" => "开始处理", "committed" => "已完成", "committed_unknown" => "已提交，但持久化状态待核对，请刷新后检查",
        "outcome_unknown" => "操作结果未知，请刷新核对后再操作",
        "skipped" => "处理结束，部分项目已跳过或保留",
        "partial" => "部分项目未完成，请刷新核对后再操作", _ => "未完成",
    })
}
