//! Optional offline inputs for the official installer. The caller holds the seed
//! lock, supplies the already authenticated installer and an exclusive workdir.
//! Published library files may themselves share cache inodes: copy, never link.
use super::seed_prefill::{self, Stats};
use crate::instance::manager::{open_directory_nofollow, open_relative};
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const MAX_JSON: u64 = 2 << 20;
const MAX_LIBS: usize = 4096;
const MAX_FILE: u64 = 512 << 20;
const MAX_IO: u64 = 2 << 30;

fn fd_path(f: &File) -> PathBuf {
    format!("/proc/self/fd/{}", f.as_raw_fd()).into()
}

// Use only explicit downloads.artifact records, never infer a path or a digest
// from Maven coordinates, URLs, processors, arguments or sibling contents.
fn library_path(s: &str) -> bool {
    s.len() <= 1024
        // In addition to JARs, older installers declare a checksummed MCP config ZIP.
        && (s.ends_with(".jar") || s.ends_with(".zip"))
        && (2..=32).contains(&s.split('/').count())
        && s.split('/').all(|p| {
            p.len() <= 255
                && p.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
        })
}

fn manifest(installer: &Path, mc: &str) -> Result<BTreeMap<String, (u64, String)>> {
    let mut zip = zip::ZipArchive::new(File::open(installer)?)?;
    let mut records = BTreeMap::new();
    for name in ["install_profile.json", "version.json"] {
        let entry = match zip.by_name(name) {
            Err(zip::result::ZipError::FileNotFound) if name == "version.json" => continue,
            v => v?,
        };
        let mut data = Vec::new();
        entry.take(MAX_JSON + 1).read_to_end(&mut data)?;
        if data.len() as u64 > MAX_JSON {
            return Err("Oversized installer manifest".into());
        }
        let doc: Value = serde_json::from_slice(&data)?;
        if name == "install_profile.json" && doc["minecraft"].as_str() != Some(mc) {
            return Err("Wrong seed Minecraft line for installer".into());
        }
        let Some(libs) = doc["libraries"].as_array() else {
            continue;
        };
        if libs.len() > MAX_LIBS {
            return Err("Too many installer libraries".into());
        }
        for lib in libs {
            // Conditional/native or client-only records are not unconditional
            // server inputs. Leave those decisions to the installer itself.
            if lib.get("rules").is_some()
                || lib.get("natives").is_some()
                || lib
                    .get("serverreq")
                    .is_some_and(|v| v.as_bool() != Some(true))
            {
                continue;
            }
            let a = &lib["downloads"]["artifact"];
            let (Some(path), Some(hash), Some(size)) =
                (a["path"].as_str(), a["sha1"].as_str(), a["size"].as_u64())
            else {
                continue;
            };
            if !library_path(path)
                || hash.len() != 40
                || !hash.bytes().all(|b| b.is_ascii_hexdigit())
                || !(1..=MAX_FILE).contains(&size)
            {
                continue;
            }
            let spec = (size, hash.to_ascii_lowercase());
            if records
                .insert(path.to_owned(), spec.clone())
                .is_some_and(|old| old != spec)
            {
                return Err("Conflicting installer library checksums".into());
            }
        }
    }
    if records.len() > MAX_LIBS {
        return Err("Too many installer libraries".into());
    }
    Ok(records)
}

fn source(root: &File, path: &str, size: u64) -> io::Result<File> {
    let mut dir = root.try_clone()?;
    let (parent, file) = path.rsplit_once('/').expect("validated artifact path");
    for part in parent.split('/') {
        dir = open_relative(&dir, part.as_ref(), libc::O_DIRECTORY)?;
    }
    let pinned = open_relative(&dir, file.as_ref(), libc::O_PATH)?;
    let meta = pinned.metadata()?;
    if !meta.is_file() || meta.len() != size {
        return Err(io::Error::other("not a candidate"));
    }
    // Reopen the pinned regular file, not a pathname which might now name a
    // symlink, FIFO or device. Verify the bytes actually written to staging.
    File::open(fd_path(&pinned))
}

