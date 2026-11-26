//! Disposable live probe for trusted, server-selected installer releases. Paths in
//! `ValidationInput` are *not* client inputs. Never use a running instance's JVM
//! options, working directory, world, properties, environment, or mods directory.
use crate::instance::manager::{open_directory_nofollow, open_relative};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{io::AsyncWriteExt, net::UnixListener, process::Command, time::timeout};
mod protocol;

#[derive(Clone, Debug)]
pub struct ValidationInput {
    pub mc_version: String,
    pub loader: String,
    pub loader_version: String,
    pub bridge_version: String,
    pub bridge_sha256: String,
    /// Trusted lab-owned directory below the application data root.
    pub work_root: PathBuf,
    pub java: PathBuf,
    pub libraries: PathBuf,
    pub bridge_jar: PathBuf,
    /// When true and the probe fails, retain the disposable work directory with a
    /// `.mcs-retained.json` marker so administrators can inspect/clean it later.
    pub retain_on_failure: bool,
}

#[derive(Default, Debug, Serialize)]
pub struct ValidationEvidence {
    pub passed: bool,
    /// Only a successfully spawned loader JVM can produce runtime evidence.
    pub jvm_started: bool,
    /// Only observations, never inferred from hello capabilities or manifests.
    pub checks: BTreeMap<String, Value>,
    pub failed_checks: BTreeMap<String, String>,
    pub skipped_checks: BTreeMap<String, String>,
    pub error: Option<String>,
    pub elapsed_ms: u64,
    pub sha256: Option<String>,
    pub exit_code: Option<i32>,
    pub log_tail: Option<String>,
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const STARTUP: Duration = Duration::from_secs(150);

fn argfile(i: &ValidationInput) -> Result<PathBuf> {
    if i.bridge_sha256.len() != 64 || !i.bridge_sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid release digest".into());
    }
    if !release_id(&i.bridge_version) {
        return Err("expected exact bridge version".into());
    }
    Ok(launch_argfile(&i.loader, &i.mc_version, &i.loader_version)?)
}

/// Path components accepted by both the catalog and immutable seed index.
pub(crate) fn valid_mc(mc: &str) -> bool {
    mc.len() <= 32 && (2..=3).contains(&mc.split('.').count()) && mc.split('.').all(|p|
        (p == "0" || !p.starts_with('0')) && p.parse::<u32>().is_ok() && p.bytes().all(|b|b.is_ascii_digit()))
}
pub(crate) fn valid_build(v: &str) -> bool {
    v.as_bytes().first().is_some_and(u8::is_ascii_digit) && super::artifact::safe_artifact_id(v)
}
fn release_id(v: &str) -> bool {
    v.len() <= 100
        && v.as_bytes().first().is_some_and(u8::is_ascii_digit)
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'+'))
}

// Fabric publishes SemVer (+build metadata included) and historical four-integer release IDs.
fn fabric_version(v: &str) -> bool {
    let numeric = |s: &str| {
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'))
    };
    let identifiers = |s: &str, pre: bool| {
        s.split('.').all(|part| {
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && (!pre || !part.bytes().all(|b| b.is_ascii_digit()) || numeric(part))
        })
    };
    let (v, metadata) = v.split_once('+').map_or((v, None), |(v, m)| (v, Some(m)));
    let (core, pre) = v.split_once('-').map_or((v, None), |(v, p)| (v, Some(p)));
    (core.split('.').count() == 3 || (pre.is_none() && metadata.is_none() && core.split('.').count() == 4))
        && core.split('.').all(numeric)
        && pre.is_none_or(|p| identifiers(p, true))
        && metadata.is_none_or(|m| identifiers(m, false))
}

