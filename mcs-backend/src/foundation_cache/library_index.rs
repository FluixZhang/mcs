//! Derived index of immutable server foundation objects and their seed references.
//! All entry points are synchronous: provisioning and maintenance call them on
//! blocking workers. Opening/stats never initiate a filesystem scan.
use crate::instance::manager::{open_directory_nofollow, open_relative};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, Metadata},
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt},
    },
    path::{Path, PathBuf},
};

#[path = "library_index_scan.rs"]
mod scan;
const MAX_FILE: u64 = 512 << 20;
const SCHEMA: &str = "BEGIN IMMEDIATE;
 CREATE TABLE IF NOT EXISTS objects(sha256 TEXT PRIMARY KEY,size INTEGER NOT NULL,sha1 TEXT NOT NULL,
 dev INTEGER NOT NULL,ino INTEGER NOT NULL,ctime INTEGER NOT NULL,ns INTEGER NOT NULL,first_seen_at INTEGER NOT NULL,first_hit INTEGER,last_hit INTEGER);
 CREATE INDEX IF NOT EXISTS by_manifest ON objects(sha1,size);
 CREATE INDEX IF NOT EXISTS by_inode ON objects(dev,ino);
 CREATE INDEX IF NOT EXISTS by_size ON objects(size);
 CREATE TABLE IF NOT EXISTS seed_refs(loader TEXT,mc TEXT,build TEXT,path TEXT,sha256 TEXT NOT NULL REFERENCES objects ON DELETE CASCADE,dev INTEGER,ino INTEGER,ctime INTEGER,ns INTEGER,PRIMARY KEY(loader,mc,build,path));
 CREATE INDEX IF NOT EXISTS by_object ON seed_refs(sha256);
 CREATE TABLE IF NOT EXISTS totals(id INTEGER PRIMARY KEY,objects INTEGER,bytes INTEGER,refs INTEGER,indexed_at_ms INTEGER);
 INSERT OR IGNORE INTO totals VALUES(1,0,0,0,NULL);
 CREATE TRIGGER IF NOT EXISTS oi AFTER INSERT ON objects BEGIN UPDATE totals SET objects=objects+1,bytes=bytes+new.size; END;
 CREATE TRIGGER IF NOT EXISTS od AFTER DELETE ON objects BEGIN UPDATE totals SET objects=objects-1,bytes=bytes-old.size; END;
 CREATE TRIGGER IF NOT EXISTS ri AFTER INSERT ON seed_refs BEGIN UPDATE totals SET refs=refs+1; END;
 CREATE TRIGGER IF NOT EXISTS rd AFTER DELETE ON seed_refs BEGIN UPDATE totals SET refs=refs-1; END;
 PRAGMA user_version=1; COMMIT;";