#[derive(Default)]
pub(super) struct WarmStats {
    pub(super) cas: Stats,
    pub(super) siblings: usize,
    sibling_bytes: u64,
    skipped: usize,
}
impl std::fmt::Display for WarmStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}; {} verified sibling copies ({}); {} records skipped by I/O budget",
            self.cas,
            self.siblings,
            crate::foundation_cache::format_bytes(self.sibling_bytes),
            self.skipped
        )
    }
}
pub(super) fn prewarm(
    installer: &Path,
    sibling_seeds: &Path,
    staging: &Path,
    cache: &Path,
) -> Result<WarmStats> {
    let mc = sibling_seeds
        .file_name()
        .and_then(|p| p.to_str())
        .ok_or("Invalid seed line")?;
    super::validate_mc(mc).map_err(|_| "Invalid seed line")?;
    let records = manifest(installer, mc)?;
    let parent = open_directory_nofollow(sibling_seeds)?;
    let staging = open_directory_nofollow(staging)?;
    let dest = fd_path(&staging).join("libraries");
    // Require fresh output: even an existing, seemingly valid library tree
    // could contain unrelated files, symlinks or links back to a shared seed.
    fs::create_dir(&dest)?;
    let mut roots = Vec::new();
    for entry in fs::read_dir(fd_path(&parent))?.take(4096) {
        let name = entry?.file_name();
        if !name
            .to_str()
            .is_some_and(|s| s.len() <= 100 && super::valid_build(s))
        {
            continue;
        }
        let Ok(seed) = open_relative(&parent, &name, libc::O_DIRECTORY) else {
            continue;
        };
        if let Ok(libs) = open_relative(&seed, "libraries".as_ref(), libc::O_DIRECTORY) {
            roots.push(libs);
        }
        if roots.len() == 16 {
            break;
        }
    }
    let index = seed_prefill::index(cache);
    let mut stats = WarmStats::default();
    let mut budget = MAX_IO;
    let mut buf = [0_u8; 65536];
    for (path, (size, hash)) in records {
        if size + 1 > budget {
            stats.skipped += 1;
            continue;
        }
        // Bound failed CAS attempts too, including corrupt objects whose bytes
        // were read but did not yield an acceptable private artifact.
        if let Some(key) = index
            .as_ref()
            .and_then(|i| i.lookup_sha1(&hash, size).ok().flatten())
        {
            budget -= size + 1;
            if seed_prefill::by_alias(
                index.as_ref(),
                cache,
                &key,
                &hash,
                size,
                &dest.join(&path),
                &mut stats.cas,
            )?
            .is_some()
            {
                continue;
            }
        } else {
            stats.cas.miss(Some(size));
        }
        for root in &roots {
            if size + 1 > budget {
                break;
            }
            let Ok(src) = source(root, &path, size) else {
                continue;
            };
            if !copy_verified(src, &dest, &path, size, &hash, &mut budget, &mut buf)? {
                continue;
            }
            stats.siblings += 1;
            stats.sibling_bytes += size;
            break;
        }
    }
    Ok(stats)
}

/// Forge's old downloader fetches some vanilla dependencies *before* its
/// BUNDLER_EXTRACT processor. They are already inside the authenticated
/// vanilla jar. Never enumerate/extract arbitrary archive entries: match only
/// the official installer manifest's path, size and digest, as for warm seeds.
pub(super) fn from_bundler(installer: &Path, mc: &str, jar: &Path, dest: &Path) -> Result<usize> {
    let records = manifest(installer, mc)?;
    let mut zip = zip::ZipArchive::new(File::open(jar)?)?;
    let mut budget = 256 << 20;
    let mut buf = [0; 65536];
    let mut count = 0;
    for (path, (size, hash)) in records {
        if size + 1 > budget || dest.join(&path).try_exists()? {
            continue;
        }
        let entry = match zip.by_name(&format!("META-INF/libraries/{path}")) {
            Err(zip::result::ZipError::FileNotFound) => continue,
            e => e?,
        };
        if entry.size() == size
            && copy_verified(entry, dest, &path, size, &hash, &mut budget, &mut buf)?
        {
            count += 1;
        }
    }
    Ok(count)
}