/// Relative to the private seed or staged run root; never derived from client paths.
pub(crate) fn launch_argfile(
    loader: &str,
    mc: &str,
    build: &str,
) -> std::result::Result<PathBuf, String> {
    if mc.len() > 32
        || !(2..=3).contains(&mc.split('.').count())
        || !mc.split('.').all(|s| {
            !s.is_empty()
                && (s == "0" || !s.starts_with('0'))
                && s.bytes().all(|b| b.is_ascii_digit())
        })
    {
        return Err("expected exact Minecraft release".into());
    }
    if !release_id(build) {
        return Err("expected exact loader version".into());
    }
    let module = match loader {
        "fabric" if !fabric_version(build) => {
            return Err("expected exact Fabric loader release".into())
        }
        "forge" => return Ok(super::forge_release::ForgeRelease::exact(mc, build)?.argfile()),
        "fabric" => format!("mcs/fabric/{mc}/{build}"),
        "neoforge" => {
            if crate::installer::loader::neoforge_release_prefix(mc).is_none() {
                return Err("expected an exact NeoForge Minecraft release".into());
            }
            crate::installer::loader::validate_neoforge_release(mc, build)?;
            if mc == "1.20.1" {
                format!("net/neoforged/forge/{mc}-{build}")
            } else {
                format!("net/neoforged/neoforge/{build}")
            }
        }
        _ => return Err("unknown validation loader".into()),
    };
    Ok(PathBuf::from(format!("libraries/{module}/unix_args.txt")))
}

// A writable seed is never linked into the sandbox. Copy only regular entries
// under the trusted libraries root, not siblings (not even user_jvm_args.txt).
fn copy_libraries(
    src: &fs::File,
    dst: &Path,
    depth: usize,
    budget: &mut (u64, usize),
    until: Instant,
) -> Result<(usize, usize)> {
    use std::os::fd::AsRawFd;
    let (mut reflinks, mut copies) = (0, 0);
    if depth > 32 {
        return Err("invalid libraries directory".into());
    }
    fs::create_dir(dst)?;
    for ent in fs::read_dir(format!("/proc/self/fd/{}", src.as_raw_fd()))? {
        let ent = ent?;
        if Instant::now() >= until || budget.1 == 0 {
            return Err("library preparation limit exceeded".into());
        }
        budget.1 -= 1;
        let name = ent.file_name();
        let target = dst.join(ent.file_name());
        let ty = ent.file_type()?;
        if ty.is_dir() {
            let child = open_relative(src, &name, libc::O_RDONLY | libc::O_DIRECTORY)?;
            let (cloned, copied) = copy_libraries(&child, &target, depth + 1, budget, until)?;
            reflinks += cloned;
            copies += copied;
        } else if ty.is_file() {
            let file = open_relative(src, &name, libc::O_RDONLY)?;
            let meta = file.metadata()?;
            if !meta.is_file() {
                return Err("invalid library file".into());
            }
            budget.0 = budget
                .0
                .checked_sub(meta.len())
                .ok_or("library byte limit exceeded")?;
            if copy_private(file, &target, meta.len())? {
                reflinks += 1;
            } else {
                copies += 1;
            }
        } else {
            return Err("symlink or non-regular entry in prepared libraries".into());
        }
    }
    Ok((reflinks, copies))
}

/// Clone data extents when available, not the writable inode. Filesystems
/// without reflinks (or across devices) get an ordinary private copy.
fn copy_private(src: fs::File, dst: &Path, size: u64) -> io::Result<bool> {
    use std::os::fd::AsRawFd;
    let mut dst = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(dst)?;
    let cloned = unsafe { libc::ioctl(dst.as_raw_fd(), libc::FICLONE, src.as_raw_fd()) } >= 0;
    if !cloned {
        io::copy(&mut io::Read::take(src, size + 1), &mut dst)?;
    }
    if dst.metadata()?.len() != size {
        return Err(io::Error::other("library size changed"));
    }
    Ok(cloned)
}

