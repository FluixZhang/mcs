//! Local-only bridge artifact supply chain and stopped-instance installation.
//!
//! Governance: the caller resolves `BridgeArtifactConfig` from its ConfigStore
//! (including authorizing imports), verifies the Java/loader facts passed in
//! `BridgeCompatibility`, and holds the instance lifecycle/VFS lock through each
//! install/uninstall. The private store must not be exposed through instance VFS
//! or writable by the game/user. Filesystem checks reject symlinks, but are not a
//! substitute for that lock against concurrent hostile filesystem mutation.
//! Transactions roll back ordinary errors; this is not a power-loss journal.
//! A stale private-store operation lock after a crash requires administrator
//! cleanup after verifying that no manager process is using the store.

use crate::config::traits::{ConfigStore, ConfigurableComponent};
use crate::config::types::{ConfigError, ConfigFieldDef, ConfigFieldType, ConfigValue};
use crate::instance::{InstanceMetadata, InstanceState};
use crate::modpack::ModLoaderType;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

pub const BRIDGE_MOD_ID: &str = "mcs_bridge";
pub const MANAGED_JAR: &str = "mcs-bridge-companion.jar";
const MAX_MANIFEST: u64 = 64 * 1024;
const MAX_METADATA: u64 = 64 * 1024;
const HARD_MAX_JAR: u64 = 128 * 1024 * 1024;
const RECEIPT: &str = "bridge-install.json";
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, thiserror::Error)]
pub enum BridgeArtifactError {
    #[error("bridge artifact I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid bridge artifact: {0}")]
    Invalid(String),
    #[error("instance must be stopped")]
    NotStopped,
    #[error("no exact compatible bridge artifact")]
    Incompatible,
    #[error("bridge ownership conflict: {0}")]
    Conflict(String),
    #[error("bridge transaction failed ({operation}); rollback failed ({rollback})")]
    Rollback { operation: String, rollback: String },
}
type Result<T> = std::result::Result<T, BridgeArtifactError>;
fn invalid(message: impl Into<String>) -> BridgeArtifactError {
    BridgeArtifactError::Invalid(message.into())
}