fn copy_verified(
    src: impl Read,
    dest: &Path,
    path: &str,
    size: u64,
    hash: &str,
    budget: &mut u64,
    buf: &mut [u8],
) -> Result<bool> {
    let mut src = src.take(size + 1);
    let mut tmp = tempfile::NamedTempFile::new_in(dest)?;
    let mut digest = Sha1::new();
    let mut bytes = 0;
    loop {
        let n = src.read(buf)?;
        if n == 0 {
            break;
        }
        *budget -= n as u64;
        bytes += n as u64;
        tmp.write_all(&buf[..n])?;
        digest.update(&buf[..n]);
    }
    if bytes != size || format!("{:x}", digest.finalize()) != hash {
        return Ok(false);
    }
    let output = dest.join(path);
    fs::create_dir_all(output.parent().unwrap())?;
    tmp.persist_noclobber(output)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::{symlink, MetadataExt};
    use zip::write::SimpleFileOptions;

    fn entry(path: &str) -> Value {
        json!({"downloads":{"artifact":{"path":path,"size":3,"sha1":format!("{:x}",Sha1::digest(b"abc"))}}})
    }
    fn installer(path: &Path, libs: Value, version_libs: Value) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, doc) in [
            (
                "install_profile.json",
                json!({"minecraft":"1.20.4","libraries":libs}),
            ),
            ("version.json", json!({"libraries":version_libs})),
        ] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            serde_json::to_writer(&mut zip, &doc).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn bundler_supplies_only_exact_manifest_artifacts() {
        let tmp = tempfile::tempdir().unwrap();
        let jar = tmp.path().join("installer.jar");
        let bundle = tmp.path().join("game.jar");
        let libs = tmp.path().join("libraries");
        fs::create_dir(&libs).unwrap();
        let mut zip = zip::ZipWriter::new(File::create(&bundle).unwrap());
        for (p, bytes) in [
            ("x/ok.jar", "abc"),
            ("x/wrong.jar", "bad"),
            ("x/extra.jar", "abc"),
            ("../bad.jar", "abc"),
        ] {
            zip.start_file(
                format!("META-INF/libraries/{p}"),
                SimpleFileOptions::default(),
            )
            .unwrap();
            zip.write_all(bytes.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        installer(
            &jar,
            json!([]),
            json!([entry("x/ok.jar"), entry("x/wrong.jar"), entry("../bad.jar")]),
        );
        assert_eq!(from_bundler(&jar, "1.20.4", &bundle, &libs).unwrap(), 1);
        assert_eq!(fs::read(libs.join("x/ok.jar")).unwrap(), b"abc");
        assert_eq!(fs::read_dir(libs.join("x")).unwrap().count(), 1);
        assert!(!tmp.path().join("bad.jar").exists());
    }
    #[test]
    fn copies_only_verified_manifest_inputs_without_sharing_inodes() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("1.20.4");
        let work = parent.join(".seed-install-test");
        let lib = parent.join("20.4.100/libraries");
        let jar = tmp.path().join("installer.jar");
        fs::create_dir_all(lib.join("org")).unwrap();
        fs::create_dir(&work).unwrap();
        for (name, data) in [
            ("ok.jar", &b"abc"[..]),
            ("version.jar", b"abc"),
            ("extra.jar", b"abc"),
            ("hash.jar", b"bad"),
            ("size.jar", b"abcd"),
        ] {
            fs::write(lib.join("org").join(name), data).unwrap();
        }
        symlink("ok.jar", lib.join("org/link.jar")).unwrap();
        symlink("org", lib.join("redirect")).unwrap();
        let hidden = parent.join(".seed-publish-test/libraries/org");
        fs::create_dir_all(&hidden).unwrap();
        fs::write(hidden.join("hidden.jar"), b"abc").unwrap();
        symlink(parent.join(".seed-publish-test"), parent.join("20.4.200")).unwrap();
        let mut conditional = entry("org/extra.jar");
        conditional["rules"] = json!([{"action":"allow","os":{"name":"windows"}}]);
        installer(
            &jar,
            json!([
                conditional,
                entry("org/ok.jar"),
                entry("org/link.jar"),
                entry("org/hidden.jar"),
                entry("redirect/ok.jar"),
                entry("org/hash.jar"),
                entry("org/size.jar"),
                entry("../escape.jar")
            ]),
            json!([entry("org/ok.jar"), entry("org/version.jar")]),
        );
        assert_eq!(
            prewarm(&jar, &parent, &work, &tmp.path().join("library-cache"))
                .unwrap()
                .siblings,
            2
        );
        let out = work.join("libraries/org");
        assert_eq!(fs::read_dir(&out).unwrap().count(), 2);
        for name in ["ok.jar", "version.jar"] {
            assert_eq!(fs::read(out.join(name)).unwrap(), b"abc");
            assert_ne!(
                fs::metadata(out.join(name)).unwrap().ino(),
                fs::metadata(lib.join("org").join(name)).unwrap().ino()
            );
        }
        assert!(!work.join("libraries/redirect").exists());
        assert!(!work.join("escape.jar").exists());
        assert!(prewarm(&jar, &parent, &work, &tmp.path().join("library-cache")).is_err());
        // no overlay of old staging
    }

    #[test]
    fn fabric_import_can_prefill_only_declared_neoforge_inputs_and_damage_falls_back() {
        use crate::api_bridge_validation::{library_index::LibraryIndex, seed_cache};
        use sha2::Sha256;
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let lab = tmp.path();
        fs::set_permissions(lab, fs::Permissions::from_mode(0o700)).unwrap();
        let cache = lab.join("library-cache");
        let fabric = lab.join("seeds/fabric/1.20.4/0.15.0");
        let inputs = lab.join("fabric-work");
        fs::create_dir_all(&fabric).unwrap();
        fs::create_dir(&inputs).unwrap();
        fs::write(inputs.join("unrelated-name.jar"), b"abc").unwrap();
        fs::write(inputs.join("extra.jar"), b"extra").unwrap();
        let layout = fabric.join("libraries");
        seed_cache::materialize_libraries(&inputs, &cache, &layout).unwrap();
        let index = LibraryIndex::open(lab).unwrap();
        let line = lab.join("seeds/neoforge/1.20.4");
        let stage = line.join(".stage");
        fs::create_dir_all(&stage).unwrap();
        let jar = lab.join("installer");
        installer(&jar, json!([entry("neo/requested.jar")]), json!([]));
        let stats = prewarm(&jar, &line, &stage, &cache).unwrap();
        assert_eq!(
            (stats.cas.hits, stats.cas.hit_bytes, stats.siblings),
            (1, 3, 0)
        );
        assert_eq!(stats.cas.copies + stats.cas.reflinks, 1);
        let dest = stage.join("libraries/neo/requested.jar");
        let object = cache.join(format!("{:x}", Sha256::digest(b"abc")));
        assert_ne!(
            fs::metadata(&dest).unwrap().ino(),
            fs::metadata(&object).unwrap().ino()
        );
        fs::write(&dest, b"new").unwrap();
        assert_eq!(fs::read(&object).unwrap(), b"abc");
        assert!(!stage.join("libraries/extra.jar").exists());
        // Keep the valid SHA-1 alias but replace its SHA-256 path with a bad
        // same-length file. Existing published hard links remain untouched.
        fs::remove_file(&object).unwrap();
        fs::write(&object, b"bad").unwrap();
        fs::set_permissions(&object, fs::Permissions::from_mode(0o444)).unwrap();
        fs::remove_dir_all(stage.join("libraries")).unwrap();
        let stats = prewarm(&jar, &line, &stage, &cache).unwrap();
        assert_eq!(
            (stats.cas.misses, stats.cas.miss_bytes, stats.cas.hits),
            (1, 3, 0)
        );
        assert!(!dest.exists());
        assert!(!object.exists());
        assert!(index
            .lookup_sha1(&format!("{:x}", Sha1::digest(b"abc")), 3)
            .unwrap()
            .is_none());
        assert_eq!(fs::read(layout.join("unrelated-name.jar")).unwrap(), b"abc");
    }

    #[test]
    fn rejects_ambiguous_or_oversized_manifests_and_redirected_output() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("1.20.4");
        let jar = tmp.path().join("i.jar");
        let work = tmp.path().join("stage");
        fs::create_dir(&parent).unwrap();
        fs::create_dir(&work).unwrap();
        let lib = entry("x/lib.jar");
        let mut other = lib.clone();
        other["downloads"]["artifact"]["size"] = json!(4);
        installer(&jar, json!([lib]), json!([other]));
        assert!(prewarm(&jar, &parent, &work, &tmp.path().join("library-cache")).is_err());
        installer(&jar, json!(vec![Value::Null; MAX_LIBS + 1]), json!([]));
        assert!(prewarm(&jar, &parent, &work, &tmp.path().join("library-cache")).is_err());
        installer(&jar, json!(["x".repeat(MAX_JSON as usize)]), json!([]));
        assert!(prewarm(&jar, &parent, &work, &tmp.path().join("library-cache")).is_err());
        assert!(!work.join("libraries").exists());
        installer(&jar, json!([]), json!([]));
        symlink(&parent, work.join("libraries")).unwrap();
        assert!(prewarm(&jar, &parent, &work, &tmp.path().join("library-cache")).is_err());
        assert_eq!(fs::read_dir(&parent).unwrap().count(), 0);
    }
}