fn prepare(i: &ValidationInput, dir: &Path, args: &Path) -> Result<(String, usize, usize)> {
    let objects =
        open_directory_nofollow(i.bridge_jar.parent().ok_or("invalid bridge object path")?)?;
    let jar = open_relative(
        &objects,
        i.bridge_jar
            .file_name()
            .ok_or("invalid bridge object name")?,
        libc::O_RDONLY,
    )?;
    if !jar.metadata()?.is_file() || jar.metadata()?.len() > 16 * 1024 * 1024 {
        return Err("invalid bridge object".into());
    }
    fs::create_dir(dir.join("mods"))?;
    let mut file = fs::File::create(dir.join("mods/mcs-bridge.jar"))?;
    let mut bytes = Vec::new();
    use io::{Read, Write};
    jar.take(16 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    let sha = format!("{:x}", Sha256::digest(&bytes));
    if bytes.len() > 16 * 1024 * 1024 || sha != i.bridge_sha256 {
        return Err("bridge object digest mismatch".into());
    }
    file.write_all(&bytes)?;
    let (cloned, copied) = copy_libraries(
        &open_directory_nofollow(&i.libraries)?,
        &dir.join("libraries"),
        0,
        &mut (2u64 << 30, 40000),
        Instant::now() + Duration::from_secs(90),
    )?;
    if !dir.join(args).is_file() {
        return Err("no prepared libraries for the exact loader build".into());
    }
    if i.loader == "forge" {
        stage_forge_shim(
            dir,
            &super::forge_release::ForgeRelease::exact(&i.mc_version, &i.loader_version)?,
        )?;
    }
    fs::create_dir(dir.join("tmp"))?;
    fs::write(dir.join("eula.txt"), "eula=true\n")?;
    write_probe_config(dir)?;
    Ok((sha, cloned, copied))
}

// Modern Forge installs its executable shim twice. The libraries copy is the
// seed input; its manifest resolves class-path entries relative to the *game
// root*. Never execute run.sh or accept a root filename from installer text.
fn stage_forge_shim(dir: &Path, release: &super::forge_release::ForgeRelease<'_>) -> Result<()> {
    use io::Read;
    let args = dir.join(release.argfile());
    let mut text = String::new();
    fs::File::open(&args)?
        .take((1 << 20) + 1)
        .read_to_string(&mut text)?;
    if text.len() > 1 << 20 {
        return Err("Oversized Forge argument file".into());
    }
    let mut tokens = text.split_ascii_whitespace();
    if tokens.any(|v| v == "-jar") {
        let name = release.shim();
        if tokens.next() != Some(name.as_str()) {
            return Err("Unsupported Forge shim layout".into());
        }
        // Everything in dir/libraries is already a private regular-file copy.
        let shim = fs::File::open(args.with_file_name(&name))?;
        let size = shim.metadata()?.len();
        if !(1..=16 << 20).contains(&size) {
            return Err("Invalid Forge launch shim".into());
        }
        copy_private(shim, &dir.join(name), size)?;
    }
    Ok(())
}

fn write_probe_config(dir: &Path) -> io::Result<()> {
    fs::write(dir.join("server.properties"), concat!(
        "server-ip=127.0.0.1\nserver-port=0\n",
        "white-list=true\nenforce-whitelist=true\nmax-players=1\n",
        "online-mode=false\nenforce-secure-profile=false\n",
        "enable-query=false\nenable-rcon=false\nenable-jmx-monitoring=false\nmanagement-server-enabled=false\n",
        "use-native-transport=false\nnetwork-compression-threshold=-1\n",
        "sync-chunk-writes=false\nmax-world-size=256\n",
        "view-distance=2\nsimulation-distance=2\nlevel-type=minecraft:flat\ngenerate-structures=false\n",
        "difficulty=peaceful\nspawn-protection=0\nspawn-animals=false\nspawn-monsters=false\nspawn-npcs=false\n",
    ))?;
    // Java UUID.nameUUIDFromBytes("OfflinePlayer:McsProbe".getBytes(UTF_8)).
    fs::write(
        dir.join("whitelist.json"),
        br#"[{"name":"McsProbe","uuid":"2693578b-ef14-3a13-9f63-e15e2dcd0ca2"}]"#,
    )
}

// Discover the actual ephemeral port, never release a reserved port and guess
// which server bound it next. /proc/PID/net/tcp is namespace-wide: intersect
// LISTEN rows with the credential-checked JVM's open socket inodes. Some
// Netty/JDK combinations bind IPv4 loopback via an IPv4-mapped IPv6 socket.
fn owned_game_port(pid: u32) -> Result<u16> {
    use io::BufRead;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let proc = PathBuf::from(format!("/proc/{pid}"));
    let mut sockets = HashSet::new();
    for fd in fs::read_dir(proc.join("fd"))? {
        match fs::metadata(fd?.path()) {
            Ok(m) if m.file_type().is_socket() => {
                sockets.insert(m.ino());
            }
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (), // transient FD
            Err(e) => return Err(e.into()),
        }
    }
    let ipv4 = format!("{:08X}", u32::from_ne_bytes([127, 0, 0, 1]));
    let mapped = format!(
        "0000000000000000{:08X}{ipv4}",
        u32::from_ne_bytes([0, 0, 255, 255])
    );
    let mut port = None;
    for (table, expected_ip) in [("tcp", ipv4), ("tcp6", mapped)] {
        let file = match fs::File::open(proc.join("net").join(table)) {
            Err(e) if table == "tcp6" && e.kind() == io::ErrorKind::NotFound => continue,
            other => other?,
        };
        for line in io::BufReader::new(file).lines() {
            let line = line?;
            let mut fields = line.split_ascii_whitespace();
            let Some(local) = fields.nth(1) else { continue };
            if fields.nth(1) != Some("0A")
                || !fields
                    .nth(5)
                    .and_then(|s| s.parse().ok())
                    .is_some_and(|ino: u64| sockets.contains(&ino))
            {
                continue;
            }
            let (ip, port_hex) = local.split_once(':').ok_or("invalid JVM listener")?;
            if ip != expected_ip {
                return Err("JVM listener is not on IPv4 loopback".into());
            }
            let value = u16::from_str_radix(port_hex, 16)?;
            if value == 0 || port.replace(value).is_some() {
                return Err("ambiguous JVM game listener".into());
            }
        }
    }
    port.ok_or_else(|| "no owned loopback JVM game listener".into())
}

/// Chronological stage segments. Re-entering a phase starts a new segment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub(crate) struct StageLog {
    pub(crate) phase: String,
    pub(crate) lines: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) started_at_ms: Option<u64>,
}