#[derive(Clone, Debug)]
pub(crate) struct LibraryIndex {
    cache_root: PathBuf,
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct CacheStats {
    pub(crate) object_count: u64,
    pub(crate) total_bytes: u64,
    pub(crate) indexed_at_ms: Option<u64>,
    pub(crate) reference_count: u64,
}

fn fdpath(file: &File) -> PathBuf {
    format!("/proc/self/fd/{}", file.as_raw_fd()).into()
}
fn immutable(m: &Metadata) -> bool {
    m.is_file()
        && m.len() <= MAX_FILE
        && m.mode() & 0o7777 == 0o444
        && m.uid() == unsafe { libc::geteuid() }
}
fn trusted(m: &Metadata) -> bool {
    m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o022 == 0
}
fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
fn db(e: rusqlite::Error) -> io::Error {
    io::Error::other(e)
}

impl LibraryIndex {
    pub(crate) fn open(cache_root: &Path) -> io::Result<Self> {
        let root = open_directory_nofollow(cache_root)?;
        if !trusted(&root.metadata()?) {
            return Err(io::Error::other("untrusted foundation cache root"));
        }
        let dir = fdpath(&root).join("library-index");
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => root.sync_all()?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
        let index = Self {
            cache_root: std::path::absolute(cache_root)?,
        };
        let con = index.connect()?;
        match con
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .map_err(db)?
        {
            0 => {
                con.execute_batch("PRAGMA journal_mode=WAL;").map_err(db)?;
                con.execute_batch(SCHEMA).map_err(db)?;
            }
            1 => (),
            _ => return Err(io::Error::other("unsupported library index version")),
        }
        Ok(index)
    }
    fn connect(&self) -> io::Result<Connection> {
        let dir = self.cache_root.join("library-index");
        if !trusted(&open_directory_nofollow(&dir)?.metadata()?) {
            return Err(io::Error::other("untrusted library index"));
        }
        for name in [
            "index.sqlite3",
            "index.sqlite3-wal",
            "index.sqlite3-shm",
            "index.sqlite3-journal",
        ] {
            match fs::symlink_metadata(dir.join(name)) {
                Ok(m) if m.is_file() && trusted(&m) && m.nlink() == 1 => (),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
                _ => return Err(io::Error::other("unsafe library index file")),
            }
        }
        let con = Connection::open_with_flags(
            dir.join("index.sqlite3"),
            OpenFlags::default() | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(db)?;
        con.execute_batch("PRAGMA foreign_keys=ON;").map_err(db)?;
        Ok(con)
    }
    pub(crate) fn stats(&self) -> io::Result<CacheStats> {
        self.connect()?
            .query_row(
                "SELECT objects,bytes,refs,indexed_at_ms FROM totals WHERE id=1",
                [],
                |r| {
                    Ok(CacheStats {
                        object_count: r.get(0)?,
                        total_bytes: r.get(1)?,
                        reference_count: r.get(2)?,
                        indexed_at_ms: r.get(3)?,
                    })
                },
            )
            .map_err(db)
    }
    pub(crate) fn lookup_sha1(&self, sha1: &str, size: u64) -> io::Result<Option<String>> {
        if sha1.len() != 40 || !sha1.bytes().all(|b| b.is_ascii_hexdigit()) || size > MAX_FILE {
            return Ok(None);
        }
        self.connect()?
            .query_row(
                "SELECT sha256 FROM objects WHERE sha1=? AND size=? ORDER BY sha256 LIMIT 1",
                params![sha1.to_ascii_lowercase(), size],
                |r| r.get(0),
            )
            .optional()
            .map_err(db)
    }
    pub(crate) fn hit(&self, key: &str) -> io::Result<()> {
        self.connect()?
            .execute(
                "UPDATE objects SET first_hit=COALESCE(first_hit,unixepoch()),last_hit=unixepoch() WHERE sha256=?",
                [key],
            )
            .map_err(db)?;
        Ok(())
    }
    /// Called under the seed writer lock, after verifying a bad object. Remove
    /// only the CAS name, never modify an inode already linked into a seed.
    pub(crate) fn invalidate(&self, key: &str) -> io::Result<()> {
        if !hex(key, 64) {
            return Err(io::Error::other("invalid CAS address"));
        }
        match self.cache() {
            Ok(cache) => {
                let path = fdpath(&cache).join(key);
                match fs::remove_file(&path) {
                    Ok(()) => cache.sync_all()?,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) if e.kind() == io::ErrorKind::IsADirectory => {
                        // Don't recursively remove unknown contents. Move the
                        // obstructing name aside atomically inside this cache.
                        let q = tempfile::Builder::new()
                            .prefix(".invalid-")
                            .tempdir_in(fdpath(&cache))?;
                        fs::rename(path, q.path().join("object"))?;
                        let _ = q.keep();
                        cache.sync_all()?;
                    }
                    Err(e) => return Err(e),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
        self.connect()?
            .execute("DELETE FROM objects WHERE sha256=?", [key])
            .map_err(db)?;
        Ok(())
    }
    fn cache(&self) -> io::Result<File> {
        let cache = open_directory_nofollow(&self.cache_root.join("library-cache"))?;
        if !trusted(&cache.metadata()?) {
            return Err(io::Error::other("untrusted library cache"));
        }
        Ok(cache)
    }
    pub(crate) fn imported(
        &self,
        cache: &File,
        objects: &[(String, String, bool)],
    ) -> io::Result<()> {
        let mut con = self.connect()?;
        let tx = con.transaction().map_err(db)?;
        for (key, sha1, hit) in objects {
            let m = open_relative(cache, key.as_ref(), libc::O_PATH)?.metadata()?;
            if !immutable(&m) {
                return Err(io::Error::other("invalid published library"));
            }
            upsert(&tx, key, sha1, &m)?;
            if *hit {
                tx.execute("UPDATE objects SET first_hit=COALESCE(first_hit,unixepoch()),last_hit=unixepoch() WHERE sha256=?",[key]).map_err(db)?;
            }
        }
        tx.commit().map_err(db)
    }
}
fn upsert(con: &Connection, key: &str, sha1: &str, m: &Metadata) -> io::Result<()> {
    con.execute("INSERT INTO objects VALUES(?,?,?,?,?,?,?,unixepoch(),NULL,NULL) ON CONFLICT(sha256) DO UPDATE SET
        sha1=excluded.sha1,dev=excluded.dev,ino=excluded.ino,ctime=excluded.ctime,ns=excluded.ns",
        params![key,m.len(),sha1,m.dev() as i64,m.ino() as i64,m.ctime(),m.ctime_nsec()]).map_err(db)?;
    Ok(())
}
fn digests(pinned: &File, size: u64) -> io::Result<(u64, String, String)> {
    let mut src = File::open(fdpath(pinned))?.take(size + 1);
    let (mut a, mut b) = (Sha1::new(), Sha256::new());
    let mut count = 0;
    let mut buf = [0u8; 65536];
    loop {
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        a.update(&buf[..n]);
        b.update(&buf[..n]);
        count += n as u64;
    }
    Ok((
        count,
        format!("{:x}", a.finalize()),
        format!("{:x}", b.finalize()),
    ))
}

#[derive(serde::Serialize)]
struct Entry {
    sha256: String,
    sha1: String,
    size: u64,
    reference_count: u64,
    example_path: Option<String>,
}
/// A display label only, never a path to open. Reject unexpected index data,
/// absolute/traversal paths, controls, and names with ambiguous rendering.
fn safe_label(path: &str) -> bool {
    path.len() <= 512
        && path.split('/').all(|c| {
            !c.is_empty()
                && c != "."
                && c != ".."
                && c.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
        })
}
impl LibraryIndex {
    pub(crate) fn browse(&self, offset: u32, limit: u32) -> io::Result<serde_json::Value> {
        let mut con = self.connect()?;
        let tx = con.transaction().map_err(db)?;
        let stats = tx
            .query_row(
                "SELECT objects,bytes,refs,indexed_at_ms FROM totals WHERE id=1",
                [],
                |r| {
                    Ok(CacheStats {
                        object_count: r.get(0)?,
                        total_bytes: r.get(1)?,
                        reference_count: r.get(2)?,
                        indexed_at_ms: r.get(3)?,
                    })
                },
            )
            .map_err(db)?;
        if stats.indexed_at_ms.is_none() {
            return Err(io::Error::other("foundation inventory not ready"));
        }
        let mut query=tx.prepare("SELECT sha256,sha1,size,(SELECT count(*) FROM seed_refs r WHERE r.sha256=o.sha256), (SELECT CASE WHEN length(path)<=512 THEN path END FROM seed_refs r WHERE r.sha256=o.sha256 LIMIT 1) FROM objects o ORDER BY sha256 LIMIT ? OFFSET ?").map_err(db)?;
        let entries = query
            .query_map(params![limit, offset], |r| {
                Ok(Entry {
                    sha256: r.get(0)?,
                    sha1: r.get(1)?,
                    size: r.get(2)?,
                    reference_count: r.get(3)?,
                    example_path: r.get::<_, Option<String>>(4)?.filter(|s| safe_label(s)),
                })
            })
            .map_err(db)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db)?;
        // The index is disposable; never expose unexpected metadata as a filename or path.
        if entries
            .iter()
            .any(|e| !hex(&e.sha256, 64) || !hex(&e.sha1, 40))
        {
            return Err(io::Error::other("invalid foundation index"));
        }
        let mut v = serde_json::json!(stats);
        v["entries"] = serde_json::json!(entries);
        v["offset"] = offset.into();
        v["limit"] = limit.into();
        Ok(v)
    }
    /// Under the exclusive writer lock, unlink only recognized regular object names.
    /// Never descend into a tree or chmod/truncate an inode shared with a seed.
    pub(crate) fn clear(&self) -> io::Result<(u64, u64)> {
        if self.stats()?.indexed_at_ms.is_none() {
            return Err(io::Error::other("foundation inventory not ready"));
        }
        let cache = self.cache()?;
        let dir = fdpath(&cache);
        let mut files = Vec::new();
        for (i, e) in fs::read_dir(&dir)?.enumerate() {
            if i >= 500_000 {
                return Err(io::Error::other("cache entry budget exceeded"));
            }
            let name = e?.file_name();
            if !name.to_str().is_some_and(|s| hex(s, 64)) {
                continue;
            }
            let m = open_relative(&cache, &name, libc::O_PATH)?.metadata()?;
            if !immutable(&m) {
                return Err(io::Error::other(
                    "unexpected foundation object; inspect before clearing",
                ));
            }
            files.push((name, m.len()));
        }
        let mut con = self.connect()?;
        let tx = con.transaction().map_err(db)?;
        let count = files.len() as u64;
        let mut bytes = 0;
        for (name, size) in files {
            fs::remove_file(dir.join(name))?;
            bytes += size;
        }
        cache.sync_all()?;
        tx.execute("DELETE FROM objects", []).map_err(db)?;
        tx.commit().map_err(db)?;
        Ok((count, bytes))
    }
}

#[cfg(test)]
#[path = "library_index_tests.rs"]
mod tests;
