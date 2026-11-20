//! Bounded, per-run game message archives. Never scrape process logs for chat.
use crate::instance::manager::{
    open_directory_nofollow, open_relative, require_single_link_regular,
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::{CString, OsStr},
    fs::File,
    io::{self, BufRead, Read, Write},
    os::fd::AsRawFd,
    path::Path,
};
#[cfg(test)]
#[path = "messages/tests.rs"]
mod integration_tests;
mod realtime;
pub use realtime::MessageCapture;

pub const MAX_BATCH: usize = 256;
pub const MAX_TEXT: usize = 16384;
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MessageConfig {
    pub retention_runs: usize,
    pub max_total_bytes: u64,
    pub batch_interval_ms: u64,
}
impl Default for MessageConfig {
    fn default() -> Self {
        Self {
            retention_runs: 10,
            max_total_bytes: 100 * 1024 * 1024,
            batch_interval_ms: 250,
        }
    }
}
impl MessageConfig {
    pub fn validate(&self) -> io::Result<()> {
        if !(1..=500).contains(&self.retention_runs)
            || !(1024 * 1024..=1024 * 1024 * 1024).contains(&self.max_total_bytes)
            || !(50..=5000).contains(&self.batch_interval_ms)
        {
            return Err(io::Error::other(
                "Invalid message retention or batch configuration",
            ));
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameMessage {
    #[serde(rename = "type", alias = "kind")]
    pub kind: String,
    #[serde(alias = "timestamp")]
    pub timestamp_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player_uuid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player_name: Option<String>,
    pub text: String,
    #[serde(default = "bridge_source")]
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}
fn bridge_source() -> String {
    "bridge".into()
}

pub fn from_event(value: serde_json::Value) -> io::Result<GameMessage> {
    let event = value["event"]
        .as_str()
        .ok_or_else(|| io::Error::other("Missing event kind"))?;
    let kind = match event {
        "chat" => "chat",
        "player_join" => "join",
        "player_leave" => "leave",
        "player_death" => "death",
        "player_advancement" => "advancement",
        _ => return Err(io::Error::other("Unknown event kind")),
    };
    let (source, player_name, player_uuid) = match value.get("source") {
        Some(source) if source == "server" && kind == "chat" && value.get("player").is_none() => {
            ("server", None, None)
        }
        None => {
            let player = &value["player"];
            let field = |key: &str, max: usize| {
                player[key].as_str().filter(|s| s.len() <= max)
                    .ok_or_else(|| io::Error::other("Invalid player"))
            };
            ("bridge", Some(field("name", 512)?), Some(field("uuid", 128)?))
        }
        _ => return Err(io::Error::other("Invalid event source or actor")),
    };
    let timestamp = value["timestamp"]
        .as_u64()
        .ok_or_else(|| io::Error::other("Invalid timestamp"))?;
    let text = match kind {
        "chat" | "death" => value["message"]
            .as_str()
            .ok_or_else(|| io::Error::other("Missing message"))?
            .to_owned(),
        "advancement" => value["title"]
            .as_str()
            .or(value["advancement_id"].as_str())
            .ok_or_else(|| io::Error::other("Missing advancement"))?
            .to_owned(),
        "join" => format!("{} joined the game", player_name.unwrap_or_default()),
        _ => format!("{} left the game", player_name.unwrap_or_default()),
    };
    if serde_json::to_vec(&value)?.len() > 65536 {
        return Err(io::Error::other("Oversized event"));
    }
    let message = GameMessage {
        kind: kind.into(),
        timestamp_ms: timestamp,
        player_uuid: player_uuid.map(str::to_owned),
        player_name: player_name.map(str::to_owned),
        text,
        source: source.into(),
        details: Some(value),
    };
    MessageBatch {
        messages: vec![message.clone()],
        dropped: 0,
    }
    .validate()?;
    Ok(message)
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageBatch {
    #[serde(default)]
    pub messages: Vec<GameMessage>,
    #[serde(default)]
    pub dropped: u64,
}
impl MessageBatch {
    pub fn validate(&self) -> io::Result<()> {
        if self.messages.len() > MAX_BATCH
            || self.messages.iter().any(|m| {
                !matches!(
                    m.kind.as_str(),
                    "chat" | "join" | "leave" | "death" | "advancement" | "system"
                ) || m.text.len() > MAX_TEXT
                    || m.text.contains('\0')
                    || m.player_name.as_ref().is_some_and(|s| s.len() > 512)
                    || m.player_uuid.as_ref().is_some_and(|s| s.len() > 128)
            })
        {
            return Err(io::Error::other("Invalid message batch"));
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredBatch {
    pub run_id: String,
    pub sequence: u64,
    #[serde(flatten)]
    pub batch: MessageBatch,
}
#[derive(Debug, Clone, Serialize)]
pub struct MessageRun {
    pub run_id: String,
    pub size_bytes: u64,
}
pub(crate) fn directory(parent: &File, name: &str, create: bool) -> io::Result<File> {
    if create {
        let name = CString::new(name)?;
        // SAFETY: live directory descriptor and terminated component.
        if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::AlreadyExists {
                return Err(error);
            }
        }
    }
    open_relative(parent, OsStr::new(name), libc::O_RDONLY | libc::O_DIRECTORY)
}
fn root(path: &Path, create: bool) -> io::Result<File> {
    let root = open_directory_nofollow(path)?;
    let mcs = directory(&root, ".mcs", create)?;
    directory(&mcs, "messages", create)
}
fn runs(path: &Path, create: bool) -> io::Result<File> {
    directory(&root(path, create)?, "runs", create)
}
pub(crate) fn valid_id(id: &str) -> io::Result<()> {
    if id.len() > 64 || !crate::instance::valid_run_log_id(id) {
        return Err(io::Error::other("Invalid message run id"));
    }
    Ok(())
}
pub fn config(path: &Path) -> io::Result<MessageConfig> {
    let read = || -> io::Result<MessageConfig> {
        let root = root(path, false)?;
        let file = open_relative(&root, OsStr::new("config.json"), libc::O_RDONLY)?;
        require_single_link_regular(&file)?;
        if file.metadata()?.len() > 4096 {
            return Err(io::Error::other("Oversized message config"));
        }
        let config: MessageConfig = serde_json::from_reader(file)?;
        config.validate()?;
        Ok(config)
    };
    match read() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(MessageConfig::default()),
        other => other,
    }
}
pub fn save_config(path: &Path, config: &MessageConfig) -> io::Result<()> {
    config.validate()?;
    let root = root(path, true)?;
    let mut random = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    let token: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let name = format!("config-{token}.tmp");
    let mut file = open_relative(
        &root,
        OsStr::new(&name),
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
    )?;
    let result = (|| {
        file.write_all(&serde_json::to_vec(config)?)?;
        file.sync_all()?;
        let name = CString::new(name.as_str())?;
        // Rename replaces the entry, never follows an existing symlink.
        if unsafe {
            libc::renameat(
                root.as_raw_fd(),
                name.as_ptr(),
                root.as_raw_fd(),
                c"config.json".as_ptr(),
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
        root.sync_all()
    })();
    if result.is_err() {
        unlink(&root, &name);
    }
    result?;
    // Retention is applied at the next run boundary, never unlink an active writer here.
    Ok(())
}
fn unlink(dir: &File, name: &str) {
    if let Ok(name) = CString::new(name) {
        unsafe {
            libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0);
        }
    }
}
fn list(dir: &File) -> io::Result<Vec<MessageRun>> {
    // /proc resolves our already-pinned descriptor, not a mutable game path.
    let mut result = Vec::new();
    for entry in std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|s| s.strip_suffix(".jsonl")) else {
            continue;
        };
        if valid_id(id).is_err() {
            continue;
        }
        let Ok(file) = open_relative(dir, &name, libc::O_RDONLY) else {
            continue;
        };
        if require_single_link_regular(&file).is_err() {
            continue;
        }
        result.push(MessageRun {
            run_id: id.into(),
            size_bytes: file.metadata()?.len(),
        });
    }
    fn order(id: &str) -> (u64, u64) {
        let mut parts = id.split('-');
        (
            parts.next().and_then(|p| p.parse().ok()).unwrap_or(0),
            parts.next().and_then(|p| p.parse().ok()).unwrap_or(1),
        )
    }
    result.sort_by(|a, b| order(&b.run_id).cmp(&order(&a.run_id)));
    Ok(result)
}
fn prune(dir: &File, keep: usize, current: Option<&str>) -> io::Result<()> {
    let mut retained = usize::from(current.is_some());
    for run in list(dir)? {
        if Some(run.run_id.as_str()) == current {
            continue;
        }
        if retained < keep {
            retained += 1;
        } else {
            unlink(dir, &format!("{}.jsonl", run.run_id));
        }
    }
    Ok(())
}
pub(crate) fn delete_run(path: &Path, id: &str) -> io::Result<()> {
    valid_id(id)?;
    let dir = runs(path, false)?;
    let name = format!("{id}.jsonl");
    let file = open_relative(&dir, OsStr::new(&name), libc::O_PATH)?;
    // Retention may already have removed this entry after openat.
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    if metadata.nlink() == 0 {
        return Err(io::ErrorKind::NotFound.into());
    }
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(io::Error::other("Expected a single-link regular file"));
    }
    let name = CString::new(name)?;
    // SAFETY: pinned parent and validated single component; unlinkat never follows
    // a replacement symlink or recurses into a replacement directory.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
pub fn history(path: &Path) -> io::Result<Vec<MessageRun>> {
    match runs(path, false) {
        Ok(dir) => list(&dir),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e),
    }
}
fn decode_archive_batch(line: &[u8], id: &str) -> io::Result<StoredBatch> {
    let mut batch: StoredBatch = serde_json::from_slice(line)?;
    batch.batch.validate()?;
    if batch.run_id != id {
        return Err(io::Error::other("Message run identity mismatch"));
    }
    // Older archives mixed stdin submissions into the game stream. Preserve
    // the batch cursor and drop counts, but expose only game-origin messages.
    batch.batch.messages.retain(|m| matches!(m.source.as_str(), "bridge" | "server"));
    Ok(batch)
}
pub fn read_run(path: &Path, id: &str, after: u64, limit: usize) -> io::Result<Vec<StoredBatch>> {
    valid_id(id)?;
    let dir = runs(path, false)?;
    let file = open_relative(&dir, OsStr::new(&format!("{id}.jsonl")), libc::O_RDONLY)?;
    require_single_link_regular(&file)?;
    if file.metadata()?.len() > 1024 * 1024 * 1024 {
        return Err(io::Error::other("Oversized message archive"));
    }
    let mut batches = Vec::new();
    let mut reader = io::BufReader::new(file.take(1024 * 1024 * 1024));
    loop {
        let mut line = Vec::new();
        let bytes = reader
            .by_ref()
            .take(1024 * 1024 + 1)
            .read_until(b'\n', &mut line)?;
        if bytes == 0 {
            break;
        }
        if bytes > 1024 * 1024 {
            return Err(io::Error::other("Oversized message batch"));
        }
        // A crash may leave a partial final append. Never manufacture that batch.
        if line.last() != Some(&b'\n') {
            break;
        }
        let batch = decode_archive_batch(&line, id)?;
        if batch.sequence > after {
            batches.push(batch);
        }
        if batches.len() >= limit.clamp(1, 100) {
            break;
        }
    }
    Ok(batches)
}
/// Initial latest-run snapshots read only a bounded tail, never scan a huge archive.
pub fn read_tail(path: &Path, id: &str, limit: usize) -> io::Result<Vec<StoredBatch>> {
    use std::io::{Seek, SeekFrom};
    valid_id(id)?;
    let dir = runs(path, false)?;
    let mut file = open_relative(&dir, OsStr::new(&format!("{id}.jsonl")), libc::O_RDONLY)?;
    require_single_link_regular(&file)?;
    let offset = file.metadata()?.len().saturating_sub(2 * 1024 * 1024);
    file.seek(SeekFrom::Start(offset))?;
    let mut reader = io::BufReader::new(file.take(2 * 1024 * 1024));
    if offset > 0 {
        let mut discard = Vec::new();
        reader
            .by_ref()
            .take(1024 * 1024 + 1)
            .read_until(b'\n', &mut discard)?;
    }
    let mut batches = std::collections::VecDeque::new();
    loop {
        let mut line = Vec::new();
        let size = reader
            .by_ref()
            .take(1024 * 1024 + 1)
            .read_until(b'\n', &mut line)?;
        if size == 0 || line.last() != Some(&b'\n') {
            break;
        }
        if size > 1024 * 1024 {
            return Err(io::Error::other("Oversized message batch"));
        }
        let batch = decode_archive_batch(&line, id)?;
        batches.push_back(batch);
        if batches.len() > limit.clamp(1, 100) {
            batches.pop_front();
        }
    }
    Ok(batches.into_iter().collect())
}
pub struct MessageWriter {
    file: File,
    buffer: Vec<u8>,
    dir: File,
    older: Vec<MessageRun>,
    pub run_id: String,
    pub config: MessageConfig,
    sequence: u64,
    size: u64,
    pub dropped: u64,
    pub failed: bool,
}
impl MessageWriter {
    pub fn create(path: &Path, id: &str) -> io::Result<Self> {
        valid_id(id)?;
        let config = config(path)?;
        let dir = runs(path, true)?;
        let file = open_relative(
            &dir,
            OsStr::new(&format!("{id}.jsonl")),
            libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_EXCL,
        )?;
        require_single_link_regular(&file)?;
        prune(&dir, config.retention_runs, Some(id))?;
        let older = list(&dir)?.into_iter().filter(|r| r.run_id != id).collect();
        let mut writer = Self {
            file,
            buffer: Vec::with_capacity(65536),
            dir,
            older,
            run_id: id.into(),
            config,
            sequence: 0,
            size: 0,
            dropped: 0,
            failed: false,
        };
        writer.make_room(0)?;
        Ok(writer)
    }
    fn make_room(&mut self, bytes: u64) -> io::Result<()> {
        // Manual deletion can free space mid-run. Reconcile the cache only under
        // pressure so stale sizes do not cause eviction of unrelated archives.
        if !self.older.is_empty() && self.size + bytes + self.older.iter().map(|r| r.size_bytes).sum::<u64>()
            > self.config.max_total_bytes
        {
            self.older = list(&self.dir)?.into_iter().filter(|r| r.run_id != self.run_id).collect();
        }
        while self.size + bytes + self.older.iter().map(|r| r.size_bytes).sum::<u64>()
            > self.config.max_total_bytes
        {
            if let Some(old) = self.older.pop() {
                let name = CString::new(format!("{}.jsonl", old.run_id))?;
                if unsafe { libc::unlinkat(self.dir.as_raw_fd(), name.as_ptr(), 0) } < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::NotFound {
                        return Err(error);
                    }
                }
            } else {
                require_single_link_regular(&self.file)?;
                self.file.set_len(0)?;
                self.buffer.clear();
                self.size = 0;
                break;
            }
        }
        Ok(())
    }
    pub fn append(&mut self, batch: MessageBatch) -> io::Result<()> {
        batch.validate()?;
        let stored = StoredBatch {
            run_id: self.run_id.clone(),
            sequence: self.sequence + 1,
            batch,
        };
        self.append_stored(&stored)?;
        self.flush_buffer()
    }
    fn flush_buffer(&mut self) -> io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        require_single_link_regular(&self.file)?;
        self.file.write_all(&self.buffer)?;
        self.buffer.clear();
        self.file.flush()
    }
    fn append_stored(&mut self, stored: &StoredBatch) -> io::Result<()> {
        self.dropped = self.dropped.saturating_add(stored.batch.dropped);
        let count = stored.batch.messages.len() as u64;
        let mut bytes = serde_json::to_vec(stored)?;
        bytes.push(b'\n');
        if self.failed || bytes.len() as u64 > self.config.max_total_bytes {
            self.dropped = self.dropped.saturating_add(count);
            return Ok(());
        }
        let result: io::Result<()> = (|| {
            self.make_room(bytes.len() as u64)?;
            require_single_link_regular(&self.file)?;
            self.buffer.extend_from_slice(&bytes);
            if self.buffer.len() >= 65536 {
                self.flush_buffer()?;
            }
            Ok(())
        })();
        if result.is_err() {
            self.failed = true;
            self.dropped = self.dropped.saturating_add(count);
        }
        result?;
        self.size += bytes.len() as u64;
        self.sequence = stored.sequence;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn batch(text: &str) -> MessageBatch {
        MessageBatch {
            messages: vec![GameMessage {
                kind: "chat".into(),
                timestamp_ms: 1,
                player_uuid: None,
                player_name: Some("Alex".into()),
                text: text.into(),
                source: bridge_source(),
                details: None,
            }],
            dropped: 0,
        }
    }
    #[test]
    fn archives_are_batched_per_run_and_retained() {
        let temp = tempfile::tempdir().unwrap();
        let cfg = MessageConfig {
            retention_runs: 2,
            ..Default::default()
        };
        save_config(temp.path(), &cfg).unwrap();
        for id in ["1700000000001", "1700000000002", "1700000000003"] {
            let mut writer = MessageWriter::create(temp.path(), id).unwrap();
            writer.append(batch("hello")).unwrap();
            writer.append(batch("world")).unwrap();
        }
        let runs = history(temp.path()).unwrap();
        assert_eq!(runs.len(), 2);
        let rows = read_run(temp.path(), &runs[0].run_id, 1, 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].batch.messages[0].text, "world");
        assert_eq!(config(temp.path()).unwrap(), cfg);
        assert!(read_run(temp.path(), "../secret", 0, 10).is_err());
    }
    #[test]
    fn rejects_links_and_bounds_batches_and_storage() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), temp.path().join(".mcs")).unwrap();
        assert!(MessageWriter::create(temp.path(), "1").is_err());
        assert!(history(outside.path()).unwrap().is_empty());
        std::fs::remove_file(temp.path().join(".mcs")).unwrap();
        let mut writer = MessageWriter::create(temp.path(), "1").unwrap();
        assert!(writer.append(batch(&"a".repeat(MAX_TEXT + 1))).is_err());
        writer.config.max_total_bytes = 1;
        writer.append(batch("hi")).unwrap();
        assert_eq!(writer.dropped, 1);
        assert!(read_run(temp.path(), "1", 0, 10).unwrap().is_empty());
        let archive = temp.path().join(".mcs/messages/runs/1.jsonl");
        std::fs::hard_link(&archive, temp.path().join("alias")).unwrap();
        assert!(read_run(temp.path(), "1", 0, 10).is_err());
    }
}