// Bound summaries separately from the owned child's compatibility pipe tails.
// The byte budget also bounds history responses containing up to 256 runs.
#[derive(Clone, Default)]
pub(crate) struct Progress(Arc<std::sync::Mutex<ProgressState>>);
#[derive(Default)]
struct ProgressState {
    phase: Option<&'static str>,
    pipes: [Vec<u8>; 2],
    stages: Vec<StageLog>,
}
impl ProgressState {
    fn enter(&mut self, phase: &'static str) {
        if self.phase == Some(phase) {
            return;
        }
        if self.stages.len() == 32 {
            self.stages.remove(0);
        }
        self.phase = Some(phase);
        self.stages.push(StageLog {
            phase: phase.into(),
            lines: Vec::new(),
            started_at_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .and_then(|d| u64::try_from(d.as_millis()).ok()),
        });
    }
}

impl Progress {
    pub(crate) fn phase(&self, phase: &'static str) {
        self.0.lock().unwrap().enter(phase);
    }

    pub(crate) fn log(&self, message: impl AsRef<str>) {
        let mut line = String::new();
        for ch in message.as_ref().chars() {
            if line.len() + ch.len_utf8() > 512 {
                break;
            }
            line.push(if ch.is_control() { ' ' } else { ch });
        }
        if line.trim().is_empty() {
            return;
        }
        let mut state = self.0.lock().unwrap();
        if state.phase.is_none() {
            state.enter("preparing");
        }
        let lines = &mut state.stages.last_mut().unwrap().lines;
        if lines.len() == 32 {
            lines.remove(0);
        }
        lines.push(line);
        // Prefer retaining a sample from every stage over one noisy stage.
        while state
            .stages
            .iter()
            .flat_map(|s| &s.lines)
            .map(String::len)
            .sum::<usize>()
            > 8192
        {
            let i = (0..state.stages.len())
                .rev()
                .max_by_key(|&i| state.stages[i].lines.len())
                .unwrap();
            state.stages[i].lines.remove(0);
        }
    }
    pub(crate) fn snapshot(&self) -> (&'static str, Option<String>) {
        let (phase, tail, _) = self.diagnostics();
        (phase, tail)
    }

    pub(crate) fn diagnostics(&self) -> (&'static str, Option<String>, Vec<StageLog>) {
        let state = self.0.lock().unwrap();
        let mut logs = Vec::new();
        for (name, bytes) in ["stdout", "stderr"].into_iter().zip(&state.pipes) {
            if !bytes.is_empty() {
                logs.push(format!("[{name}]\n{}", String::from_utf8_lossy(bytes)));
            }
        }
        (
            state.phase.unwrap_or("preparing"),
            (!logs.is_empty()).then(|| logs.join("\n")),
            state.stages.clone(),
        )
    }
}

pub async fn run(input: ValidationInput) -> ValidationEvidence {
    run_observed(input, Progress::default()).await
}

