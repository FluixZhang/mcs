//! Backfill from disk under the seed writer lock. Hash from pinned, typed fds;
//! never follow a name into an installer workspace. Crash recovery replays this
//! scan. Per-object commits let large caches resume without hashing good bytes
//! twice (unchanged inode/ctime/size). Reference replacement is atomic per seed.
use super::*;
use std::collections::HashSet;

const MAX_ENTRIES: usize = 500_000;
const MAX_HASH_BYTES: u64 = 32 << 30;
fn charge(left: &mut usize) -> io::Result<()> {
    *left = left
        .checked_sub(1)
        .ok_or(io::Error::other("library index entry budget exceeded"))?;
    Ok(())
}
fn owned_directory(parent: &File, component: &str) -> io::Result<File> {
    let dir = open_relative(parent, component.as_ref(), libc::O_DIRECTORY)?;
    if dir.metadata()?.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::other("untrusted seed directory owner"));
    }
    Ok(dir)
}
fn directories(
    parent: &File,
    budget: &mut usize,
    valid: impl Fn(&str) -> bool,
) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(fdpath(parent))? {
        charge(budget)?;
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if valid(&name) && entry.file_type()?.is_dir() {
            names.push(name)
        }
    }
    Ok(names)
}
fn valid_target(loader: &str, mc: &str, build: &str) -> bool {
    matches!(loader, "forge" | "neoforge" | "fabric")
        && crate::bridge::manual_validation::valid_mc(mc)
        && build.len() <= 100
        && crate::bridge::manual_validation::valid_build(build)
}
impl LibraryIndex {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn reconcile(&self, seed_lab: &Path) -> io::Result<()> {
        let default_instances = seed_lab.parent().map(|p| p.join("instances"));
        self.reconcile_with_instances(seed_lab, default_instances.as_deref())
    }
    pub(crate) fn reconcile_with_instances(
        &self,
        seed_lab: &Path,
        instances_root: Option<&Path>,
    ) -> io::Result<()> {
        let mut con = self.connect()?;
        let mut entries = MAX_ENTRIES;
        let mut bytes = MAX_HASH_BYTES;
        let mut seen = HashSet::new();
        match self.cache() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
            Ok(cache) => {
                for entry in fs::read_dir(fdpath(&cache))? {
                    charge(&mut entries)?;
                    let name = entry?.file_name();
                    let Some(key) = name.to_str().filter(|s| hex(s, 64)) else {
                        continue;
                    };
                    let pinned = open_relative(&cache, &name, libc::O_PATH)?;
                    let m = pinned.metadata()?;
                    if !immutable(&m) {
                        self.invalidate(key)?;
                        continue;
                    }
                    let current:bool=con.query_row("SELECT EXISTS(SELECT 1 FROM objects WHERE sha256=? AND dev=? AND ino=? AND size=? AND ctime=? AND ns=?)",params![key,m.dev() as i64,m.ino() as i64,m.len(),m.ctime(),m.ctime_nsec()],|r|r.get(0)).map_err(db)?;
                    if !current {
                        bytes = bytes.checked_sub(m.len() + 1).ok_or(io::Error::other(
                            "library backfill hash budget reached; retry to resume",
                        ))?;
                        let (n, h1, h256) = digests(&pinned, m.len())?;
                        if n != m.len() || h256 != key {
                            self.invalidate(key)?;
                            continue;
                        }
                        upsert(&con, key, &h1, &m)?;
                    }
                    seen.insert(key.to_owned());
                }
            }
        }
        let stored = con
            .prepare("SELECT sha256 FROM objects LIMIT 500001")
            .map_err(db)?
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(db)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db)?;
        if stored.len() > MAX_ENTRIES {
            return Err(io::Error::other("too many indexed objects"));
        }
        let tx = con.transaction().map_err(db)?;
        for key in stored {
            if !seen.contains(&key) {
                tx.execute("DELETE FROM objects WHERE sha256=?", [key])
                    .map_err(db)?;
            }
        }
        tx.commit().map_err(db)?;

        let mut seeds = HashSet::new();
        match owned_directory(&open_directory_nofollow(seed_lab)?, "seeds") {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
            Ok(rootdir) => {
                for loader in directories(&rootdir, &mut entries, |s| {
                    matches!(s, "forge" | "neoforge" | "fabric")
                })? {
                    let l = owned_directory(&rootdir, &loader)?;
                    for mc in directories(&l, &mut entries, |s| {
                        crate::bridge::manual_validation::valid_mc(s)
                    })? {
                        let line = owned_directory(&l, &mc)?;
                        for build in
                            directories(&line, &mut entries, |s| valid_target(&loader, &mc, s))?
                        {
                            match owned_directory(&line, &build)
                                .and_then(|seed| owned_directory(&seed, "libraries"))
                            {
                                Ok(dir) => self.replace_refs(
                                    &mut con,
                                    &loader,
                                    &mc,
                                    &build,
                                    &dir,
                                    &mut entries,
                                    &mut bytes,
                                )?,
                                Err(e)
                                    if matches!(
                                        e.kind(),
                                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                                    ) =>
                                {
                                    continue
                                }
                                Err(e) => return Err(e),
                            }
                            seeds.insert((loader.clone(), mc.clone(), build));
                        }
                    }
                }
            }
        }
        let old = con
            .prepare("SELECT DISTINCT loader,mc,build FROM seed_refs LIMIT 500001")
            .map_err(db)?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(db)?
            .collect::<rusqlite::Result<Vec<(String, String, String)>>>()
            .map_err(db)?;
        if old.len() > MAX_ENTRIES {
            return Err(io::Error::other("too many indexed seeds"));
        }
        let tx = con.transaction().map_err(db)?;
        for target in old {
            if !seeds.contains(&target) {
                tx.execute(
                    "DELETE FROM seed_refs WHERE loader=? AND mc=? AND build=?",
                    params![target.0, target.1, target.2],
                )
                .map_err(db)?;
            }
        }
        tx.commit().map_err(db)?;

        if let Some(instances_dir) = instances_root {
            self.reconcile_instances_conn(&mut con, instances_dir, &mut entries, &mut bytes)?;
        }

        let tx = con.transaction().map_err(db)?;
        tx.execute(
            "UPDATE totals SET indexed_at_ms=?",
            [crate::operation_id::now_ms()],
        )
        .map_err(db)?;
        tx.commit().map_err(db)
    }
    pub(crate) fn record_instance(
        &self,
        instance_id: &str,
        instance_dir: &Path,
        mc_version: Option<&str>,
    ) -> io::Result<()> {
        if instance_id.is_empty() || instance_id.len() > 256 || !safe_label(instance_id) {
            return Err(io::Error::other("unexpected instance id"));
        }
        let dir = open_directory_nofollow(instance_dir)?;
        if dir.metadata()?.uid() != unsafe { libc::geteuid() } {
            return Err(io::Error::other("untrusted instance directory owner"));
        }
        let mut con = self.connect()?;
        let mut entries = 40_000;
        let mut bytes = 2 << 30;
        self.replace_instance_refs(
            &mut con,
            instance_id,
            &dir,
            mc_version,
            &mut entries,
            &mut bytes,
        )
    }
    fn reconcile_instances_conn(
        &self,
        con: &mut Connection,
        instances_root: &Path,
        entries: &mut usize,
        bytes: &mut u64,
    ) -> io::Result<()> {
        let mut active = HashSet::new();
        match open_directory_nofollow(instances_root) {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) => {}
            Err(e) => return Err(e),
            Ok(rootdir) => {
                if rootdir.metadata()?.uid() == unsafe { libc::geteuid() } {
                    for id in directories(&rootdir, entries, |s| {
                        !s.starts_with('.') && s.len() <= 256 && safe_label(s)
                    })? {
                        match owned_directory(&rootdir, &id) {
                            Ok(dir) => {
                                self.replace_instance_refs(con, &id, &dir, None, entries, bytes)?;
                                active.insert(id);
                            }
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                                ) =>
                            {
                                continue;
                            }
                            Err(e) => return Err(e),
                        }
                    }
                }
            }
        }
        let old = con
            .prepare("SELECT DISTINCT instance_id FROM instance_refs LIMIT 500001")
            .map_err(db)?
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(db)?
            .collect::<rusqlite::Result<Vec<String>>>()
            .map_err(db)?;
        if old.len() > MAX_ENTRIES {
            return Err(io::Error::other("too many indexed instances"));
        }
        let tx = con.transaction().map_err(db)?;
        for id in old {
            if !active.contains(&id) {
                tx.execute("DELETE FROM instance_refs WHERE instance_id=?", [id])
                    .map_err(db)?;
            }
        }
        tx.commit().map_err(db)
    }
    fn replace_instance_refs(
        &self,
        con: &mut Connection,
        instance_id: &str,
        dir: &File,
        mc_version: Option<&str>,
        entries: &mut usize,
        bytes: &mut u64,
    ) -> io::Result<()> {
        let tx = con.transaction().map_err(db)?;
        tx.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS next_instance_refs(path TEXT PRIMARY KEY,sha256 TEXT,dev INTEGER,ino INTEGER,ctime INTEGER,ns INTEGER); DELETE FROM next_instance_refs;",
        )
        .map_err(db)?;

        let mut match_file = |path: &str, pinned: &File, m: &Metadata, label_hint: Option<&str>| -> io::Result<()> {
            let (dev, ino) = (m.dev() as i64, m.ino() as i64);
            let known = tx
                .query_row(
                    "SELECT sha256 FROM instance_refs WHERE instance_id=? AND path=? AND dev=? AND ino=? AND ctime=? AND ns=?",
                    params![instance_id, path, dev, ino, m.ctime(), m.ctime_nsec()],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(db)?;
            let key = if known.is_some() {
                known
            } else if tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM objects WHERE size=?)",
                    [m.len()],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(db)?
            {
                *bytes = bytes
                    .checked_sub(m.len() + 1)
                    .ok_or(io::Error::other("instance ref hash budget exceeded"))?;
                let (n, _, key) = digests(pinned, m.len())?;
                if n == m.len() { Some(key) } else { None }
            } else {
                None
            };
            if let Some(key) = key {
                let inserted = tx
                    .execute(
                        "INSERT OR IGNORE INTO next_instance_refs SELECT ?,sha256,?,?,?,? FROM objects WHERE sha256=? AND size=?",
                        params![path, dev, ino, m.ctime(), m.ctime_nsec(), key, m.len()],
                    )
                    .map_err(db)?;
                if inserted > 0 {
                    if let Some(lbl) = label_hint {
                        set_label_if_better(&tx, &key, lbl)?;
                    }
                }
            }
            Ok(())
        };

        // 1. Check top-level `server.jar` (vanilla base jar used by bare/fabric/pack instances)
        if let Ok(pinned) = open_relative(dir, "server.jar".as_ref(), libc::O_PATH) {
            if let Ok(m) = pinned.metadata() {
                if m.uid() == unsafe { libc::geteuid() } && m.is_file() && m.len() <= MAX_FILE {
                    charge(entries)?;
                    let label = mc_version
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(|v| format!("vanilla/{v}/server.jar"))
                        .filter(|l| safe_label(l))
                        .unwrap_or_else(|| "vanilla/server.jar".to_string());
                    match_file("server.jar", &pinned, &m, Some(&label))?;
                }
            }
        }

        // 2. Check `libraries/` tree if present
        if let Ok(libs) = owned_directory(dir, "libraries") {
            visit(&libs, Path::new("libraries"), 0, entries, &mut |rel, pinned, m| {
                let Some(path) = rel.to_str() else {
                    return Ok(());
                };
                let lib_label = path.strip_prefix("libraries/").unwrap_or(path);
                let hint = safe_label(lib_label).then_some(lib_label);
                match_file(path, pinned, m, hint)
            })?;
        }

        tx.execute(
            "DELETE FROM instance_refs WHERE instance_id=?",
            params![instance_id],
        )
        .map_err(db)?;
        tx.execute(
            "INSERT INTO instance_refs SELECT ?,next_instance_refs.* FROM next_instance_refs",
            params![instance_id],
        )
        .map_err(db)?;
        tx.commit().map_err(db)
    }
    pub(crate) fn record_seed(
        &self,
        seed_lab: &Path,
        loader: &str,
        mc: &str,
        build: &str,
        libraries: &Path,
    ) -> io::Result<()> {
        if !valid_target(loader, mc, build)
            || std::path::absolute(libraries)?
                != seed_lab
                    .join("seeds")
                    .join(loader)
                    .join(mc)
                    .join(build)
                    .join("libraries")
        {
            return Err(io::Error::other("unexpected seed libraries path"));
        }
        let mut dir = open_directory_nofollow(seed_lab)?;
        for component in ["seeds", loader, mc, build, "libraries"] {
            dir = owned_directory(&dir, component)?;
        }
        self.replace_refs(
            &mut self.connect()?,
            loader,
            mc,
            build,
            &dir,
            &mut 40_000,
            &mut (2 << 30),
        )
    }
    fn replace_refs(
        &self,
        con: &mut Connection,
        loader: &str,
        mc: &str,
        build: &str,
        dir: &File,
        entries: &mut usize,
        bytes: &mut u64,
    ) -> io::Result<()> {
        let tx = con.transaction().map_err(db)?;
        tx.execute_batch("CREATE TEMP TABLE IF NOT EXISTS next_refs(path TEXT PRIMARY KEY,sha256 TEXT,dev INTEGER,ino INTEGER,ctime INTEGER,ns INTEGER); DELETE FROM next_refs;").map_err(db)?;
        visit(dir, Path::new(""), 0, entries, &mut |rel, pinned, m| {
            let Some(path) = rel.to_str() else {
                return Ok(());
            };
            let (dev, ino) = (m.dev() as i64, m.ino() as i64);
            let key: Option<String> = if immutable(m) && m.nlink() > 1 {
                tx.query_row(
                    "SELECT sha256 FROM objects WHERE dev=? AND ino=? AND size=?",
                    params![dev, ino, m.len()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(db)?
            } else if m.nlink() == 1 {
                // Legacy standalone files aren't authoritative sources. Count only
                // an exact content match to a verified CAS object. Unchanged files
                // previously matched need not be rehashed on exact seed hits.
                let known=tx.query_row("SELECT sha256 FROM seed_refs WHERE loader=? AND mc=? AND build=? AND path=? AND dev=? AND ino=? AND ctime=? AND ns=?",params![loader,mc,build,path,dev,ino,m.ctime(),m.ctime_nsec()],|r|r.get::<_,String>(0)).optional().map_err(db)?;
                if known.is_some() {
                    known
                } else if tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM objects WHERE size=?)",
                        [m.len()],
                        |r| r.get::<_, bool>(0),
                    )
                    .map_err(db)?
                {
                    *bytes = bytes
                        .checked_sub(m.len() + 1)
                        .ok_or(io::Error::other("legacy seed hash budget exceeded"))?;
                    let (n, _, key) = digests(pinned, m.len())?;
                    if n == m.len() {
                        Some(key)
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(key) = key {
                tx.execute("INSERT INTO next_refs SELECT ?,sha256,?,?,?,? FROM objects WHERE sha256=? AND size=?",params![path,dev,ino,m.ctime(),m.ctime_nsec(),key,m.len()]).map_err(db)?;
                if safe_label(path) {
                    set_label_if_better(&tx, &key, path)?;
                }
            }
            Ok(())
        })?;
        tx.execute(
            "DELETE FROM seed_refs WHERE loader=? AND mc=? AND build=?",
            params![loader, mc, build],
        )
        .map_err(db)?;
        tx.execute(
            "INSERT INTO seed_refs SELECT ?,?,?,next_refs.* FROM next_refs",
            params![loader, mc, build],
        )
        .map_err(db)?;
        tx.commit().map_err(db)
    }
}
fn visit(
    dir: &File,
    prefix: &Path,
    depth: usize,
    budget: &mut usize,
    f: &mut impl FnMut(&Path, &File, &Metadata) -> io::Result<()>,
) -> io::Result<()> {
    if depth > 32 {
        return Err(io::Error::other("seed library tree too deep"));
    }
    for entry in fs::read_dir(fdpath(dir))? {
        charge(budget)?;
        let name = entry?.file_name();
        let pinned = open_relative(dir, &name, libc::O_PATH)?;
        let m = pinned.metadata()?;
        let path = prefix.join(name);
        if m.uid() != unsafe { libc::geteuid() } {
            continue;
        }
        if m.is_dir() {
            visit(&pinned, &path, depth + 1, budget, f)?;
        } else if m.is_file() && m.len() <= MAX_FILE {
            f(&path, &pinned, &m)?;
        }
    }
    Ok(())
}
