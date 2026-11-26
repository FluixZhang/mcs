//! Disk sharing for *immutable seed inputs*, not runnable servers. After the
//! installer exits, import only its libraries tree. Never give the installer or
//! a running JVM a cache/seed inode for writing (including via chmod).
use crate::instance::manager::{open_directory_nofollow, open_relative};
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Component, Path, PathBuf},
};

// Match the run snapshot's tree budget. Metadata size checks alone are not a
// byte bound: also enforce it while reading.
const MAX_BYTES: u64 = 2 << 30;
const MAX_FILE: u64 = 512 << 20;
const MAX_ENTRIES: usize = 40_000;
const MAX_DEPTH: usize = 32;

fn invalid(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}
fn fdpath(f: &File) -> PathBuf {
    format!("/proc/self/fd/{}", f.as_raw_fd()).into()
}

/// Blocking. Both output parents must exist, be trusted and stable. `cache` is
/// dedicated to this service; `destination` must not exist. Use the same
/// filesystem for cache and destination. Publishes complete trees without
/// replacing any prior layout. A failure may leave valid, reusable objects,
/// never a partially published layout. The caller publishes the containing seed.
pub(crate) fn materialize_libraries(
    source: &Path,
    cache: &Path,
    destination: &Path,
) -> io::Result<ImportStats> {
    let absolute = |p: &Path| {
        if p.as_os_str().is_empty() || p.components().any(|c| c == Component::ParentDir) {
            return Err(invalid("unsafe library cache path"));
        }
        std::path::absolute(p)
    };
    let paths = [absolute(source)?, absolute(cache)?, absolute(destination)?];
    for (i, a) in paths.iter().enumerate() {
        if paths[i + 1..]
            .iter()
            .any(|b| a.starts_with(b) || b.starts_with(a))
        {
            return Err(invalid("overlapping library cache paths"));
        }
    }
    let [source, cache, destination] = paths;
    let source = open_directory_nofollow(&source)?;
    let dest_dir = open_directory_nofollow(
        destination
            .parent()
            .ok_or(invalid("missing layout parent"))?,
    )?;
    let dest_name = destination
        .file_name()
        .ok_or(invalid("missing layout name"))?;
    let dst = fdpath(&dest_dir).join(dest_name);
    match fs::symlink_metadata(&dst) {
        Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    let parent = open_directory_nofollow(cache.parent().ok_or(invalid("missing cache parent"))?)?;
    let name = cache.file_name().ok_or(invalid("missing cache name"))?;
    match fs::DirBuilder::new()
        .mode(0o700)
        .create(fdpath(&parent).join(name))
    {
        Ok(_) => parent.sync_all()?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    let lab = (name == "library-cache").then(|| cache.parent().unwrap().to_owned());
    let cache = open_relative(&parent, name, libc::O_DIRECTORY)?;
    let meta = cache.metadata()?;
    if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
        return Err(invalid(
            "library cache must be service owned and not writable by others",
        ));
    }
    if meta.dev() != dest_dir.metadata()?.dev() {
        return Err(invalid(
            "cache and immutable layouts must share a filesystem",
        ));
    }
    let stage = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .prefix(".library-layout-")
        .tempdir_in(fdpath(&dest_dir))?;
    let mut budget = Budget {
        bytes: MAX_BYTES,
        entries: MAX_ENTRIES,
        stats: ImportStats::default(),
    };
    walk(&source, &cache, stage.path(), 0, &mut budget)?;
    cache.sync_all()?;
    let from = CString::new(stage.path().file_name().unwrap().as_bytes())?;
    let to = CString::new(dest_name.as_bytes())?;
    // Both names are single components under the same pinned directory. Even
    // another concurrently published *empty directory* must not be replaced.
    if unsafe {
        libc::renameat2(
            dest_dir.as_raw_fd(),
            from.as_ptr(),
            dest_dir.as_raw_fd(),
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    let _ = stage.keep();
    dest_dir.sync_all()?;
    if let Some(lab) = lab {
        // The index is derived, not part of the seed's trust chain. If its
        // transaction fails, keep the valid layout and let backfill recover.
        if let Err(e) = super::library_index::LibraryIndex::open(&lab)
            .and_then(|idx| idx.imported(&cache, &budget.stats.objects))
        {
            tracing::warn!(error=%e,"library index update deferred");
        }
    }
    budget.stats.objects = Vec::new();
    Ok(budget.stats)
}

#[derive(Default, Debug)]
pub(crate) struct ImportStats {
    objects: Vec<(String, String, bool)>, // (CAS address, manifest SHA-1, verified hit)
    pub(crate) bytes: u64,
    pub(crate) created: usize,
    pub(crate) created_bytes: u64,
    pub(crate) hits: usize,
    pub(crate) hit_bytes: u64,
}

struct Budget {
    stats: ImportStats,
    bytes: u64,
    entries: usize,
}

fn walk(src: &File, cache: &File, dst: &Path, depth: usize, budget: &mut Budget) -> io::Result<()> {
    if depth > MAX_DEPTH {
        return Err(invalid("library directory depth exceeded"));
    }
    for entry in fs::read_dir(fdpath(src))? {
        let name = entry?.file_name();
        budget.entries = budget
            .entries
            .checked_sub(1)
            .ok_or(invalid("library entry limit exceeded"))?;
        // Pin without opening a device, following symlinks, or blocking on a
        // FIFO. Reopen only the pinned, typed inode, never its source pathname.
        let pinned = open_relative(src, &name, libc::O_PATH)?;
        let meta = pinned.metadata()?;
        let target = dst.join(name);
        if meta.is_dir() {
            fs::DirBuilder::new().mode(0o700).create(&target)?;
            walk(&pinned, cache, &target, depth + 1, budget)?;
        } else if meta.is_file() && meta.nlink() == 1 {
            let len = meta.len();
            if len > MAX_FILE {
                return Err(invalid("oversize library file"));
            }
            budget.bytes = budget
                .bytes
                .checked_sub(len)
                .ok_or(invalid("library byte limit exceeded"))?;
            let (created, key, sha1) =
                import_file(File::open(fdpath(&pinned))?, len, cache, &target, None)?;
            budget.stats.objects.push((key, sha1, !created));
            if created {
                budget.stats.created += 1;
                budget.stats.created_bytes += len;
            } else {
                budget.stats.hits += 1;
                budget.stats.hit_bytes += len;
            }
            budget.stats.bytes += len;
        } else {
            return Err(invalid(
                "expected regular single-link library file or directory",
            ));
        }
    }
    File::open(dst)?.sync_all()
}

fn verify_existing_object(dst: &Path, len: u64, expected_sha256: &str) -> io::Result<()> {
    let pinned = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
        .open(dst)?;
    let m = pinned.metadata()?;
    if !m.is_file()
        || m.len() != len
        || m.mode() & 0o7777 != 0o444
        || m.uid() != unsafe { libc::geteuid() }
    {
        return Err(invalid("invalid immutable library object"));
    }
    let mut existing = File::open(fdpath(&pinned))?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 64 * 1024];
    let mut left = len;
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        existing.read_exact(&mut buf[..n])?;
        hash.update(&buf[..n]);
        left -= n as u64;
    }
    if existing.read(&mut buf[..1])? != 0 || format!("{:x}", hash.finalize()) != expected_sha256 {
        return Err(invalid("library cache collision or corruption"));
    }
    Ok(())
}

pub(super) fn import_file(
    mut src: File,
    len: u64,
    cache: &File,
    dst: &Path,
    expected: Option<(&str, &str)>,
) -> io::Result<(bool, String, String)> {
    use io::Seek;
    // Hash `src` first so cache hits avoid creating, writing, and fsyncing a temp file.
    // Keep small files (<= 4 MiB) buffered in memory so a cache miss doesn't re-read `src`.
    let mut hash = Sha256::new();
    let mut manifest = sha1::Sha1::new();
    let mut buf = vec![0; 64 * 1024];
    let keep_in_mem = len <= (4 << 20);
    let mut mem = if keep_in_mem {
        Vec::with_capacity(len as usize)
    } else {
        Vec::new()
    };
    let mut left = len;
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        src.read_exact(&mut buf[..n])?;
        hash.update(&buf[..n]);
        manifest.update(&buf[..n]);
        if keep_in_mem {
            mem.extend_from_slice(&buf[..n]);
        }
        left -= n as u64;
    }
    if src.read(&mut buf[..1])? != 0 {
        return Err(invalid("library changed during import"));
    }
    let key = format!("{:x}", hash.finalize());
    let weak = format!("{:x}", manifest.finalize());
    if let Some((alg, digest)) = expected {
        if !match alg {
            "sha1" => weak.eq_ignore_ascii_case(digest),
            "sha256" => key.eq_ignore_ascii_case(digest),
            _ => false,
        } {
            return Err(invalid("foundation input digest mismatch"));
        }
    }
    let object = fdpath(cache).join(&key);
    // Fast path: if the immutable CAS object already exists, hard-link it directly
    // and verify the linked inode's permissions and SHA-256 without any temp write/fsync.
    match fs::symlink_metadata(&object) {
        Ok(m) => {
            if !m.is_file()
                || m.len() != len
                || m.mode() & 0o7777 != 0o444
                || m.uid() != unsafe { libc::geteuid() }
            {
                return Err(invalid("invalid immutable library object"));
            }
            fs::hard_link(&object, dst)?;
            verify_existing_object(dst, len, &key)?;
            return Ok((false, key, weak));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }

    // Cache miss: write a fresh private temp file inside `cache`, make it read-only,
    // fsync, close the writable descriptor, and publish via atomic hard_link.
    let mut tmp = tempfile::NamedTempFile::new_in(fdpath(cache))?;
    if keep_in_mem {
        tmp.write_all(&mem)?;
    } else {
        src.seek(io::SeekFrom::Start(0))?;
        let mut rehash = Sha256::new();
        let mut left = len;
        while left > 0 {
            let n = left.min(buf.len() as u64) as usize;
            src.read_exact(&mut buf[..n])?;
            tmp.write_all(&buf[..n])?;
            rehash.update(&buf[..n]);
            left -= n as u64;
        }
        if src.read(&mut buf[..1])? != 0 || format!("{:x}", rehash.finalize()) != key {
            return Err(invalid("library changed during import"));
        }
    }
    tmp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o444))?;
    tmp.as_file().sync_all()?;
    let tmp = tmp.into_temp_path();
    let created = match fs::hard_link(&tmp, &object) {
        Ok(()) => fs::hard_link(&tmp, dst).map(|()| true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            fs::hard_link(&object, dst)?;
            verify_existing_object(dst, len, &key)?;
            Ok(false)
        }
        Err(e) => Err(e),
    }?;
    Ok((created, key, weak))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::{fs::symlink, net::UnixListener},
        sync::{Arc, Barrier},
        thread,
    };

    struct Fixture {
        _root: tempfile::TempDir,
        source: PathBuf,
        cache: PathBuf,
        dest: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let source = root.path().join("installer/libraries");
            fs::create_dir_all(&source).unwrap();
            let cache = root.path().join("objects");
            let dest = root.path().join("seed/libraries");
            fs::create_dir(dest.parent().unwrap()).unwrap();
            Self {
                _root: root,
                source,
                cache,
                dest,
            }
        }
        fn run(&self) -> io::Result<ImportStats> {
            materialize_libraries(&self.source, &self.cache, &self.dest)
        }
        fn write(&self, name: &str, bytes: &[u8]) {
            let path = self.source.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
    }
    fn ino(p: PathBuf) -> u64 {
        fs::metadata(p).unwrap().ino()
    }

    #[test]
    fn shares_only_identical_bytes_and_preserves_exact_relative_layout() {
        let f = Fixture::new();
        let a = "net/example/v1/component.jar";
        let args = "net/neoforged/build/unix_args.txt";
        f.write(a, b"jar");
        f.write(args, b"v1");
        fs::create_dir(f.source.join("empty")).unwrap();
        fs::write(f.source.parent().unwrap().join("installer-only"), b"other").unwrap();
        f.run().unwrap();
        let b = "vendor/different-name.jar";
        f.write(b, b"jar");
        f.write(a, b"replacement");
        f.write(args, b"v2");
        let next = f.dest.with_file_name("next-libraries");
        let stats = materialize_libraries(&f.source, &f.cache, &next).unwrap();
        assert_eq!((stats.created, stats.hits, stats.bytes), (2, 1, 16));
        assert_eq!(ino(f.dest.join(a)), ino(next.join(b)));
        assert_ne!(ino(f.dest.join(a)), ino(next.join(a)));
        assert_ne!(ino(f.source.join(b)), ino(next.join(b)));
        assert_eq!(fs::read(f.dest.join(args)).unwrap(), b"v1");
        assert_eq!(fs::read(next.join(args)).unwrap(), b"v2");
        assert!(!f.dest.join(b).exists());
        assert!(!next.join("installer-only").exists());
        assert!(next.join("empty").is_dir());
        assert_eq!(fs::read_dir(&f.cache).unwrap().count(), 4);
        for o in fs::read_dir(&f.cache).unwrap() {
            let o = o.unwrap();
            let bytes = fs::read(o.path()).unwrap();
            assert_eq!(
                o.file_name().into_string().unwrap(),
                format!("{:x}", Sha256::digest(bytes))
            );
            assert_eq!(o.metadata().unwrap().mode() & 0o777, 0o444);
        }
    }

    #[test]
    fn does_not_repair_or_publish_from_corrupt_cache_hits() {
        for kind in [
            "wrong-bytes",
            "writable",
            "symlink",
            "directory",
            "truncated",
        ] {
            let f = Fixture::new();
            f.write("test", b"expected");
            fs::create_dir(&f.cache).unwrap();
            let object = f.cache.join(format!("{:x}", Sha256::digest(b"expected")));
            match kind {
                "symlink" => symlink(f.source.join("test"), &object).unwrap(),
                "directory" => fs::create_dir(&object).unwrap(),
                _ => {
                    let bytes: &[u8] = match kind {
                        "truncated" => b"e",
                        "wrong-bytes" => b"xxxxxxxx",
                        _ => b"expected",
                    };
                    fs::write(&object, bytes).unwrap();
                    if kind != "writable" {
                        fs::set_permissions(&object, fs::Permissions::from_mode(0o444)).unwrap();
                    }
                }
            }
            assert!(f.run().is_err(), "{kind}");
            assert!(!f.dest.exists());
            assert_eq!(fs::read_dir(f.dest.parent().unwrap()).unwrap().count(), 0);
            assert_eq!(fs::read_dir(&f.cache).unwrap().count(), 1);
            if kind == "wrong-bytes" {
                assert_eq!(fs::read(&object).unwrap(), b"xxxxxxxx");
            }
        }
    }

    #[test]
    fn rejects_links_special_files_overlaps_and_existing_layouts() {
        let f = Fixture::new();
        f.write("real", b"r");
        let bad = f.source.join("bad");
        for target in [&f.source, &f.source.join("real")] {
            symlink(target, &bad).unwrap();
            assert!(f.run().is_err());
            fs::remove_file(&bad).unwrap();
        }
        fs::hard_link(f.source.join("real"), &bad).unwrap();
        assert!(f.run().is_err());
        fs::remove_file(&bad).unwrap();
        let _socket = UnixListener::bind(&bad).unwrap();
        assert!(f.run().is_err());
        fs::remove_file(&bad).unwrap();
        let alias = f.cache.with_file_name("alias");
        symlink(f.source.parent().unwrap(), &alias).unwrap();
        assert!(materialize_libraries(&alias.join("libraries"), &f.cache, &f.dest).is_err());
        assert!(materialize_libraries(&f.source, &alias.join("cache"), &f.dest).is_err());
        assert!(materialize_libraries(&f.source, &f.cache, &alias.join("new")).is_err());
        assert!(materialize_libraries(&f.source, &f.source.join("cache"), &f.dest).is_err());
        assert!(materialize_libraries(&f.source, &f.cache, &f.cache.join("new")).is_err());
        assert!(materialize_libraries(&f.source, &f.cache, &f.source.join("../new")).is_err());
        assert!(!f.dest.exists());
        fs::create_dir(&f.dest).unwrap();
        assert_eq!(f.run().unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_dir(&f.dest).unwrap().count(), 0);
    }

    #[test]
    fn bounded_file_size_aggregate_entries_and_depth() {
        let f = Fixture::new();
        let path = f.source.join("huge");
        File::create(&path).unwrap().set_len(MAX_FILE + 1).unwrap();
        assert!(f.run().is_err());
        assert!(!f.dest.exists());
        fs::remove_file(path).unwrap();
        f.write("one", b"11");
        f.write("two", b"22");
        for (entries, bytes) in [(1, MAX_BYTES), (MAX_ENTRIES, 3)] {
            let dst = tempfile::tempdir().unwrap();
            assert!(walk(
                &File::open(&f.source).unwrap(),
                &File::open(&f.cache).unwrap(),
                dst.path(),
                0,
                &mut Budget {
                    bytes,
                    entries,
                    stats: ImportStats::default()
                }
            )
            .is_err());
        }
        let deepest = (0..=MAX_DEPTH).fold(f.source.clone(), |p, _| p.join("d"));
        fs::create_dir_all(deepest).unwrap();
        assert!(f.run().is_err());
        assert!(!f.dest.exists());
    }

    #[test]
    fn concurrent_publishers_share_objects_but_never_replace_the_winner() {
        let f = Fixture::new();
        f.write("shared.jar", &vec![42; 200_000]);
        let barrier = Arc::new(Barrier::new(8));
        let results = thread::scope(|s| {
            let workers: Vec<_> = (0..8)
                .map(|i| {
                    let dest = if i % 2 == 0 {
                        f.dest.clone()
                    } else {
                        f.dest.with_file_name(format!("v{i}"))
                    };
                    let (source, cache, b) = (&f.source, &f.cache, barrier.clone());
                    s.spawn(move || {
                        b.wait();
                        materialize_libraries(source, cache, &dest).map(|_| dest)
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|w| w.join().unwrap())
                .collect::<Vec<_>>()
        });
        let mut successes = 0;
        for r in results {
            match r {
                Ok(d) => {
                    successes += 1;
                    assert_eq!(ino(d.join("shared.jar")), ino(f.dest.join("shared.jar")));
                }
                Err(e) => assert_eq!(e.kind(), io::ErrorKind::AlreadyExists),
            }
        }
        assert_eq!(successes, 5);
        assert_eq!(fs::read_dir(f.cache).unwrap().count(), 1);
    }
}
