use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};
use tracing_subscriber::{fmt::writer::MakeWriterExt, EnvFilter};

const SEGMENT_BYTES: u64 = 10 * 1024 * 1024;
const ARCHIVES: usize = 4;

pub fn init(data_root: &Path) -> io::Result<()> {
    let dir = data_root.join("logs");
    let file = RollingLog::open(&dir, SEGMENT_BYTES).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("opening service log in {}: {err}", dir.display()),
        )
    })?;
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,mcs_backend=debug".into()),
        )
        .with_ansi(false)
        .with_writer(io::stdout.and(Mutex::new(file)))
        .init();
    Ok(())
}

struct RollingLog {
    path: PathBuf,
    current: Option<File>,
    len: u64,
    limit: u64,
}

impl RollingLog {
    fn open(dir: &Path, limit: u64) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let mut log = Self {
            path: dir.join("mcs-backend.log"),
            current: None,
            len: 0,
            limit,
        };
        log.reopen()?;
        Ok(log)
    }

    fn reopen(&mut self) -> io::Result<()> {
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let file = options.open(&self.path)?;
        self.len = file.metadata()?.len();
        self.current = Some(file);
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        self.current.take();
        for n in (1..ARCHIVES).rev() {
            let src = self.path.with_extension(format!("log.{n}"));
            let dst = self.path.with_extension(format!("log.{}", n + 1));
            match fs::rename(src, dst) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => (),
                result => result?,
            }
        }
        fs::rename(&self.path, self.path.with_extension("log.1"))?;
        self.reopen()
    }
}

impl Write for RollingLog {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.current.is_none() {
            self.reopen()?;
        }
        // Rotate BETWEEN formatted events. An oversized event gets its own segment.
        if self.len > 0 && self.len.saturating_add(buf.len() as u64) > self.limit {
            self.rotate()?;
        }
        let written = self.current.as_mut().unwrap().write(buf)?;
        self.len += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.current.as_mut().map_or(Ok(()), Write::flush)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_matching_filtered_records_to_stdout_and_disk() {
        // Install the real global subscriber in an isolated process to capture stdout.
        const ROOT: &str = "MCS_TEST_SERVICE_LOG_ROOT";
        if let Some(root) = std::env::var_os(ROOT) {
            init(Path::new(&root)).unwrap();
            tracing::info!("filtered marker");
            tracing::warn!("persisted marker");
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "service_log::tests::emits_matching_filtered_records_to_stdout_and_disk",
                "--nocapture",
            ])
            .env(ROOT, temp.path())
            .env("RUST_LOG", "warn")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let saved = fs::read_to_string(temp.path().join("logs/mcs-backend.log")).unwrap();
        assert!(saved.contains("persisted marker"));
        assert!(!saved.contains("filtered marker"));
        assert!(String::from_utf8_lossy(&output.stdout).contains(&saved));
    }

    #[test]
    fn appends_after_restart_and_bounds_rotated_files() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("logs");
        RollingLog::open(&dir, 4)
            .unwrap()
            .write_all(b"a\n")
            .unwrap();
        let mut log = RollingLog::open(&dir, 4).unwrap();
        log.write_all(b"b\n").unwrap();
        let active = dir.join("mcs-backend.log");
        assert_eq!(fs::read(&active).unwrap(), b"a\nb\n");
        fs::write(dir.join("other.log"), "keep").unwrap();
        for n in 1..=8 {
            log.write_all(format!("event {n}\n").as_bytes()).unwrap();
        }
        assert_eq!(fs::read_to_string(active).unwrap(), "event 8\n");
        for n in 1..=ARCHIVES {
            assert_eq!(
                fs::read_to_string(dir.join(format!("mcs-backend.log.{n}"))).unwrap(),
                format!("event {}\n", 8 - n)
            );
        }
        assert_eq!(fs::read(dir.join("other.log")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(dir).unwrap().count(), ARCHIVES + 2);
    }
}