pub(crate) async fn run_observed(input: ValidationInput, progress: Progress) -> ValidationEvidence {
    let started = Instant::now();
    let mut report = ValidationEvidence::default();
    match execute(
        input,
        &mut report,
        STARTUP,
        Duration::from_secs(25),
        &progress,
    )
    .await
    {
        Ok(()) => report.passed = true,
        Err(e) => {
            let msg = e.to_string();
            progress.log(format!("Validation failed: {msg}"));
            for (cap, detail) in &report.failed_checks {
                progress.log(format!("Failed check [{cap}]: {detail}"));
            }
            report.error = Some(msg);
        }
    }
    if report.log_tail.is_none() {
        report.log_tail = progress.snapshot().1;
    }
    report.elapsed_ms = started.elapsed().as_millis() as u64;
    report
}

async fn execute(
    i: ValidationInput,
    r: &mut ValidationEvidence,
    startup: Duration,
    shutdown: Duration,
    progress: &Progress,
) -> Result<()> {
    progress.phase("preparing");
    progress.log("Checking exact release tuple and bridge digest");
    let args = argfile(&i)
        .inspect_err(|_| progress.log("Rejected release tuple or digest before launch"))?;
    progress.log("Resolving selected Java executable and checking private work root");
    let java = fs::canonicalize(&i.java)
        .inspect_err(|e| progress.log(format!("Selected Java unavailable: {:?}", e.kind())))?;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&i.work_root)?;
    let meta = fs::symlink_metadata(&i.work_root)?;
    if !meta.is_dir() || meta.mode() & 0o077 != 0 || meta.uid() != unsafe { libc::geteuid() } {
        return Err("validation work root must be a private owned directory (0700)".into());
    }
    let work_root = fs::canonicalize(&i.work_root)?;
    if work_root.starts_with(fs::canonicalize(&i.libraries)?) {
        return Err("work root overlaps library source".into());
    }
    let work = Arc::new(
        tempfile::Builder::new()
            .prefix("mcs-validation-")
            .tempdir_in(work_root)?,
    );
    let result = execute_in_work(&i, args, java, &work, r, startup, shutdown, progress).await;
    if result.is_err() {
        progress.log("Validation step failed");
    }
    progress.phase("cleaning_up");
    match Arc::try_unwrap(work) {
        Ok(dir) => {
            if result.is_err() && i.retain_on_failure {
                let run_id = dir
                    .path()
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_owned();
                let marker = serde_json::json!({
                    "mc_version": i.mc_version,
                    "loader": i.loader,
                    "loader_version": i.loader_version,
                    "run_id": run_id,
                    "retained_at_ms": crate::operation_id::now_ms(),
                });
                let _ = fs::write(
                    dir.path().join(".mcs-retained.json"),
                    serde_json::to_vec_pretty(&marker).unwrap_or_default(),
                );
                let retained_path = dir.keep();
                progress.log(format!(
                    "Retained failed disposable server directory: {}",
                    retained_path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("work")
                ));
            } else {
                dir.close()
                    .inspect_err(|_| progress.log("Failed to remove disposable server directory"))?;
                progress.log("Removed disposable server directory; prepared seed retained");
            }
        }
        Err(_) => {
            // The timed-out blocking copy still owns the last TempDir reference.
            progress.log("Disposable directory cleanup deferred until library staging exits");
        }
    }
    result
}

