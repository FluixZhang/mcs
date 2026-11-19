//! Recursive FD-relative transfers. Preflight tokens bind the complete source and
//! destination layout; only explicit per-destination skip/overwrite is accepted.
//! Batches are not atomic: stop on failure, preserve skipped source subtrees.
use super::*;
use serde::{Deserialize, Serialize};
use std::{collections::{HashMap, HashSet}, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};

pub const ITEM_LIMIT: usize = 128;
pub const NODE_LIMIT: usize = 2048;
pub const BYTE_LIMIT: u64 = 256 * 1024 * 1024;
const TOKEN_SECONDS: u64 = 300;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode { Copy, Move }
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Resolution { Skip, Overwrite }
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item { pub path: String, pub expected_revision: String }
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision { pub destination: String, pub resolution: Resolution }
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub mode: Mode,
    pub destination: String,
    pub items: Vec<Item>,
    #[serde(default)] pub decisions: Vec<Decision>,
    #[serde(default)] pub token: Option<String>,
    #[serde(default)] pub confirmed: bool,
}
#[derive(Debug, Serialize)]
pub struct Snapshot {
    pub path: String,
    pub kind: &'static str,
    pub size: u64,
    pub mtime: i64,
    pub revision: String,
}
#[derive(Debug, Serialize)]
pub struct ItemReport {
    pub source: Snapshot,
    pub target: Option<Snapshot>,
    pub destination: String,
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
}
#[derive(Debug, Serialize)]
pub struct Preflight { pub token: String, pub items: Vec<ItemReport> }
#[derive(Debug, Serialize)]
pub struct ExecutionItem {
    pub source: String,
    pub destination: String,
    pub kind: &'static str,
    pub status: &'static str,
}
#[derive(Debug, Serialize)]
pub struct Execution {
    pub items: Vec<ExecutionItem>,
    pub completed: usize,
    pub skipped: usize,
    pub failed: usize,
    pub requires_reload: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip)] pub committed_unknown: usize,
}
struct Plan { items: Vec<ItemReport>, destination_revision: String }
struct Planner<'a> {
    root: &'a Root,
    request: &'a Request,
    destinations: HashSet<String>,
    nodes: Vec<ItemReport>,
    bytes: u64,
    started: Instant,
}
fn ancestors(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(offset, _)| &path[..offset])
}
fn now_seconds() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() }
impl Planner<'_> {
    fn walk(&mut self, path: &str, parent: &str, expected: Option<&str>) -> Result<()> {
        if self.nodes.len() >= NODE_LIMIT { return Err(Error(413, "递归文件数量超过2048项")); }
        if self.started.elapsed() > Duration::from_secs(5) { return Err(Error(408, "递归预检超时")); }
        valid(path)?;
        let target = join(parent, path.rsplit('/').next().unwrap_or(""));
        valid(&target)?;
        if !self.destinations.insert(target.clone()) { return Err(Error(400, "多个来源指向同一目标，请分开粘贴")); }
        let mut source_file = self.root.open(path)?;
        let source = self.root.transfer_snapshot(path, &mut source_file)?;
        if let Some(expected) = expected {
            if expected.is_empty() { return Err(Error(428, "需要来源revision")); }
            if expected != source.revision { return Err(Error(409, "来源已变化，请重新选择")); }
        }
        let directory = source.kind == "directory";
        let source_revision = source.revision.clone();
        let mut report = ItemReport { source, target: None, destination: target.clone(), status: "create", reason: None };
        let checked = (|| -> Result<()> {
            // Protected directories are not copy sources; protected ordinary files
            // remain readable/copyable through the established read-only policy.
            if directory && !self.root.write_allowed(path) { return Err(Error(403, "只读目录不能复制或剪切")); }
            if self.request.mode == Mode::Move { self.root.ensure_write(path)?; self.root.parent(path)?; }
            self.root.ensure_write(&target)?;
            check_permissions(&source_file)?;
            for selected in &self.request.items {
                if target == selected.path || target.starts_with(&format!("{}/", selected.path)) {
                    return Err(Error(400, "不能粘贴到选中来源自身或子目录"));
                }
            }
            if self.request.mode == Mode::Copy && !directory {
                if report.source.size > UPLOAD_LIMIT { return Err(Error(413, "单个复制文件超过64MiB")); }
                self.bytes = self.bytes.saturating_add(report.source.size);
                if self.bytes > BYTE_LIMIT { return Err(Error(413, "批量复制超过256MiB")); }
            }
            match self.root.open(&target) {
                Ok(mut file) => {
                    check_permissions(&file)?;
                    let snapshot = self.root.transfer_snapshot(&target, &mut file)?;
                    let target_directory = snapshot.kind == "directory";
                    report.target = Some(snapshot);
                    if directory && target_directory { report.status = "merge"; }
                    else if directory || target_directory { return Err(Error(409, "文件与目录类型冲突，只能跳过")); }
                    else { report.status = "conflict"; report.reason = Some("目标文件已存在，请选择覆盖或跳过"); }
                }
                Err(Error(404, _)) => {},
                Err(error) => return Err(error),
            }
            Ok(())
        })();
        let mut descend = directory;
        if let Err(error) = checked {
            report.status = "skip_only";
            report.reason = Some(error.1);
            descend = false;
        }
        self.nodes.push(report);
        if descend {
            let (mut names, partial) = self.root.names(path, NODE_LIMIT + 1)?;
            if partial || names.len() + self.nodes.len() > NODE_LIMIT { return Err(Error(413, "递归文件数量超过2048项")); }
            names.sort();
            for name in names { self.walk(&join(path, &name), &target, None)?; }
            self.root.check(path, &source_revision, false)?;
        }
        Ok(())
    }
}