/// Schema 1 intentionally contains exact version sets, never optimistic ranges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeArtifactManifest {
    pub schema: u32,
    pub artifact_id: String,
    pub bridge_version: String,
    pub protocol: u32,
    pub loader: String,
    pub mc_versions: Vec<String>,
    pub loader_versions: Vec<String>,
    pub java_major: u32,
    pub sha256: String,
    pub size: u64,
    pub file: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeCompatibility {
    pub mc_version: String,
    pub loader: ModLoaderType,
    pub loader_version: String,
    pub java_major: u32,
    pub protocol: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeArtifactConfig {
    /// Private CAS root, outside every instance directory. Constructor injection
    /// is the ConfigStore integration boundary; do not accept this from a client.
    pub store_dir: PathBuf,
    pub max_jar_bytes: u64,
}
impl Default for BridgeArtifactConfig {
    fn default() -> Self {
        Self::new("/data/srv/mcs/data/bridge-artifacts")
    }
}
impl ConfigurableComponent for BridgeArtifactConfig {
    fn namespace(&self) -> &'static str {
        Self::NAMESPACE
    }
    fn display_name(&self) -> &'static str {
        "Bridge artifact manager"
    }
    fn config_schema(&self) -> Vec<ConfigFieldDef> {
        Self::schema()
    }
}
impl BridgeArtifactConfig {
    pub const NAMESPACE: &'static str = "bridge_artifacts";
    pub fn schema() -> Vec<ConfigFieldDef> {
        let defaults = Self::default();
        vec![
            ConfigFieldDef {
                key: "store_dir".into(), label: "Private bridge CAS root".into(),
                description: "Private immutable artifact store outside instance roots. Administrator-only; restart manager after changes.".into(),
                field_type: ConfigFieldType::Path,
                default_value: ConfigValue::String(defaults.store_dir.to_string_lossy().into_owned()),
                requires_restart: true, group: "Bridge artifacts".into(),
            },
            ConfigFieldDef {
                key: "max_jar_bytes".into(), label: "Maximum bridge JAR bytes".into(),
                description: "Bound for local imports and owned bridge reads; maximum 128 MiB.".into(),
                field_type: ConfigFieldType::Integer { min: Some(1), max: Some(HARD_MAX_JAR as i64) },
                default_value: ConfigValue::Integer(defaults.max_jar_bytes as i64),
                requires_restart: true, group: "Bridge artifacts".into(),
            },
        ]
    }
    /// Caller registers Self::schema() under Self::NAMESPACE during startup.
    /// Errors propagate instead of silently bypassing configured governance.
    pub async fn from_store(store: &dyn ConfigStore) -> std::result::Result<Self, ConfigError> {
        let root = store.get(Self::NAMESPACE, "store_dir").await?;
        let limit = store.get(Self::NAMESPACE, "max_jar_bytes").await?;
        let root = root
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 4096)
            .ok_or_else(|| ConfigError::ValidationError {
                key: "store_dir".into(),
                reason: "expected nonempty bounded path".into(),
            })?;
        let limit = limit
            .as_u64()
            .filter(|v| *v > 0 && *v <= HARD_MAX_JAR)
            .ok_or_else(|| ConfigError::ValidationError {
                key: "max_jar_bytes".into(),
                reason: "expected integer in 1..=134217728".into(),
            })?;
        Ok(Self {
            store_dir: root.into(),
            max_jar_bytes: limit,
        })
    }
    pub fn new(store_dir: impl Into<PathBuf>) -> Self {
        Self {
            store_dir: store_dir.into(),
            max_jar_bytes: 32 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeInstallReceipt {
    pub schema: u32,
    pub instance_id: String,
    pub artifact_id: String,
    pub bridge_version: String,
    pub mod_id: String,
    pub protocol: u32,
    pub sha256: String,
    pub size: u64,
    pub file: String,
}

pub struct BridgeArtifactManager {
    config: BridgeArtifactConfig,
    lock: Mutex<()>,
}
impl BridgeArtifactManifest {
    pub fn is_compatible(&self, target: &BridgeCompatibility) -> bool {
        let target_loader_str = match target.loader {
            ModLoaderType::NeoForge => "neoforge",
            ModLoaderType::Forge => "forge",
            ModLoaderType::Fabric => "fabric",
            _ => return false,
        };
        self.schema == 1
            && self.loader == target_loader_str
            && self.protocol == 1
            && target.protocol == self.protocol
            && self.java_major == target.java_major
            && self.mc_versions.contains(&target.mc_version)
            && self.loader_versions.contains(&target.loader_version)
    }
    fn validate(&self, max: u64) -> Result<()> {
        if self.schema != 1
            || self.protocol != 1
            || !matches!(self.loader.as_str(), "neoforge" | "forge" | "fabric")
            || !matches!(self.java_major, 8 | 17 | 21)
            || !safe_token(&self.artifact_id)
            || !safe_token(&self.bridge_version)
            || !basename(&self.file)
            || !self.file.ends_with(".jar")
            || !digest_string(&self.sha256)
            || self.size == 0
            || self.size > max
            || !exact_versions(&self.mc_versions)
            || !exact_versions(&self.loader_versions)
        {
            return Err(invalid(
                "unsupported manifest or invalid bounded exact fields",
            ));
        }
        Ok(())
    }
}
impl BridgeArtifactManager {
    pub fn new(mut config: BridgeArtifactConfig) -> Result<Self> {
        if config.max_jar_bytes == 0 || config.max_jar_bytes > HARD_MAX_JAR {
            return Err(invalid("max_jar_bytes must be 1..=128 MiB"));
        }
        reject_symlink_components(&config.store_dir)?;
        fs::create_dir_all(&config.store_dir)?;
        config.store_dir = fs::canonicalize(&config.store_dir)?;
        private_dir(&config.store_dir)?;
        for name in ["objects", "manifests"] {
            directory(&config.store_dir.join(name))?;
            private_dir(&config.store_dir.join(name))?;
        }
        Ok(Self {
            config,
            lock: Mutex::new(()),
        })
    }
    /// Import local files only. Digest, size and TOML identity are validated
    /// before publishing an immutable CAS object and immutable manifest binding.
    pub fn import(
        &self,
        manifest_path: impl AsRef<Path>,
        jar_path: impl AsRef<Path>,
    ) -> Result<BridgeArtifactManifest> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _store_guard = StoreGuard::acquire(&self.config.store_dir)?;
        let manifest: BridgeArtifactManifest =
            json(&bounded_read(manifest_path.as_ref(), MAX_MANIFEST)?)?;
        manifest.validate(self.config.max_jar_bytes)?;
        if jar_path.as_ref().file_name().and_then(|s| s.to_str()) != Some(&manifest.file) {
            return Err(invalid("jar basename differs from manifest"));
        }
        let bytes = bounded_read(jar_path.as_ref(), self.config.max_jar_bytes)?;
        verify(&bytes, &manifest)?;
        let metadata =
            jar_identity(&bytes)?.ok_or_else(|| invalid("missing bridge mod identity"))?;
        if metadata != manifest.bridge_version {
            return Err(invalid("bridge version mismatch"));
        }
        let path = self.manifest_path(&manifest.artifact_id)?;
        if let Some(previous) = optional_read(&path, MAX_MANIFEST)? {
            if json::<BridgeArtifactManifest>(&previous)? != manifest {
                return Err(BridgeArtifactError::Conflict(
                    "artifact_id is immutable".into(),
                ));
            }
        }
        let object = self.object_path(&manifest.sha256);
        if let Some(existing) = optional_read(&object, self.config.max_jar_bytes)? {
            verify(&existing, &manifest)?;
        } else {
            publish_new(&object, &bytes, true)?;
        }
        if !path.try_exists()? {
            publish_new(
                &path,
                &serde_json::to_vec(&manifest).map_err(|e| invalid(e.to_string()))?,
                true,
            )?;
        }
        Ok(manifest)
    }
    /// Reject ambiguity instead of guessing version ordering or expanding ranges.
    pub fn select(&self, target: &BridgeCompatibility) -> Result<BridgeArtifactManifest> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _store_guard = StoreGuard::acquire(&self.config.store_dir)?;
        let mut found = None;
        let mut count = 0;
        for entry in fs::read_dir(self.config.store_dir.join("manifests"))? {
            count += 1;
            if count > 4096 {
                return Err(invalid("too many artifact manifests"));
            }
            let entry = entry?;
            let manifest: BridgeArtifactManifest =
                json(&bounded_read(&entry.path(), MAX_MANIFEST)?)?;
            manifest.validate(self.config.max_jar_bytes)?;
            if manifest.is_compatible(target) {
                if found.is_some() {
                    return Err(BridgeArtifactError::Conflict(
                        "multiple compatible artifacts; select artifact_id explicitly".into(),
                    ));
                }
                found = Some(manifest);
            }
        }
        found.ok_or(BridgeArtifactError::Incompatible)
    }
    pub fn install(
        &self,
        instance: &InstanceMetadata,
        artifact_id: &str,
        target: &BridgeCompatibility,
    ) -> Result<BridgeInstallReceipt> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _store_guard = StoreGuard::acquire(&self.config.store_dir)?;
        stopped(instance)?;
        if instance.mc_version != target.mc_version || instance.loader != Some(target.loader) {
            return Err(BridgeArtifactError::Incompatible);
        }
        let manifest: BridgeArtifactManifest = json(&bounded_read(
            &self.manifest_path(artifact_id)?,
            MAX_MANIFEST,
        )?)?;
        manifest.validate(self.config.max_jar_bytes)?;
        if manifest.artifact_id != artifact_id || !manifest.is_compatible(target) {
            return Err(BridgeArtifactError::Incompatible);
        }
        let bytes = bounded_read(
            &self.object_path(&manifest.sha256),
            self.config.max_jar_bytes,
        )?;
        verify(&bytes, &manifest)?;
        if jar_identity(&bytes)?.as_deref() != Some(&manifest.bridge_version) {
            return Err(invalid("CAS identity mismatch"));
        }
        let (mods, mcs) = self.instance_paths(instance)?;
        let jar = mods.join(MANAGED_JAR);
        let receipt_path = mcs.join(RECEIPT);
        let old_receipt = optional_read(&receipt_path, MAX_MANIFEST)?;
        let old_jar = optional_read(&jar, self.config.max_jar_bytes)?;
        check_owned(instance, old_receipt.as_deref(), old_jar.as_deref())?;
        reject_duplicates(&mods)?;
        let receipt = BridgeInstallReceipt {
            schema: 1,
            instance_id: instance.id.clone(),
            artifact_id: manifest.artifact_id,
            bridge_version: manifest.bridge_version,
            mod_id: BRIDGE_MOD_ID.into(),
            protocol: 1,
            sha256: manifest.sha256,
            size: manifest.size,
            file: MANAGED_JAR.into(),
        };
        let encoded = serde_json::to_vec_pretty(&receipt).map_err(|e| invalid(e.to_string()))?;
        if old_jar.as_deref() == Some(bytes.as_slice())
            && old_receipt
                .as_deref()
                .map(json::<BridgeInstallReceipt>)
                .transpose()?
                .as_ref()
                == Some(&receipt)
        {
            return Ok(receipt);
        }
        // Stage both files before touching the installed pair.
        let staged_jar = Staged::new(&jar, &bytes, false)?;
        let staged_receipt = Staged::new(&receipt_path, &encoded, false)?;
        staged_jar.commit(&jar)?;
        if let Err(error) = staged_receipt.commit(&receipt_path) {
            return rollback(error, restore(&jar, old_jar.as_deref()));
        }
        Ok(receipt)
    }
    /// Never remove a jar without a valid receipt and matching digest/identity.
    pub fn uninstall(&self, instance: &InstanceMetadata) -> Result<bool> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _store_guard = StoreGuard::acquire(&self.config.store_dir)?;
        stopped(instance)?;
        let (mods, mcs) = self.instance_paths(instance)?;
        let jar = mods.join(MANAGED_JAR);
        let receipt = mcs.join(RECEIPT);
        let old_receipt = optional_read(&receipt, MAX_MANIFEST)?;
        let old_jar = optional_read(&jar, self.config.max_jar_bytes)?;
        check_owned(instance, old_receipt.as_deref(), old_jar.as_deref())?;
        if old_receipt.is_none() {
            return Ok(false);
        }
        fs::remove_file(&jar)?;
        if let Err(error) = fs::remove_file(&receipt) {
            return rollback(error.into(), restore(&jar, old_jar.as_deref()));
        }
        Ok(true)
    }
    fn manifest_path(&self, id: &str) -> Result<PathBuf> {
        if !safe_token(id) {
            return Err(invalid("invalid artifact_id"));
        }
        Ok(self
            .config
            .store_dir
            .join("manifests")
            .join(format!("{id}.json")))
    }
    fn object_path(&self, sha: &str) -> PathBuf {
        self.config
            .store_dir
            .join("objects")
            .join(format!("{sha}.jar"))
    }
    fn instance_paths(&self, instance: &InstanceMetadata) -> Result<(PathBuf, PathBuf)> {
        reject_symlink_components(&instance.instance_dir)?;
        let root = fs::canonicalize(&instance.instance_dir)?;
        if root.starts_with(&self.config.store_dir) || self.config.store_dir.starts_with(&root) {
            return Err(invalid("CAS and instance roots must be disjoint"));
        }
        let mods = root.join("mods");
        let mcs = root.join(".mcs");
        directory(&mods)?;
        directory(&mcs)?;
        Ok((mods, mcs))
    }
}

