use super::*;
use crate::{application::StoredInstance, instance::InstanceState, modpack::ModLoaderType};
use serde_json::json;
use std::{
    collections::BTreeMap,
    io::{Cursor, Read},
    time::{SystemTime, UNIX_EPOCH},
};

// Treat the installation and previously published files as independent facts.
// Only top-level, enabled Fabric jars count. A filename is a priority hint,
// never evidence: renamed jars work and fake squaremap jars do not.
fn installation(r: &Root) -> Option<bool> {
    let (mut names, truncated) = match r.names("mods", 256) {
        Ok(x) => x,
        Err(Error(404, _)) => return Some(false),
        Err(_) => return None,
    };
    names.retain(|n| !n.starts_with('.') && n.ends_with(".jar"));
    names.sort_by_key(|n| !n.to_ascii_lowercase().contains("squaremap"));
    let mut remaining = 32 * 1024 * 1024u64;
    let mut uncertain = truncated;
    for n in names {
        let found = (|| {
            let mut f = r.open(&format!("mods/{n}")).ok()?;
            let size = f.metadata().ok()?.len();
            if size > 16 * 1024 * 1024 || size > remaining {
                return None;
            }
            remaining -= size;
            let bytes = fs::read_stable_limit(&mut f, size, "模组过大").ok()?.0;
            let mut input = Cursor::new(bytes);
            crate::api_mods::additions::validation::preflight_directory(&mut input, 8192).ok()?;
            let mut zip = zip::ZipArchive::new(input).ok()?;
            let descriptor = match zip.by_name("fabric.mod.json") {
                Ok(d) => d,
                Err(zip::result::ZipError::FileNotFound) => return Some(false),
                Err(_) => return None,
            };
            if descriptor.size() > 65536 {
                return None;
            }
            let mut data = Vec::new();
            descriptor.take(65537).read_to_end(&mut data).ok()?;
            if data.len() > 65536 {
                return None;
            }
            let value = serde_json::from_slice::<Value>(&data).ok()?;
            Some(value["id"].as_str()? == "squaremap")
        })();
        match found {
            Some(true) => return Some(true),
            None => uncertain = true,
            _ => (),
        }
    }
    (!uncertain).then_some(false)
}
struct Registry<'a> {
    root: &'a Root,
    disk: BTreeMap<String, String>,
    remaining: usize,
    partial: bool,
}
impl Registry<'_> {
    fn names(&mut self, path: &str) -> Vec<String> {
        if self.remaining == 0 {
            self.partial = true;
            return vec![];
        }
        match self.root.names(path, self.remaining.min(128)) {
            Ok((names, cut)) => {
                self.remaining = self.remaining.saturating_sub(names.len() + 1);
                self.partial |= cut;
                names
            }
            Err(Error(404, _)) => vec![],
            Err(_) => {
                self.partial = true;
                vec![]
            }
        }
    }
    fn is_dir(&mut self, path: &str) -> bool {
        match self
            .root
            .open(path)
            .and_then(|f| Ok(f.metadata()?.is_dir()))
        {
            Ok(v) => v,
            Err(Error(404, _)) => false,
            Err(_) => {
                self.partial = true;
                false
            }
        }
    }
    // Modern world/dimensions/<namespace>/<resource path>. Do not descend
    // into region/entities/poi/data storage (these may contain millions of files).
    fn descend(&mut self, ns: &str, key: &str, depth: usize) {
        let path = format!("world/dimensions/{ns}/{key}");
        if !self.is_dir(&path) {
            return;
        }
        let mut found = false;
        for storage in ["region", "data", "entities", "poi"] {
            if self.is_dir(&format!("{path}/{storage}")) {
                found = true;
                break;
            }
        }
        if found {
            self.disk.insert(format!("{ns}:{key}"), path.clone());
        }
        if depth >= 7 {
            self.partial = true;
            return;
        }
        for n in self.names(&path) {
            if component(&n) && !matches!(n.as_str(), "region" | "entities" | "poi" | "data") {
                self.descend(ns, &format!("{key}/{n}"), depth + 1);
            }
        }
    }
    fn scan(&mut self) {
        for ns in self.names("world/dimensions") {
            if component(&ns) {
                for k in self.names(&format!("world/dimensions/{ns}")) {
                    if component(&k) {
                        self.descend(&ns, &k, 1);
                    }
                }
            }
        }
        // Older Anvil storage: do not call a modern world root the overworld
        // merely because level.dat resides there.
        for (key, path) in [
            ("minecraft:overworld", "world"),
            ("minecraft:the_nether", "world/DIM-1"),
            ("minecraft:the_end", "world/DIM1"),
        ] {
            if self.is_dir(&format!("{path}/region")) {
                self.disk.entry(key.into()).or_insert(path.into());
            }
        }
    }
}
fn modified(r: &Root, path: &str) -> Option<u128> {
    let meta = r.open(path).ok()?.metadata().ok()?;
    meta.is_file().then_some(())?;
    Some(
        meta.modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
}
fn running_without_probe(state: InstanceState, recovery: bool) -> Option<bool> {
    (!recovery && matches!(state, InstanceState::Stopped | InstanceState::Crashed)).then_some(false)
}
pub(super) fn probe_eligible(
    state: InstanceState,
    pid: Option<u32>,
    recovery: bool,
    run: Option<&str>,
    installed: Option<bool>,
) -> bool {
    state == InstanceState::Running
        && pid.is_some_and(|p| p > 0)
        && !recovery
        && run.is_some_and(crate::instance::valid_run_log_id)
        && installed == Some(true)
}
pub(super) fn squaremap_completion(result: &crate::bridge::CompletionResult) -> bool {
    // Brigadier ranges refer to UTF-16 offsets: all eight ASCII units of
    // "squarema" must be replaced by the exact registered root command.
    result.success
        && result
            .suggestions
            .iter()
            .any(|s| s.start == 0 && s.end == 8 && s.text == "squaremap")
}
fn evidence(live: bool, start: Option<u128>, stamp: Option<u128>, now: u128) -> &'static str {
    match (live, start, stamp) {
        (true, Some(s), Some(t)) if s <= t && t <= now => "recent_publication",
        (_, _, None) | (true, None, _) => "unknown",
        _ => "stale",
    }
}
// Ready means a published world with usable projection metadata and at least
// one nonempty PNG-named tile. Never traverse an entire tile pyramid.
fn ready(r: &Root, map: &str, budget: &mut usize, partial: &mut bool) -> bool {
    let base = format!("{TILES}/{map}");
    let Ok(settings) = json_file(r, &format!("{base}/settings.json"), 65536) else {
        return false;
    };
    let Some(max) = settings["zoom"]["max"].as_u64().filter(|n| *n <= 30) else {
        return false;
    };
    if !settings["spawn"]["x"].is_number() || !settings["spawn"]["z"].is_number() {
        return false;
    }
    for zoom in 0..=max {
        if *budget == 0 {
            *partial = true;
            return false;
        }
        *budget -= 1;
        let dir = format!("{base}/{zoom}");
        let Ok((names, cut)) = r.names(&dir, 8) else {
            continue;
        };
        for n in names {
            let Some((x, z)) = n.strip_suffix(".png").and_then(|s| s.split_once('_')) else {
                continue;
            };
            let (Ok(x), Ok(z)) = (x.parse::<i32>(), z.parse::<i32>()) else {
                continue;
            };
            if n != format!("{x}_{z}.png") {
                continue;
            }
            if let Ok(mut f) = r.open(&format!("{dir}/{n}")) {
                // Cheap container probe only: actual tile GET validates the whole
                // bounded PNG container. No server-side raster decompression.
                let mut header = [0; 24];
                if f.metadata()
                    .is_ok_and(|m| m.is_file() && (45..=8 * 1024 * 1024).contains(&m.len()))
                    && f.read_exact(&mut header).is_ok()
                    && &header[..16] == b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"
                    && header[16..20] != [0; 4]
                    && header[20..24] != [0; 4]
                {
                    return true;
                }
            }
        }
        *partial |= cut;
    }
    false
}
pub(super) fn snapshot(r: &Root, i: &StoredInstance, run: Option<&str>) -> Value {
    let installed = (i.metadata.loader == Some(ModLoaderType::Fabric))
        .then(|| installation(r))
        .flatten();
    let mut reg = Registry {
        root: r,
        disk: BTreeMap::new(),
        remaining: 512,
        partial: false,
    };
    let world_root = reg.is_dir("world").then_some("world");
    reg.scan();
    let published = match published(r) {
        Ok((_, v)) => v,
        Err(Error(404, _)) => BTreeSet::new(),
        Err(_) => {
            reg.partial = true;
            BTreeSet::new()
        }
    };
    let mut names: BTreeMap<String, usize> = BTreeMap::new();
    for k in reg.disk.keys() {
        *names.entry(k.replace(':', "_")).or_default() += 1;
    }
    let mut leftover = published.clone();
    let mut dimensions = vec![];
    for (id, path) in reg.disk {
        let web = id.replace(':', "_");
        let mapped = names[&web] == 1 && leftover.remove(&web);
        dimensions.push(json!({"id":id,"disk_path":path,"map_name":mapped.then_some(web)}));
    }
    for web in leftover {
        // The second colon prevents aliasing a legal namespaced disk key.
        dimensions.push(json!({"id":format!("map::{web}"),"disk_path":null,"map_name":web}));
    }
    let mut budget = 128;
    let data_ready = published
        .iter()
        .any(|m| ready(r, m, &mut budget, &mut reg.partial));
    let stamp = [INDEX, "squaremap/web/tiles/players.json"]
        .iter()
        .filter_map(|p| modified(r, p))
        .max();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let live = i.metadata.state == InstanceState::Running
        && i.metadata.pid.is_some()
        && !i.recovery_required;
    let runtime = evidence(
        live,
        run.and_then(|s| s.split('-').next()?.parse().ok()),
        stamp,
        now,
    );
    json!({"instance_state":i.metadata.state,"installed":installed,"runtime_evidence":runtime,
        "squaremap_running":running_without_probe(i.metadata.state,i.recovery_required),
        "world_root":world_root,"published_at_ms":stamp.map(|v|v.min(u64::MAX as u128) as u64),
        "data_ready":data_ready,"dimensions":dimensions,"incomplete":reg.partial})
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::{self, File},
        io::Write,
    };
    fn jar(path: &std::path::Path, id: &str) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        zip.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(
            json!({"id":id,"schemaVersion":1,"version":"1"})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        zip.finish().unwrap();
    }
    #[test]
    fn renamed_jar_checked_by_descriptor_never_by_filename_or_data() {
        let dir = tempfile::tempdir().unwrap();
        let r = Root::new(File::open(dir.path()).unwrap()).unwrap();
        let mods = dir.path().join("mods");
        fs::create_dir(&mods).unwrap();
        jar(&mods.join("squaremap-fabric.jar"), "something_else");
        jar(&mods.join("disabled.jar.disabled"), "squaremap");
        assert_eq!(installation(&r), Some(false));
        fs::write(mods.join("broken.jar"), "not zip").unwrap();
        assert_eq!(installation(&r), None);
        jar(&mods.join("manual.jar"), "squaremap");
        assert_eq!(installation(&r), Some(true));
    }
    #[test]
    fn current_run_publication_not_process_or_wall_clock_alone() {
        assert_eq!(evidence(true, Some(50), Some(49), 100), "stale");
        assert_eq!(
            evidence(true, Some(50), Some(70), 100),
            "recent_publication"
        );
        assert_eq!(evidence(false, Some(50), Some(70), 100), "stale");
        assert_ne!(
            evidence(true, Some(50), Some(101), 100),
            "recent_publication"
        );
        assert_eq!(evidence(true, None, Some(70), 100), "unknown");
        assert_eq!(evidence(true, Some(50), None, 100), "unknown");
    }
    /// Read-only release qualification against a scratch server that has
    /// completed a real squaremap render with the internal HTTP server off.
    #[test]
    #[ignore = "set MCS_SQUAREMAP_RENDERED_FIXTURE to a rendered Fabric 26.3 scratch instance"]
    fn rendered_fabric_26_3() {
        let path = std::env::var_os("MCS_SQUAREMAP_RENDERED_FIXTURE").expect("fixture required");
        let root = Root::new(
            crate::instance::manager::open_directory_nofollow(std::path::Path::new(&path)).unwrap(),
        )
        .unwrap();
        assert_eq!(installation(&root), Some(true));
        let mut reg = Registry {
            root: &root,
            disk: BTreeMap::new(),
            remaining: 512,
            partial: false,
        };
        reg.scan();
        let (_, web) = published(&root).unwrap();
        for k in ["overworld", "the_nether", "the_end"] {
            assert_eq!(
                reg.disk[&format!("minecraft:{k}")],
                format!("world/dimensions/minecraft/{k}")
            );
        }
        assert!(web.contains("minecraft_overworld"));
        assert!(ready(&root, "minecraft_overworld", &mut 128, &mut false));
        assert!(
            json_file(&root, &format!("{TILES}/players.json"), 1024 * 1024).unwrap()["players"]
                .is_array()
        );
        assert!(json_file(
            &root,
            &format!("{TILES}/minecraft_overworld/markers.json"),
            2 * 1024 * 1024
        )
        .unwrap()
        .is_array());
    }
    #[test]
    fn completion_is_positive_evidence_only_for_the_exact_root() {
        let reply = |ok: bool, suggestions: Value| {
            serde_json::from_value(json!({"success":ok,"suggestions":suggestions})).unwrap()
        };
        assert!(!squaremap_completion(&reply(true, json!([]))));
        for (text, start, end, ok, expected) in [
            ("squaremap", 0, 8, true, true),
            ("squaremap:test", 0, 8, true, false),
            ("squaremap", 1, 8, true, false),
            ("squaremap", 0, 7, true, false),
            ("squaremap", 0, 8, false, false),
        ] {
            assert_eq!(
                squaremap_completion(&reply(ok, json!([{ "text":text,"start":start,"end":end}]))),
                expected
            );
        }
    }
    #[test]
    fn probe_requires_installed_mod_healthy_process_and_current_run() {
        use InstanceState::*;
        for s in [Starting, Running, Stopping, Stopped, Crashed] {
            assert_eq!(
                probe_eligible(s, Some(42), false, Some("123-1"), Some(true)),
                s == Running
            );
            assert_eq!(
                running_without_probe(s, false),
                matches!(s, Stopped | Crashed).then_some(false)
            );
            assert_eq!(running_without_probe(s, true), None);
        }
        for (pid, recovery, run, installed) in [
            (None, false, Some("123"), Some(true)),
            (Some(0), false, Some("123"), Some(true)),
            (Some(42), true, Some("123"), Some(true)),
            (Some(42), false, None, Some(true)),
            (Some(42), false, Some("invalid"), Some(true)),
            (Some(42), false, Some("123"), None),
            (Some(42), false, Some("123"), Some(false)),
        ] {
            assert!(!probe_eligible(Running, pid, recovery, run, installed));
        }
    }
}
