//! Display evidence, with a separate budget from the dedicated-server walk.
use super::*;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::io::Cursor;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientProviderInventory {
    pub complete: bool,
    pub provided: Vec<ProvidedId>,
}

const MAX_PROVIDERS: usize = 512;
const MAX_MEMBERS: usize = 512;
const MAX_DEPTH: usize = 8;
struct Walk {
    complete: bool,
    providers: BTreeSet<ProvidedId>,
    queue: VecDeque<(usize, Vec<u8>)>,
    seen: HashSet<[u8; 32]>,
    remaining_members: usize,
    remaining_read: u64,
    remaining_unique: usize,
}

pub(super) fn collect<R: Read + Seek>(archive: &mut zip::ZipArchive<R>) -> ClientProviderInventory {
    let mut walk = Walk {
        complete: true,
        providers: BTreeSet::new(),
        queue: VecDeque::new(),
        seen: HashSet::new(),
        remaining_members: MAX_MEMBERS,
        remaining_read: 128 << 20,
        remaining_unique: 64 << 20,
    };
    walk.visit(archive, 0);
    // Breadth first: deduped payloads are first visited at their shallowest
    // eligible depth. Server-only ancestors never enqueue their descendants.
    while let Some((depth, bytes)) = walk.queue.pop_front() {
        match zip::ZipArchive::new(Cursor::new(bytes)) {
            Ok(mut nested) => walk.visit(&mut nested, depth),
            Err(_) => walk.complete = false,
        }
    }
    ClientProviderInventory {
        complete: walk.complete,
        provided: walk.providers.into_iter().collect(),
    }
}

impl Walk {
    fn visit<R: Read + Seek>(&mut self, archive: &mut zip::ZipArchive<R>, depth: usize) {
        let value = archive
            .by_name("fabric.mod.json")
            .ok()
            .and_then(|entry| {
                let size = entry.size();
                if size > MAX_MOD_METADATA_BYTES {
                    return None;
                }
                server_facts::read_nested_bytes(entry, size, &mut self.remaining_read).ok()
            })
            .and_then(|bytes| parse_fabric_mod_json(&bytes));
        let Some(value) = value else {
            self.complete = false;
            return;
        };
        // Legacy descriptors use `side`; do not guess eligibility for an
        // unknown schema or side token.
        let side_key = match value.get("schemaVersion").map(Value::as_u64) {
            Some(Some(1)) => "environment",
            None | Some(Some(0)) if value.get("environment").is_none() => "side",
            None => "environment",
            _ => {
                self.complete = false;
                return;
            }
        };
        match value.get(side_key).map(Value::as_str) {
            None | Some(Some("client")) => (),
            Some(Some("*")) if side_key == "environment" => (),
            Some(Some("universal")) if side_key == "side" => (),
            Some(Some("server")) => return,
            _ => {
                self.complete = false;
                return;
            }
        }
        let Some(owner) = value["id"].as_str().filter(|id| valid_id(id)) else {
            self.complete = false;
            return;
        };
        let version = value["version"].as_str();
        if version.is_some_and(|v| v.len() > 256)
            || (value.get("version").is_some() && version.is_none())
        {
            self.complete = false;
            return;
        }
        let mut record = |id: &str, rank: u8| {
            if !valid_id(id) || self.providers.len() >= MAX_PROVIDERS {
                self.complete = false;
                return;
            }
            self.providers.insert(ProvidedId {
                id: id.into(),
                provider_mod_id: owner.into(),
                provider_version: version.map(str::to_owned),
                depth: rank,
            });
        };
        record(owner, if depth == 0 { 0 } else { 2 });
        if let Some(aliases) = value.get("provides") {
            if let Some(array) = aliases.as_array() {
                for id in array.iter().take(MAX_PROVIDERS) {
                    record(id.as_str().unwrap_or(""), if depth == 0 { 1 } else { 2 });
                }
                if array.len() > MAX_PROVIDERS {
                    self.complete = false;
                }
            } else {
                self.complete = false;
            }
        }
        let Some(jars) = value.get("jars") else {
            return;
        };
        let Some(jars) = jars.as_array() else {
            self.complete = false;
            return;
        };
        for jar in jars {
            if depth >= MAX_DEPTH || self.remaining_members == 0 {
                self.complete = false;
                break;
            }
            self.remaining_members -= 1;
            let Some(path) = jar["file"]
                .as_str()
                .filter(|p| !p.is_empty() && p.len() <= 1024)
            else {
                self.complete = false;
                continue;
            };
            let bytes = archive.by_name(path).ok().and_then(|entry| {
                let size = entry.size();
                server_facts::read_nested_bytes(entry, size, &mut self.remaining_read).ok()
            });
            let Some(bytes) = bytes else {
                self.complete = false;
                continue;
            };
            let hash: [u8; 32] = Sha256::digest(&bytes).into();
            if self.seen.contains(&hash) {
                continue;
            }
            if self.seen.len() >= 256 || bytes.len() > self.remaining_unique {
                self.complete = false;
                continue;
            }
            self.remaining_unique -= bytes.len();
            self.seen.insert(hash);
            self.queue.push_back((depth + 1, bytes));
        }
    }
}
fn valid_id(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 128
}

#[cfg(test)]
mod tests;
