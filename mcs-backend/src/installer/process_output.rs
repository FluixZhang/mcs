//! Bounded, live stdout/stderr forwarding for headless installer processes.
//! No detached pipe readers: dropping this future also drops (and kills) its child.
use super::types::LogLevel;
use std::{collections::VecDeque, io, process::{Output, Stdio}, sync::Arc, time::Duration};
use tokio::{io::AsyncReadExt, process::Command, time::{interval_at, Instant, MissedTickBehavior}};

type Logger = Arc<dyn Fn(&str, LogLevel, &str) + Send + Sync>;
const LINE_BYTES: usize = 1024;
const BATCH_CHARS: usize = 1800; // Import coordinator retains at most 2000 chars/message.
const TAIL_BYTES: usize = 4096;
const MAX_MESSAGES: usize = 512;
const MAX_BYTES: usize = 512 * 1024;

#[derive(Default)]
struct Budget { messages: usize, bytes: usize, warned: bool }
struct Stream {
    name: &'static str,
    line: Vec<u8>,
    long_line: bool,
    batch: String,
    batch_chars: usize,
    tail: VecDeque<u8>,
}
impl Stream {
    fn new(name: &'static str) -> Self {
        Self { name, line: Vec::new(), long_line: false, batch: String::new(), batch_chars: 0, tail: VecDeque::new() }
    }
    fn push(&mut self, bytes: &[u8], budget: &mut Budget, log: &Logger) {
        for &byte in bytes {
            if matches!(byte, b'\r' | b'\n') {
                self.finish_line(budget, log);
            } else if self.line.len() < LINE_BYTES {
                self.line.push(byte);
            } else {
                self.long_line = true;
            }
        }
    }
    fn finish_line(&mut self, budget: &mut Budget, log: &Logger) {
        if self.line.is_empty() && !self.long_line { return; }
        let mut line: String = String::from_utf8_lossy(&self.line).chars()
            .filter(|c| !c.is_control() || *c == '\t').collect();
        // Omit obvious credential fields accidentally printed by installers.
        // This is conservative filtering, not a universal secret detector.
        let lower = line.to_ascii_lowercase();
        let sensitive = lower.contains("bearer ") || lower.contains("bearer\t")
            || ["password", "token", "secret", "authorization", "api_key", "api-key", "cookie", "signature", "credential"].iter().any(|key|
                lower.match_indices(key).any(|(at, _)| matches!(lower[at + key.len()..].trim_start().chars().next(), Some('=' | ':'))));
        if sensitive { line = "[sensitive installer output omitted]".into(); }
        if self.long_line { line.push_str(" [line truncated]"); }
        self.line.clear(); self.long_line = false;
        for byte in line.bytes().chain(std::iter::once(b'\n')) {
            self.tail.push_back(byte);
            if self.tail.len() > TAIL_BYTES { self.tail.pop_front(); }
        }
        let chars = line.chars().count() + 1;
        if self.batch_chars + chars > BATCH_CHARS { self.flush(budget, log); }
        self.batch.push_str(&line); self.batch.push('\n'); self.batch_chars += chars;
    }
    fn flush(&mut self, budget: &mut Budget, log: &Logger) {
        if self.batch.is_empty() { return; }
        let message = format!("[installer {}]\n{}", self.name, self.batch.trim_end_matches('\n'));
        if budget.messages < MAX_MESSAGES && budget.bytes + message.len() <= MAX_BYTES {
            budget.messages += 1; budget.bytes += message.len();
            log("resolve_loader", LogLevel::INFO, &message);
        } else if !budget.warned {
            budget.warned = true;
            log("resolve_loader", LogLevel::WARN, "Installer output capture limit reached; further output omitted, pipes are still drained and the exit status is still checked.");
        }
        self.batch.clear(); self.batch_chars = 0;
    }
    fn finish(&mut self, budget: &mut Budget, log: &Logger) {
        self.finish_line(budget, log); self.flush(budget, log);
    }
}