fn stopped(instance: &InstanceMetadata) -> Result<()> {
    if instance.state != InstanceState::Stopped || instance.pid.is_some() {
        return Err(BridgeArtifactError::NotStopped);
    }
    Ok(())
}
fn safe_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
        && s != "."
        && s != ".."
}
fn basename(s: &str) -> bool {
    safe_token(s) && !s.contains(['/', '\\'])
}
fn digest_string(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn exact_versions(v: &[String]) -> bool {
    !v.is_empty()
        && v.len() <= 256
        && v.iter().enumerate().all(|(i, s)| {
            safe_token(s)
                && s.bytes().next().is_some_and(|b| b.is_ascii_digit())
                && !v[..i].contains(s)
        })
}
fn json<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|e| invalid(e.to_string()))
}
fn reject_symlink_components(path: &Path) -> Result<()> {
    let mut current = PathBuf::new();
    for c in path.components() {
        if matches!(c, Component::ParentDir) {
            return Err(invalid("parent traversal forbidden"));
        }
        current.push(c);
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => return Err(invalid("symlink forbidden")),
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
fn directory(path: &Path) -> Result<()> {
    reject_symlink_components(path)?;
    if !path.try_exists()? {
        fs::create_dir(path)?;
    }
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(invalid("expected real directory"));
    }
    Ok(())
}
fn private_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}
fn bounded_read(path: &Path, max: u64) -> Result<Vec<u8>> {
    reject_symlink_components(path)?;
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() > max {
        return Err(invalid("not a regular bounded file"));
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(invalid("file exceeds size bound"));
    }
    Ok(bytes)
}
fn optional_read(path: &Path, max: u64) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(_) => bounded_read(path, max).map(Some),
    }
}
fn verify(bytes: &[u8], manifest: &BridgeArtifactManifest) -> Result<()> {
    if bytes.len() as u64 != manifest.size
        || format!("{:x}", Sha256::digest(bytes)) != manifest.sha256
    {
        return Err(invalid("digest or size mismatch"));
    }
    Ok(())
}
/// None is an ordinary non-bridge mod; malformed bounded metadata is rejected.
fn jar_identity(bytes: &[u8]) -> Result<Option<String>> {
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| invalid(e.to_string()))?;
    if archive.len() > 16384 {
        return Err(invalid("too many jar entries"));
    }
    reject_duplicate_metadata_entries(bytes, archive.central_directory_start())?;
    let mut identities: [Option<Option<String>>; 4] = [None, None, None, None];
    for index in 0..archive.len() {
        let metadata = archive
            .by_index(index)
            .map_err(|e| invalid(e.to_string()))?;
        let slot = match metadata.name() {
            "META-INF/mods.toml" => 0,
            "META-INF/neoforge.mods.toml" => 1,
            "fabric.mod.json" => 2,
            "mcmod.info" => 3,
            _ => continue,
        };
        if identities[slot].is_some() {
            return Err(invalid("duplicate mod metadata"));
        }
        if metadata.size() > MAX_METADATA {
            return Err(invalid("mod metadata too large"));
        }
        let mut text = String::new();
        metadata.take(MAX_METADATA + 1).read_to_string(&mut text)?;
        if text.len() as u64 > MAX_METADATA {
            return Err(invalid("mod metadata too large"));
        }
        let parsed_id = match slot {
            0 | 1 => toml_identity(&text)?,
            2 => fabric_identity(&text)?,
            3 => mcmod_info_identity(&text)?,
            _ => None,
        };
        identities[slot] = Some(parsed_id);
    }
    let mut active = Vec::new();
    for id_opt in identities.into_iter().flatten() {
        active.push(id_opt);
    }
    if active.is_empty() {
        Ok(None)
    } else if active.windows(2).all(|w| w[0] == w[1]) {
        Ok(active[0].clone())
    } else {
        Err(invalid("conflicting bridge metadata identities"))
    }
}

