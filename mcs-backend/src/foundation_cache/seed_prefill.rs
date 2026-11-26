//! Materialize only an explicitly authenticated input into exclusive, pre-JVM
//! staging. The SHA-1 alias is a hint, never an authority. Even on a reflink
//! verify the private bytes against BOTH the CAS address and the manifest.
use super::library_index::LibraryIndex;
use crate::instance::manager::{open_directory_nofollow, open_relative};
use sha1::{Digest, Sha1};
use sha2::Sha256;
use std::{
    fmt,
    fs::{self, File},
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::Path,
};

#[derive(Default, Debug)]
pub(crate) struct Stats {
    pub(crate) hits: usize,
    pub(crate) misses: usize,
    pub(crate) hit_bytes: u64,
    pub(crate) miss_bytes: u64,
    pub(crate) reflinks: usize,
    pub(crate) copies: usize,
}
impl fmt::Display for Stats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "global CAS: {} verified hits ({}; {} private reflinks, {} private copies), {} misses ({} known requested)",
            self.hits,
            super::format_bytes(self.hit_bytes),
            self.reflinks,
            self.copies,
            self.misses,
            super::format_bytes(self.miss_bytes),
        )
    }
}
impl Stats {
    pub(crate) fn merge(&mut self, other: &Self) {
        self.hits += other.hits;
        self.misses += other.misses;
        self.hit_bytes += other.hit_bytes;
        self.miss_bytes += other.miss_bytes;
        self.reflinks += other.reflinks;
        self.copies += other.copies;
    }
    pub(crate) fn miss(&mut self, size: Option<u64>) -> Option<u64> {
        self.misses += 1;
        self.miss_bytes += size.unwrap_or(0);
        None
    }
}
fn digest(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|c| c.is_ascii_hexdigit())
}