pub(super) async fn run_logged(command: &mut Command, log: Logger) -> io::Result<Output> {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = command.spawn()?;
    let mut stdout = child.stdout.take().ok_or_else(|| io::Error::other("missing installer stdout"))?;
    let mut stderr = child.stderr.take().ok_or_else(|| io::Error::other("missing installer stderr"))?;
    let mut out = Stream::new("stdout");
    let mut err = Stream::new("stderr");
    let mut budget = Budget::default();
    let (mut out_open, mut err_open) = (true, true);
    let mut status = None;
    let mut out_buffer = [0; 4096];
    let mut err_buffer = [0; 4096];
    let period = Duration::from_millis(100);
    let mut timer = interval_at(Instant::now() + period, period);
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    while status.is_none() || out_open || err_open {
        tokio::select! {
            read = stdout.read(&mut out_buffer), if out_open => {
                let count = read?;
                if count == 0 { out_open = false; out.finish(&mut budget, &log); }
                else { out.push(&out_buffer[..count], &mut budget, &log); }
            }
            read = stderr.read(&mut err_buffer), if err_open => {
                let count = read?;
                if count == 0 { err_open = false; err.finish(&mut budget, &log); }
                else { err.push(&err_buffer[..count], &mut budget, &log); }
            }
            result = child.wait(), if status.is_none() => { status = Some(result?); }
            _ = timer.tick() => { out.flush(&mut budget, &log); err.flush(&mut budget, &log); }
        }
    }
    Ok(Output { status: status.expect("loop waits for child"), stdout: out.tail.into_iter().collect(), stderr: err.tail.into_iter().collect() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    fn logger() -> (Logger, Arc<Mutex<Vec<String>>>) {
        let rows = Arc::new(Mutex::new(Vec::new()));
        let copy = rows.clone();
        (Arc::new(move |stage, _, text| { assert_eq!(stage, "resolve_loader"); copy.lock().unwrap().push(text.into()); }), rows)
    }
    #[tokio::test]
    async fn forwards_both_pipes_live_and_preserves_failure() {
        let (log, rows) = logger();
        let mut command = Command::new("sh");
        command.args(["-c", "printf 'out-first\\n'; printf 'err-first\\r' >&2; sleep 0.4; printf 'last-without-newline' >&2; exit 7"]);
        let run = run_logged(&mut command, log);
        tokio::pin!(run);
        tokio::select! {
            result = &mut run => panic!("exited before live observation: {result:?}"),
            _ = tokio::time::sleep(Duration::from_millis(250)) => {}
        }
        let live = rows.lock().unwrap().join("\n");
        assert!(live.contains("out-first") && live.contains("err-first"), "{live}");
        let output = run.await.unwrap();
        assert_eq!(output.status.code(), Some(7));
        assert!(String::from_utf8_lossy(&output.stderr).contains("last-without-newline"));
        let messages = rows.lock().unwrap().join("\n");
        assert!(messages.contains("[installer stdout]") && messages.contains("[installer stderr]"));
    }
    #[test]
    fn bounds_lines_batches_total_capture_and_redacts_credentials() {
        let (log, rows) = logger();
        let mut stream = Stream::new("stdout");
        let mut budget = Budget::default();
        stream.push(b"rcon.password=fixture-private\n", &mut budget, &log);
        stream.push(&vec![b'x'; 100_000], &mut budget, &log);
        stream.push(b"\n", &mut budget, &log);
        for _ in 0..10000 { stream.push(&vec![b'a'; 1000], &mut budget, &log); stream.push(b"\n", &mut budget, &log); }
        stream.finish(&mut budget, &log);
        let rows = rows.lock().unwrap();
        assert!(rows.len() <= MAX_MESSAGES + 1);
        assert!(rows.iter().all(|row| row.chars().count() <= 2000));
        assert!(rows.iter().any(|row| row.contains("line truncated")));
        assert_eq!(rows.iter().filter(|row| row.contains("capture limit reached")).count(), 1);
        assert!(!rows.iter().any(|row| row.contains("fixture-private")));
        assert!(stream.tail.len() <= TAIL_BYTES);
    }
    #[tokio::test]
    async fn successful_and_missing_commands_keep_their_outcomes() {
        let (log, rows) = logger();
        let mut command = Command::new("sh"); command.args(["-c", "printf 'ready\\n'"]);
        assert!(run_logged(&mut command, log.clone()).await.unwrap().status.success());
        assert!(rows.lock().unwrap().join("\n").contains("ready"));
        let mut absent = Command::new("/nonexistent-mcs-installer-test");
        assert!(run_logged(&mut absent, log).await.is_err());
    }
    #[tokio::test]
    async fn timeout_drops_child_but_keeps_already_forwarded_output() {
        let (log, rows) = logger();
        let temp = tempfile::tempdir().unwrap();
        let pid_file = temp.path().join("pid");
        let mut command = Command::new("sh");
        command.args(["-c", "echo $$ > \"$1\"; echo before-timeout; exec sleep 60", "fixture"]); command.arg(&pid_file);
        assert!(tokio::time::timeout(Duration::from_millis(400), run_logged(&mut command, log)).await.is_err());
        assert!(rows.lock().unwrap().join("\n").contains("before-timeout"));
        let pid: i32 = std::fs::read_to_string(pid_file).unwrap().trim().parse().unwrap();
        for _ in 0..100 {
            if unsafe { libc::kill(pid, 0) } != 0 { return; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed-out fixture process still present");
    }
}