async fn execute_in_work(
    i: &ValidationInput,
    args: PathBuf,
    java: PathBuf,
    work: &Arc<tempfile::TempDir>,
    r: &mut ValidationEvidence,
    startup: Duration,
    shutdown: Duration,
    progress: &Progress,
) -> Result<()> {
    progress.phase("staging_libraries");
    progress.log("Verifying candidate bridge SHA-256 and cloning prepared loader libraries into an isolated server");
    let snapshot = {
        let work = work.clone();
        let i = i.clone();
        let args = args.clone();
        tokio::task::spawn_blocking(move || prepare(&i, work.path(), &args))
    };
    let (sha, cloned, copied) = timeout(Duration::from_secs(100), snapshot)
        .await
        .inspect_err(|_| progress.log("Private library staging exceeded the 100s deadline"))?
        .inspect_err(|_| progress.log("Private library staging worker stopped"))?
        .inspect_err(|e| progress.log(format!("Could not prepare isolated server: {e}")))?;
    progress.log(format!("Verified bridge SHA-256 {sha}; reused seed with {cloned} private reflinks, {copied} private file copies"));
    r.sha256 = Some(sha);
    progress.log("Wrote dedicated probe config: loopback ephemeral port, offline whitelisted McsProbe, flat world, view/simulation distance 2, query/RCON disabled");
    let root = work.path();
    // Unix socket paths have a short platform limit. Only the socket, not
    // world generation or library staging, uses the private short temp path.
    let ipc = tempfile::Builder::new()
        .prefix("mcs-probe-ipc-")
        .tempdir_in("/tmp")?;
    let socket = ipc.path().join("bridge.sock");
    let listener = UnixListener::bind(&socket)?;
    let run_id = root.file_name().unwrap().to_string_lossy();
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(2, 4);
    let mut cmd = Command::new(&java);
    cmd.current_dir(root)
        .env_clear()
        .env("HOME", root)
        .env("TMPDIR", root.join("tmp"))
        .env("LANG", "C.UTF-8")
        .env("MCS_BRIDGE_SOCKET", &socket)
        .env("MCS_BRIDGE_RUN_ID", run_id.as_ref())
        .args([
            &format!("-XX:ActiveProcessorCount={cpus}"),
            "-Xms128M",
            "-Xmx768M",
            "-XX:+UseParallelGC",
            "-Djava.net.preferIPv4Stack=true",
            "-Duser.home=.",
            "-Djava.io.tmpdir=tmp",
        ])
        .arg(format!("@{}", args.display()))
        .arg("nogui")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // Also terminate this directly exec'd JVM on abrupt backend death (Linux).
    let parent = unsafe { libc::getpid() };
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) < 0 || libc::getppid() != parent {
                return Err(io::Error::other("validation process owner lost"));
            }
            Ok(())
        });
    }
    progress.phase("launching");
    // Only our explicit arguments, never Debug(Command), environment or argfile contents.
    let argv = cmd
        .as_std()
        .get_args()
        .map(|v| v.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    progress.log(format!("Selected Java runtime: {}", java.display()));
    progress.log(format!("Launch arguments: {argv}"));
    let mut child = cmd
        .spawn()
        .inspect_err(|e| progress.log(format!("JVM spawn failed: {:?}", e.kind())))?;
    r.jvm_started = true;
    progress.phase("waiting_for_bridge");
    progress.log(format!(
        "Owned JVM started; waiting up to {}s for a private IPC connection",
        startup.as_secs()
    ));
    let stdout = tokio::spawn(pipe_tail(
        child.stdout.take().ok_or("missing JVM stdout")?,
        progress.clone(),
        0,
    ));
    let stderr = tokio::spawn(pipe_tail(
        child.stderr.take().ok_or("missing JVM stderr")?,
        progress.clone(),
        1,
    ));
    let pid = child.id().ok_or("missing child PID")?;
    // Child::wait() closes any attached stdin on the first poll. Keep the
    // shutdown pipe alive while racing startup against an early JVM exit.
    let stdin = child.stdin.take();
    let validation = async {
        let stream = tokio::select! {
            accepted = timeout(startup, listener.accept()) => accepted.map_err(|_| {
                progress.log("IPC connection deadline elapsed before bridge handshake");
                "timed out waiting for the owned JVM to connect"
            })??.0,
            status = child.wait() => {
                let status = status?;
                progress.log(format!("JVM exited before handshake: {status}"));
                return Err(format!("JVM exited before handshake: {status}").into());
            },
        };
        if stream.peer_cred()?.pid() != Some(pid as i32) {
            return Err("IPC peer is not the owned JVM".into());
        }
        progress.phase("probing");
        tokio::select! {
            biased;
            status = child.wait() => Err(format!("JVM exited during validation: {}", status?).into()),
            result = protocol::exercise(stream, i, &run_id, r, Some(pid), progress) => result,
        }
    }.await;
    if validation.is_err() {
        progress.log("Owned JVM connection or probe failed before validation completed");
    }
    progress.phase("stopping");
    progress.log("Requesting graceful JVM stop via stdin");
    if let Some(mut stdin) = stdin {
        if let Err(e) = stdin.write_all(b"stop\n").await {
            progress.log(format!(
                "Stop could not be delivered to child stdin: {:?}",
                e.kind()
            ));
        } else {
            let _ = stdin.flush().await;
        }
    }
    let mut killed_on_shutdown_timeout = false;
    let stopped = match timeout(shutdown, child.wait()).await {
        Ok(s) => s?,
        Err(_) => {
            killed_on_shutdown_timeout = true;
            progress.log("JVM stop deadline elapsed; killing and reaping owned child");
            child.kill().await?;
            child.wait().await?
        }
    };
    progress.log(format!("Owned JVM reaped: {stopped}"));
    r.exit_code = stopped.code();
    for mut task in [stdout, stderr] {
        if timeout(Duration::from_millis(500), &mut task)
            .await
            .is_err()
        {
            task.abort();
        }
    }
    r.log_tail = progress.snapshot().1;
    if let Some(log) = log_tail(&root.join("logs/latest.log"), 12288) {
        r.log_tail
            .get_or_insert_with(String::new)
            .push_str(&format!("\n[latest.log]\n{log}"));
    }
    if validation.is_err() || !stopped.success() || !r.failed_checks.is_empty() {
        if let Some(crash) = latest_crash_report_head(&root.join("crash-reports"), 4096) {
            r.log_tail
                .get_or_insert_with(String::new)
                .push_str(&format!("\n[crash-report]\n{crash}"));
        }
    }
    if let Err(reason) = &validation {
        if !r.checks.contains_key("ipc.handshake") {
            r.failed_checks
                .insert("ipc.handshake".into(), reason.to_string());
        }
    }
    validation?;
    if !stopped.success() {
        // Some Forge builds (e.g. 51.0.33 / 59.0.5) finish saving all chunks/dimensions
        // cleanly after `stop` but leave a non-daemon background thread alive until killed.
        let saved_cleanly = killed_on_shutdown_timeout
            && r.failed_checks.is_empty()
            && r.log_tail
                .as_deref()
                .is_some_and(|t| t.contains("All dimensions are saved"));
        if saved_cleanly {
            r.exit_code = Some(0);
            progress.log("Server saved all dimensions cleanly after stop, but a background JVM thread lingered past the shutdown deadline; treated as clean completion");
        } else {
            return Err("validation JVM did not shut down cleanly".into());
        }
    }
    if !r.failed_checks.is_empty() {
        return Err(format!(
            "Failed checks: {}",
            r.failed_checks
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        )
        .into());
    }
    Ok(())
}