impl Root {
    fn transfer_snapshot(&self, path: &str, file: &mut File) -> Result<Snapshot> {
        let metadata = file.metadata()?;
        Ok(Snapshot { path: path.into(), kind: if metadata.is_dir() { "directory" } else { "file" },
            size: metadata.len(), mtime: metadata.mtime(), revision: self.revision(path, file, false)? })
    }
    fn transfer_plan(&self, request: &Request) -> Result<Plan> {
        valid(&request.destination)?;
        if protected(&request.destination) { return Err(Error(403, "目标目录只读")); }
        if request.items.is_empty() || request.items.len() > ITEM_LIMIT || request.decisions.len() > NODE_LIMIT {
            return Err(Error(413, "每批选择1至128项，冲突决定最多2048项"));
        }
        let mut destination = self.open(&request.destination)?;
        if !destination.metadata()?.is_dir() { return Err(Error(400, "目标不是目录")); }
        check_permissions(&destination)?;
        let destination_revision = self.revision(&request.destination, &mut destination, false)?;
        let mut sources = HashSet::new();
        for item in &request.items {
            valid(&item.path)?;
            if item.path.is_empty() || !sources.insert(item.path.as_str()) { return Err(Error(400, "来源为空或重复")); }
            let target = join(&request.destination, item.path.rsplit('/').next().unwrap_or(""));
            if target == item.path {
                return Err(Error(400, "不能原地复制或移动，请选择其他目标目录"));
            }
            for other in &request.items {
                if other.path.starts_with(&format!("{}/", item.path)) { return Err(Error(400, "不能同时选择目录及其子项")); }
            }
        }
        let mut planner = Planner { root: self, request, destinations: HashSet::new(), nodes: Vec::new(), bytes: 0, started: Instant::now() };
        for item in &request.items { planner.walk(&item.path, &request.destination, Some(&item.expected_revision))?; }
        self.check(&request.destination, &destination_revision, false)?;
        Ok(Plan { items: planner.nodes, destination_revision })
    }
    fn transfer_token(&self, request: &Request, plan: &Plan, issued: u64) -> Result<String> {
        let mut hash = Sha256::new();
        hash.update(revision_key());
        hash.update(serde_json::to_vec(&json!({"issued": issued, "mode": request.mode, "destination": request.destination,
            "destination_revision": plan.destination_revision, "items": plan.items})).map_err(|_| Error(503, "预检序列化失败"))?);
        Ok(format!("{issued}.{:x}", hash.finalize()))
    }
    pub fn transfer_preflight(&self, request: &Request) -> Result<Preflight> {
        let plan = self.transfer_plan(request)?;
        Ok(Preflight { token: self.transfer_token(request, &plan, now_seconds())?, items: plan.items })
    }
    pub fn transfer(&self, request: &Request) -> Result<Execution> {
        if !request.confirmed { return Err(Error(400, "需要明确确认批量复制或移动")); }
        let token = request.token.as_deref().filter(|s| !s.is_empty()).ok_or(Error(428, "需要预检token"))?;
        let issued = token.split_once('.').and_then(|(timestamp, _)| timestamp.parse::<u64>().ok()).ok_or(Error(409, "预检token无效"))?;
        let now = now_seconds();
        if issued > now || now.saturating_sub(issued) > TOKEN_SECONDS { return Err(Error(409, "预检token已过期，请重新预检")); }
        let plan = self.transfer_plan(request).map_err(|error| if matches!(error.0, 403 | 404) { Error(409, "预检布局已变化，请重新预检") } else { error })?;
        if token != self.transfer_token(request, &plan, issued)? { return Err(Error(409, "预检布局已变化，请重新预检")); }
        let destinations: HashSet<_> = plan.items.iter().map(|node| node.destination.as_str()).collect();
        let mut decisions = HashMap::new();
        for decision in &request.decisions {
            valid(&decision.destination)?;
            if decisions.insert(decision.destination.as_str(), decision.resolution).is_some() { return Err(Error(400, "重复冲突决定")); }
            if !destinations.contains(decision.destination.as_str()) { return Err(Error(400, "冲突决定不属于预检布局")); }
        }
        let mut skips = HashSet::new();
        for node in &plan.items {
            let inherited = ancestors(&node.source.path).any(|parent| skips.contains(parent));
            let choice = decisions.get(node.destination.as_str()).copied();
            if inherited || choice == Some(Resolution::Skip) { skips.insert(node.source.path.clone()); continue; }
            match (node.status, choice) {
                ("conflict", Some(Resolution::Overwrite)) => {},
                ("conflict" | "skip_only", _) => return Err(Error(409, "存在未解决冲突或只能跳过的项目")),
                (_, Some(Resolution::Overwrite)) => return Err(Error(400, "覆盖仅适用于冲突普通文件")),
                _ => {},
            }
        }
        let mut execution = Execution { items: Vec::new(), completed: 0, skipped: 0, failed: 0, requires_reload: false, message: None, committed_unknown: 0 };
        let mut statuses = vec!["not_attempted"; plan.items.len()];
        let mut source_directories = HashMap::new();
        if request.mode == Mode::Move {
            // Retain directory identities through descendant mutations; their
            // revisions legitimately change while children are moved out.
            for node in &plan.items {
                if node.source.kind == "directory" && !skips.contains(&node.source.path) {
                    source_directories.insert(node.source.path.clone(), self.check(&node.source.path, &node.source.revision, false)?);
                }
            }
        }
        let mut stopped = false;
        for (index, node) in plan.items.iter().enumerate() {
            if skips.contains(&node.source.path) { statuses[index] = "skipped"; continue; }
            if stopped { continue; }
            match self.transfer_node(request.mode, node) {
                Ok(()) => statuses[index] = if node.source.kind == "directory" { "directory" } else { "completed" },
                Err(error) => {
                    stopped = true;
                    statuses[index] = if error.0 == 202 { "committed_unknown" } else { "failed" };
                    execution.message = Some(format!("处理 /{} → /{} 时停止：{}；请刷新核对后再操作", node.source.path, node.destination, error.1));
                }
            }
        }
        if request.mode == Mode::Move {
            let retained_parents: HashSet<_> = skips.iter().flat_map(|path| ancestors(path)).collect();
            for index in (0..plan.items.len()).rev() {
                if statuses[index] != "directory" { continue; }
                let path = &plan.items[index].source.path;
                let retained = stopped || retained_parents.contains(path.as_str());
                if retained { statuses[index] = "retained"; continue; }
                let cleanup = (|| -> Result<()> {
                    let directory = self.open(path)?;
                    let original = source_directories.get(path).ok_or(Error(409, "来源目录标识已变化"))?.metadata()?;
                    let current = directory.metadata()?;
                    if (current.dev(), current.ino()) != (original.dev(), original.ino()) { return Err(Error(409, "来源目录标识已变化")); }
                    self.empty_dir(path, &directory)?;
                    let (parent, _, name) = self.parent(path)?;
                    let name = cs(&name)?;
                    if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) } != 0 { return Err(std::io::Error::last_os_error().into()); }
                    self.sync_committed(&parent)
                })();
                match cleanup {
                    Ok(()) => statuses[index] = "completed",
                    Err(error) => {
                        stopped = true;
                        statuses[index] = if error.0 == 202 { "committed_unknown" } else { "failed" };
                        execution.message = Some(format!("目标内容已处理，但清理源目录 /{path} 时停止：{}；请刷新核对", error.1));
                    }
                }
            }
        }
        for (node, status) in plan.items.iter().zip(statuses) {
            execution.items.push(ExecutionItem {
                source: node.source.path.clone(), destination: node.destination.clone(), kind: node.source.kind,
                status: if status == "directory" { "completed" } else { status },
            });
            match status {
                "completed" | "directory" => execution.completed += 1,
                "skipped" | "retained" => execution.skipped += 1,
                "committed_unknown" => { execution.committed_unknown += 1; execution.failed += 1; },
                _ => execution.failed += 1, // Includes unattempted remainder after a failure.
            }
        }
        execution.requires_reload = execution.failed > 0 || execution.committed_unknown > 0;
        Ok(execution)
    }
    fn transfer_target(&self, node: &ItemReport) -> Result<()> {
        match node.target.as_ref() {
            Some(target) => {
                let file = self.check(&node.destination, &target.revision, false)?;
                check_permissions(&file)?;
                if file.metadata()?.is_dir() != (node.source.kind == "directory") { return Err(Error(409, "目标类型已变化")); }
            }
            None => match self.open(&node.destination) {
                Err(Error(404, _)) => {}, Err(error) => return Err(error),
                Ok(_) => return Err(Error(409, "目标已出现，请重新预检")),
            },
        }
        Ok(())
    }
    fn transfer_node(&self, mode: Mode, node: &ItemReport) -> Result<()> {
        if mode == Mode::Move { self.ensure_write(&node.source.path)?; }
        self.ensure_write(&node.destination)?;
        let mut source = self.check(&node.source.path, &node.source.revision, false)?;
        check_permissions(&source)?;
        let (parent, _, name) = self.parent(&node.destination)?;
        self.transfer_target(node)?;
        if node.source.kind == "directory" {
            if node.target.is_none() {
                let name = cs(&name)?;
                if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } != 0 { return Err(std::io::Error::last_os_error().into()); }
                self.sync_committed(&parent)?;
            }
        } else if mode == Mode::Move {
            let (source_parent, _, source_name) = self.parent(&node.source.path)?;
            self.check(&node.source.path, &node.source.revision, false)?;
            let source_name = cs(&source_name)?;
            let name = cs(&name)?;
            if unsafe { libc::renameat2(source_parent.as_raw_fd(), source_name.as_ptr(), parent.as_raw_fd(), name.as_ptr(),
                if node.target.is_some() { 0 } else { libc::RENAME_NOREPLACE }) } != 0 { return Err(std::io::Error::last_os_error().into()); }
            self.sync_committed(&source_parent)?;
            self.sync_committed(&parent)?;
        } else {
            let before = source.metadata()?;
            if before.len() > UPLOAD_LIMIT { return Err(Error(413, "单个复制文件超过64MiB")); }
            let mut temp = Temp::new(&parent, &format!(".mcs-copy-{}", crate::mod_operations::operation_id("f")))?;
            let copied = std::io::copy(&mut (&mut source).take(UPLOAD_LIMIT + 1), &mut temp.file)?;
            if copied > UPLOAD_LIMIT { return Err(Error(413, "单个复制文件超过64MiB")); }
            if copied != before.len() || stamp(&before) != stamp(&source.metadata()?) { return Err(Error(409, "复制期间来源已变化")); }
            if unsafe { libc::fchmod(temp.file.as_raw_fd(), before.mode() & 0o777) } != 0 { return Err(std::io::Error::last_os_error().into()); }
            temp.file.sync_all()?;
            self.check(&node.source.path, &node.source.revision, false)?;
            self.transfer_target(node)?;
            temp.commit(&parent, &name, node.target.is_none())?;
            self.sync_committed(&parent)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