fn fabric_identity(text: &str) -> Result<Option<String>> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| invalid(e.to_string()))?;
    if value.get("id").and_then(|v| v.as_str()) == Some(BRIDGE_MOD_ID) {
        let version = value.get("version").and_then(|v| v.as_str()).unwrap_or("").to_string();
        Ok(Some(version))
    } else {
        Ok(None)
    }
}

fn mcmod_info_identity(text: &str) -> Result<Option<String>> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| invalid(e.to_string()))?;
    if let Some(array) = value.as_array() {
        for item in array {
            if item.get("modid").and_then(|v| v.as_str()) == Some(BRIDGE_MOD_ID) {
                let version = item.get("version").and_then(|v| v.as_str()).unwrap_or("").to_string();
                return Ok(Some(version));
            }
        }
    }
    Ok(None)
}
// zip 2.x internally deduplicates names, even for by_index. Scan the bounded
// central directory before relying on its name map so hidden duplicates fail.
fn reject_duplicate_metadata_entries(bytes: &[u8], start: u64) -> Result<()> {
    let mut offset = usize::try_from(start).map_err(|_| invalid("invalid ZIP directory offset"))?;
    let mut counts = [0usize; 4];
    let mut entries = 0;
    while bytes.get(offset..offset.saturating_add(4)) == Some(b"PK\x01\x02") {
        entries += 1;
        if entries > 16384 {
            return Err(invalid("too many jar entries"));
        }
        let header = bytes
            .get(offset..offset.saturating_add(46))
            .ok_or_else(|| invalid("truncated ZIP directory"))?;
        let length = |index| u16::from_le_bytes([header[index], header[index + 1]]) as usize;
        let name_len = length(28);
        let name_start = offset + 46;
        let end = name_start
            .checked_add(name_len)
            .and_then(|v| v.checked_add(length(30)))
            .and_then(|v| v.checked_add(length(32)))
            .ok_or_else(|| invalid("ZIP directory overflow"))?;
        if end > bytes.len() {
            return Err(invalid("truncated ZIP directory entry"));
        }
        let name = &bytes[name_start..name_start + name_len];
        let slot = match name {
            b"META-INF/mods.toml" => Some(0),
            b"META-INF/neoforge.mods.toml" => Some(1),
            b"fabric.mod.json" => Some(2),
            b"mcmod.info" => Some(3),
            _ => None,
        };
        if let Some(slot) = slot {
            counts[slot] += 1;
            if counts[slot] > 1 {
                return Err(invalid("duplicate mod metadata"));
            }
        }
        offset = end;
    }
    Ok(())
}
fn toml_identity(text: &str) -> Result<Option<String>> {
    let value: toml::Value = toml::from_str(text).map_err(|e| invalid(e.to_string()))?;
    let mods = value
        .get("mods")
        .and_then(|v| v.as_array())
        .ok_or_else(|| invalid("missing mods table"))?;
    let mut version = None;
    for entry in mods {
        if entry.get("modId").and_then(|v| v.as_str()) == Some(BRIDGE_MOD_ID) {
            if version.is_some() {
                return Err(invalid("duplicate bridge mod identity"));
            }
            version = Some(
                entry
                    .get("version")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| invalid("missing literal mod version"))?
                    .to_string(),
            );
        }
    }
    Ok(version)
}
fn reject_duplicates(mods: &Path) -> Result<()> {
    let mut count = 0;
    for entry in fs::read_dir(mods)? {
        count += 1;
        if count > 4096 {
            return Err(invalid("too many mods"));
        }
        let entry = entry?;
        let path = entry.path();
        if entry.file_name() == MANAGED_JAR {
            continue;
        }
        if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("jar"))
        {
            let bytes = bounded_read(&path, HARD_MAX_JAR)?;
            let suspicious_name = entry
                .file_name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .replace('_', "-")
                .contains("mcs-bridge");
            if suspicious_name || jar_identity(&bytes)?.is_some() {
                return Err(BridgeArtifactError::Conflict(
                    "unmanaged bridge jar in mods".into(),
                ));
            }
        }
    }
    Ok(())
}
fn check_owned(
    instance: &InstanceMetadata,
    receipt: Option<&[u8]>,
    bytes: Option<&[u8]>,
) -> Result<()> {
    match (receipt, bytes) {
        (None, None) => Ok(()),
        (Some(receipt), Some(bytes)) => {
            let receipt: BridgeInstallReceipt = json(receipt)?;
            if receipt.schema != 1
                || receipt.instance_id != instance.id
                || receipt.file != MANAGED_JAR
                || receipt.mod_id != BRIDGE_MOD_ID
                || receipt.protocol != 1
                || !safe_token(&receipt.artifact_id)
                || !digest_string(&receipt.sha256)
                || receipt.size != bytes.len() as u64
                || receipt.sha256 != format!("{:x}", Sha256::digest(bytes))
                || jar_identity(bytes)?.as_deref() != Some(&receipt.bridge_version)
            {
                return Err(BridgeArtifactError::Conflict(
                    "installed bridge differs from receipt".into(),
                ));
            }
            Ok(())
        }
        _ => Err(BridgeArtifactError::Conflict(
            "managed jar and receipt must both exist".into(),
        )),
    }
}
// Cross-manager/process exclusion protects immutable publication. After an
// unclean process exit, an administrator must remove .artifact-operation-lock
// after ensuring no manager is active; never automatically steal a live lock.
struct StoreGuard(PathBuf);
impl StoreGuard {
    fn acquire(root: &Path) -> Result<Self> {
        reject_symlink_components(root)?;
        let path = root.join(".artifact-operation-lock");
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                BridgeArtifactError::Conflict("artifact store operation lock exists".into())
            } else {
                e.into()
            }
        })?;
        Ok(Self(path))
    }
}
impl Drop for StoreGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}
struct Staged(PathBuf);
impl Staged {
    fn new(destination: &Path, bytes: &[u8], readonly: bool) -> Result<Self> {
        reject_symlink_components(destination)?;
        let parent = destination
            .parent()
            .ok_or_else(|| invalid("missing parent"))?;
        let path = parent.join(format!(
            ".bridge-stage-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        let staged = Self(path);
        file.write_all(bytes)?;
        file.sync_all()?;
        if readonly {
            let mut permissions = file.metadata()?.permissions();
            permissions.set_readonly(true);
            file.set_permissions(permissions)?;
        }
        Ok(staged)
    }
    fn commit(self, destination: &Path) -> Result<()> {
        reject_symlink_components(destination)?;
        fs::rename(&self.0, destination)?;
        Ok(())
    }
}
impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn publish_new(path: &Path, bytes: &[u8], readonly: bool) -> Result<()> {
    // StoreGuard serializes publication across manager instances/processes.
    if fs::symlink_metadata(path).is_ok() {
        return Err(BridgeArtifactError::Conflict(
            "immutable destination exists".into(),
        ));
    }
    Staged::new(path, bytes, readonly)?.commit(path)
}
fn restore(path: &Path, bytes: Option<&[u8]>) -> Result<()> {
    match bytes {
        Some(bytes) => Staged::new(path, bytes, false)?.commit(path),
        None => {
            fs::remove_file(path)?;
            Ok(())
        }
    }
}
fn rollback<T>(operation: BridgeArtifactError, restored: Result<()>) -> Result<T> {
    match restored {
        Ok(()) => Err(operation),
        Err(rollback) => Err(BridgeArtifactError::Rollback {
            operation: operation.to_string(),
            rollback: rollback.to_string(),
        }),
    }
}

#[cfg(test)]
#[path = "artifact_tests.rs"]
mod tests;
