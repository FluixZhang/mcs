//! Installer, processor JVMs, runtime probe and unpacker all use this runner.
use super::{Progress, Result};
use std::{fs, io, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

struct Group(i32);
impl Drop for Group {
    fn drop(&mut self) {
        unsafe {
            libc::kill(-self.0, libc::SIGKILL);
        }
    }
}
async fn tail(mut pipe: impl AsyncRead + Unpin) -> io::Result<String> {
    let mut buf = [0; 4096];
    let mut bytes = Vec::new();
    loop {
        let n = pipe.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n]);
        if bytes.len() > 4096 {
            bytes.drain(..bytes.len() - 4096);
        }
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
// Count logical bytes (not filesystem blocks); stop a runaway installer before
// publication rather than blindly walking arbitrarily deep / large trees.
fn measure(dir: &Path, depth: u8, budget: &mut (usize, u64)) -> Result<()> {
    if depth > 40 {
        return Err("Installer directory nesting limit exceeded".into());
    }
    let entries = match fs::read_dir(dir) {
        // A processor may have removed its private tmp directory mid-scan.
        Err(e) if depth > 0 && e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    for ent in entries {
        let path = ent?.path();
        let m = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        budget.0 = budget
            .0
            .checked_sub(1)
            .ok_or("Installer entry limit exceeded")?;
        if m.is_file() {
            budget.1 = budget
                .1
                .checked_sub(m.len())
                .ok_or("Installer staging byte limit exceeded")?;
        } else if m.is_dir() {
            measure(&path, depth + 1, budget)?;
        }
    }
    Ok(())
}
/// A nonzero *normal* exit after failed library fetches is retryable; kill,
/// timeout and resource-limit failures are never mistaken for network errors.
#[derive(Debug, thiserror::Error)]
#[error("{name} failed ({status}){detail}")]
pub(super) struct ExitFailure {
    name: String,
    status: std::process::ExitStatus,
    pub(super) incomplete_download: bool,
    detail: String,
}

pub(super) fn installer_active_processors() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(2, 4)
}
pub(super) fn reserve(work: &Path, needed: u64) -> Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let path = CString::new(work.as_os_str().as_bytes())?;
    let mut buf = std::mem::MaybeUninit::uninit();
    if unsafe { libc::statvfs(path.as_ptr(), buf.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let v = unsafe { buf.assume_init() };
    if (v.f_bavail as u64).saturating_mul(v.f_frsize as u64) < needed {
        return Err("Insufficient free space for exact seed provisioning".into());
    }
    Ok(())
}
pub(super) fn library_size(dir: &Path) -> Result<u64> {
    let mut budget = (40_000, 2 << 30);
    measure(dir, 0, &mut budget)?;
    Ok((2 << 30) - budget.1)
}
const WORK_BUDGET: (usize, u64) = (40_000, 3 << 30);
const REPORT_INTERVAL: Duration = Duration::from_secs(30);

// Reuse the safety scan rather than traversing a changing tree twice. These
// are observations of staging, not file-download counts or a percent complete.
fn report_workspace(
    progress: &Progress,
    elapsed: Duration,
    last: &mut Duration,
    remaining: (usize, u64),
) {
    if elapsed.saturating_sub(*last) < REPORT_INTERVAL {
        return;
    }
    *last = elapsed;
    progress.log(format!(
        "Installer attempt running ({}s): private workspace scan observed {} entries, {} logical size",
        elapsed.as_secs(),
        WORK_BUDGET.0 - remaining.0,
        crate::foundation_cache::format_bytes(WORK_BUDGET.1 - remaining.1)
    ));
}

pub(super) async fn run(cmd: Command, work: &Path, limit: Duration, name: &str) -> Result<String> {
    run_observed(cmd, work, limit, name, None).await
}

pub(super) async fn run_observed(
    mut cmd: Command,
    work: &Path,
    limit: Duration,
    name: &str,
    progress: Option<&Progress>,
) -> Result<String> {
    let home = work
        .to_str()
        .filter(|s| !s.contains(['"', '\n', '\r']))
        .ok_or("Unsupported validation workspace path")?;
    // Include processor JVMs, not just the top-level installer. A quoted
    // option is a JVM argv token (there is no shell interpreting this string).
    let cpus = installer_active_processors();
    let java_options = format!(
        r#"-Xmx1024M -XX:ActiveProcessorCount={cpus} -XX:+UseParallelGC "-Duser.home={home}" "-Djava.io.tmpdir={home}/tmp""#
    );
    cmd.current_dir(work)
        .env_clear()
        .env("HOME", work)
        .env("TMPDIR", work.join("tmp"))
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .env("JAVA_TOOL_OPTIONS", java_options)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0);
    let parent = unsafe { libc::getpid() };
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) < 0 || libc::getppid() != parent {
                return Err(io::Error::other("Seed provisioner lost"));
            }
            for (resource, max) in [
                (libc::RLIMIT_CORE, 0),
                (libc::RLIMIT_AS, 8u64 << 30),
                (libc::RLIMIT_NOFILE, 1024),
                (libc::RLIMIT_FSIZE, 1 << 30),
                (libc::RLIMIT_CPU, 600),
            ] {
                let mut lim = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                if libc::getrlimit(resource, &mut lim) < 0 {
                    return Err(io::Error::last_os_error());
                }
                lim.rlim_max = lim.rlim_max.min(max);
                lim.rlim_cur = lim.rlim_cur.min(lim.rlim_max);
                if libc::setrlimit(resource, &lim) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Cannot start {name}: {e}"))?;
    let group = Group(child.id().ok_or("Missing installer PID")? as i32);
    let out = child.stdout.take().unwrap();
    let err = child.stderr.take().unwrap();
    let all = async { tokio::try_join!(child.wait(), tail(out), tail(err)) };
    tokio::pin!(all);
    let deadline = tokio::time::sleep(limit);
    tokio::pin!(deadline);
    let interval = Duration::from_secs(2);
    let started = tokio::time::Instant::now();
    let mut last_report = Duration::ZERO;
    let mut monitor = tokio::time::interval_at(started + interval, interval);
    monitor.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let (status, out, err) = loop {
        tokio::select! {
            result=&mut all=>break result?,
            _=&mut deadline=>return Err(format!("{name} timed out").into()),
            _ = monitor.tick() => {
                reserve(work, 256 << 20)?;
                let mut remaining = WORK_BUDGET;
                measure(work, 0, &mut remaining)?;
                if let Some(progress) = progress {
                    report_workspace(progress, started.elapsed(), &mut last_report, remaining);
                }
            }
        }
    };
    drop(group);
    if !status.success() {
        let output = format!("{out}\n{err}");
        let lower = output.to_ascii_lowercase();
        let incomplete_download = status.code() == Some(1)
            && [
                "failed to download",
                "read timed out",
                "connection reset",
                "connect timed out",
                "unknownhostexception",
            ]
            .iter()
            .any(|msg| lower.contains(msg));
        // Extract up to 3 diagnostic lines (scrubbing workspace paths) so errors are actionable.
        let summary_lines: Vec<String> = output
            .lines()
            .map(str::trim)
            .filter(|l| {
                !l.is_empty()
                    && !l.starts_with("Picked up JAVA_TOOL_OPTIONS")
                    && {
                        let ll = l.to_ascii_lowercase();
                        ll.contains("exception")
                            || ll.contains("error")
                            || ll.contains("failed")
                            || ll.contains("timed out")
                            || ll.contains("caused by")
                    }
            })
            .rev()
            .take(3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|l| l.replace(home, "<work>").chars().take(240).collect())
            .collect();
        if let Some(progress) = progress {
            for line in &summary_lines {
                progress.log(format!("{name} error: {line}"));
            }
        }
        let detail = if summary_lines.is_empty() {
            String::new()
        } else {
            format!(": {}", summary_lines.join(" | "))
        };
        return Err(ExitFailure {
            incomplete_download,
            name: name.to_owned(),
            status,
            detail,
        }
        .into());
    }
    Ok(format!("{out}\n{err}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn installer_reports_are_rate_limited_numeric_snapshots() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("secret-folder")).unwrap();
        fs::write(tmp.path().join("secret-folder/credentials"), b"secret").unwrap();
        let mut remaining = WORK_BUDGET;
        measure(tmp.path(), 0, &mut remaining).unwrap();
        let progress = Progress::default();
        progress.phase("installing_server");
        let mut last = Duration::ZERO;
        for secs in [2, 28, 30, 32, 58, 60, 60] {
            report_workspace(&progress, Duration::from_secs(secs), &mut last, remaining);
        }
        let (_, _, stages) = progress.diagnostics();
        assert_eq!(stages[0].lines, [
            "Installer attempt running (30s): private workspace scan observed 2 entries, 6 B logical size",
            "Installer attempt running (60s): private workspace scan observed 2 entries, 6 B logical size",
        ]);
    }
}