// Drain from process start so logging never blocks boot or grows RAM with uptime.
async fn pipe_tail(
    mut stream: impl tokio::io::AsyncRead + Unpin,
    progress: Progress,
    index: usize,
) {
    use tokio::io::AsyncReadExt;
    const PIPE_TAIL_LIMIT: usize = 8192;
    let mut buf = [0; 2048];
    while let Ok(n) = stream.read(&mut buf).await {
        if n == 0 {
            break;
        }
        let mut state = progress.0.lock().unwrap();
        let tail = &mut state.pipes[index];
        tail.extend_from_slice(&buf[..n]);
        if tail.len() > PIPE_TAIL_LIMIT {
            tail.drain(..tail.len() - PIPE_TAIL_LIMIT);
        }
    }
}

fn log_tail(path: &Path, max_bytes: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    use std::os::unix::fs::OpenOptionsExt;
    if !fs::symlink_metadata(path.parent()?).ok()?.is_dir() {
        return None;
    }
    let mut f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !f.metadata().ok()?.is_file() {
        return None;
    }
    let n = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(n.saturating_sub(max_bytes))).ok()?;
    let mut b = Vec::new();
    f.take(max_bytes).read_to_end(&mut b).ok()?;
    Some(String::from_utf8_lossy(&b).into_owned())
}

fn latest_crash_report_head(dir: &Path, max_bytes: u64) -> Option<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    if !fs::symlink_metadata(dir).ok()?.is_dir() {
        return None;
    }
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    for ent in fs::read_dir(dir).ok()?.take(16) {
        let Ok(ent) = ent else { continue };
        let path = ent.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        if newest.as_ref().is_none_or(|(t, _)| modified > *t) {
            newest = Some((modified, path));
        }
    }
    let (_, path) = newest?;
    let f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let mut b = Vec::new();
    f.take(max_bytes).read_to_end(&mut b).ok()?;
    (!b.is_empty()).then(|| String::from_utf8_lossy(&b).into_owned())
}

#[cfg(test)]
mod tests;