/// All components of `dest` are validated by the caller against the current
/// manifest and reside in an exclusive, fresh workspace (no existing trees).
fn materialize(
    index: Option<&LibraryIndex>,
    cache: &Path,
    sha256: &str,
    sha1: Option<&str>,
    size: Option<u64>,
    max: u64,
    dest: &Path,
    stats: &mut Stats,
) -> io::Result<Option<u64>> {
    if !digest(sha256, 64) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid SHA-256 input",
        ));
    }
    let key = sha256.to_ascii_lowercase();
    let invalidate = || {
        if let Some(index) = index {
            let _ = index.invalidate(&key);
        }
    };
    let candidate = || -> io::Result<Option<(File, u64)>> {
        let root = open_directory_nofollow(cache)?;
        let uid = unsafe { libc::geteuid() };
        let dir = root.metadata()?;
        if dir.uid() != uid || dir.mode() & 0o022 != 0 {
            return Ok(None);
        }
        let pin = open_relative(&root, key.as_ref(), libc::O_PATH)?;
        let m = pin.metadata()?;
        if !m.is_file() || m.mode() & 0o7777 != 0o444 || m.uid() != uid {
            invalidate();
            return Ok(None);
        }
        if sha1.is_some() && size != Some(m.len()) {
            invalidate();
            return Ok(None);
        }
        if !(1..=max).contains(&m.len()) {
            return Ok(None);
        }
        Ok(Some((
            File::open(format!("/proc/self/fd/{}", pin.as_raw_fd()))?,
            m.len(),
        )))
    };
    let (src, n) = match candidate() {
        Ok(Some(file)) => file,
        Err(e) if sha1.is_some() && e.kind() == io::ErrorKind::NotFound => {
            invalidate();
            return Ok(stats.miss(size));
        }
        _ => return Ok(stats.miss(size)),
    };
    let parent = dest.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    // FICLONE creates a distinct inode; ownership/permissions and future writes
    // are isolated. Cross-device or unsupported filesystems just use a copy.
    let cloned =
        unsafe { libc::ioctl(tmp.as_file().as_raw_fd(), libc::FICLONE, src.as_raw_fd()) } == 0;
    // For a successful clone hash the destination. For a byte copy hash the
    // exact buffers we wrote, avoiding a second read of the entire library.
    let mut r = if cloned { tmp.reopen()? } else { src }.take(n + 1);
    let mut h = Sha256::new();
    let mut weak = sha1.map(|_| Sha1::new());
    let mut buf = [0u8; 65536];
    let mut total = 0;
    loop {
        let Ok(count) = r.read(&mut buf) else {
            return Ok(stats.miss(size));
        };
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > n {
            return Ok(stats.miss(size));
        }
        if !cloned {
            tmp.write_all(&buf[..count])?;
        }
        h.update(&buf[..count]);
        if let Some(w) = &mut weak {
            w.update(&buf[..count]);
        }
    }
    if total != n {
        return Ok(stats.miss(size));
    }
    if format!("{:x}", h.finalize()) != key
        || weak
            .zip(sha1)
            .is_some_and(|(h, s)| !format!("{:x}", h.finalize()).eq_ignore_ascii_case(s))
    {
        invalidate();
        return Ok(stats.miss(size));
    }
    if size.is_some_and(|expected| expected != n) {
        return Ok(stats.miss(size));
    }
    tmp.persist_noclobber(dest)?;
    if let Some(index) = index {
        let _ = index.hit(&key);
    }
    stats.hits += 1;
    stats.hit_bytes += n;
    if cloned {
        stats.reflinks += 1
    } else {
        stats.copies += 1
    }
    Ok(Some(n))
}
pub(crate) fn index(cache: &Path) -> Option<LibraryIndex> {
    if cache.file_name()? != "library-cache" {
        return None;
    }
    cache.parent().and_then(|lab| LibraryIndex::open(lab).ok())
}
pub(crate) fn by_sha1(
    index: Option<&LibraryIndex>,
    cache: &Path,
    sha1: &str,
    size: u64,
    dest: &Path,
    stats: &mut Stats,
) -> io::Result<Option<u64>> {
    let Some(key) = index
        .and_then(|idx| idx.lookup_sha1(sha1, size).ok().flatten())
        .filter(|key| digest(key, 64))
    else {
        return Ok(stats.miss(Some(size)));
    };
    by_alias(index, cache, &key, sha1, size, dest, stats)
}
pub(crate) fn by_alias(
    index: Option<&LibraryIndex>,
    cache: &Path,
    key: &str,
    sha1: &str,
    size: u64,
    dest: &Path,
    stats: &mut Stats,
) -> io::Result<Option<u64>> {
    if !digest(key, 64) {
        return Ok(stats.miss(Some(size)));
    }
    materialize(index, cache, key, Some(sha1), Some(size), size, dest, stats)
}
pub(crate) fn by_sha256(
    cache: &Path,
    sha256: &str,
    size: Option<u64>,
    max: u64,
    dest: &Path,
    stats: &mut Stats,
) -> io::Result<Option<u64>> {
    let index = index(cache);
    materialize(index.as_ref(), cache, sha256, None, size, max, dest, stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn index_hint_never_overrides_either_expected_digest() {
        let lab = tempfile::tempdir().unwrap();
        let cache = lab.path().join("library-cache");
        fs::create_dir(&cache).unwrap();
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o700)).unwrap();
        let a = b"abc";
        let key = format!("{:x}", Sha256::digest(a));
        let alias = format!("{:x}", Sha1::digest(a));
        let dest = lab.path().join("out.jar");
        let mut stats = Stats::default();
        for (addr, sha1) in [
            ("0".repeat(64), alias.clone()),
            (key.clone(), "0".repeat(40)),
        ] {
            let object = cache.join(&addr);
            fs::write(&object, a).unwrap();
            fs::set_permissions(&object, fs::Permissions::from_mode(0o444)).unwrap();
            assert_eq!(
                by_alias(None, &cache, &addr, &sha1, 3, &dest, &mut stats).unwrap(),
                None
            );
            assert!(!dest.exists());
        }
        assert_eq!((stats.misses, stats.miss_bytes, stats.hits), (2, 6, 0));
        fs::write(&dest, b"existing").unwrap();
        assert!(by_alias(None, &cache, &key, &alias, 3, &dest, &mut stats).is_err());
        assert_eq!(fs::read(dest).unwrap(), b"existing");
    }
}
