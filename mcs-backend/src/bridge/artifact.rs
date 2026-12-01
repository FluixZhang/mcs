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

#[path = "bundle.rs"]
pub mod bundle;
#[path = "install_source.rs"]
mod install_source;
#[path = "relations.rs"]
pub mod relations;
pub use bundle::{
    utc_timestamp_compact, BridgeBundleManifest, BundleEvidence, BundleImportOutcome,
    BundleImportMode, BundleImportReport,
};
pub use relations::{
    EvidenceKind, OptimisticBounds, RankedArtifact, TargetRelationLink, VerifiedTarget,
};
pub use install_source::installation_catalog;

pub const BRIDGE_VALIDATION_NAMESPACE: &str = "bridge_validation";

/// Schema for the `bridge_validation` configuration namespace persisted in `ConfigStore`.
pub fn bridge_validation_config_schema() -> Vec<ConfigFieldDef> {
    vec![
        ConfigFieldDef {
            key: "optimistic_minor_match_default".into(),
            label: "默认启用小版本乐观匹配".into(),
            description: "自动匹配同一小版本系列（如 66.1.0..66.1.9）时默认仅实测首尾边界，边界一致则将中间补丁版本乐观标记为兼容。".into(),
            field_type: ConfigFieldType::Boolean,
            default_value: ConfigValue::Boolean(true),
            requires_restart: false,
            group: "自动匹配策略".into(),
        },
        ConfigFieldDef {
            key: "stop_on_unmatched_default".into(),
            label: "遇未匹配默认停止当前线路".into(),
            description: "目录级自动匹配遇到首个无匹配桥接包的加载器版本时，默认停止当前线路的继续探测。".into(),
            field_type: ConfigFieldType::Boolean,
            default_value: ConfigValue::Boolean(true),
            requires_restart: false,
            group: "自动匹配策略".into(),
        },
        ConfigFieldDef {
            key: "seed_cleanup_policy".into(),
            label: "验证种子清理策略".into(),
            description: "控制验证生成的服务端测试种子保留策略：after_target（单目标完成后清理）、after_job（整批任务完成后清理）、retain（保留复用）。公共依赖仍缓存在基础缓存中。".into(),
            field_type: ConfigFieldType::Enum {
                options: vec![
                    "after_target".into(),
                    "after_job".into(),
                    "retain".into(),
                ],
            },
            default_value: ConfigValue::String("after_target".into()),
            requires_restart: false,
            group: "存储与清理".into(),
        },
        ConfigFieldDef {
            key: "retain_failed_work_dir".into(),
            label: "失败时保留临时测试实例".into(),
            description: "开启后，实测失败的临时服务端目录将被保留以供排障（受保留上限控制）。".into(),
            field_type: ConfigFieldType::Boolean,
            default_value: ConfigValue::Boolean(false),
            requires_restart: false,
            group: "存储与清理".into(),
        },
        ConfigFieldDef {
            key: "max_retained_work_dirs".into(),
            label: "失败测试实例保留上限".into(),
            description: "开启失败保留时最多保留的临时测试目录数量（0..=50），超出后按时间顺序淘汰旧目录。".into(),
            field_type: ConfigFieldType::Integer {
                min: Some(0),
                max: Some(50),
            },
            default_value: ConfigValue::Integer(5),
            requires_restart: false,
            group: "存储与清理".into(),
        },
        ConfigFieldDef {
            key: "max_retained_seeds".into(),
            label: "种子目录保留上限".into(),
            description: "清理策略为 retain 时最多保留的验证种子数量（0 表示不限，最大 500）。".into(),
            field_type: ConfigFieldType::Integer {
                min: Some(0),
                max: Some(500),
            },
            default_value: ConfigValue::Integer(0),
            requires_restart: false,
            group: "存储与清理".into(),
        },
        ConfigFieldDef {
            key: "default_max_candidates".into(),
            label: "单目标默认最大候选数".into(),
            description: "自动匹配每个目标版本默认最多尝试验证的候选 Bridge 制品数量（1..=10）。".into(),
            field_type: ConfigFieldType::Integer {
                min: Some(1),
                max: Some(10),
            },
            default_value: ConfigValue::Integer(2),
            requires_restart: false,
            group: "自动匹配策略".into(),
        },
    ]
}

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

/// Schema 1 accepts either exact dotted versions or a small comparator
/// expression per entry: a whitespace-separated conjunction of `>=X`, `>X`,
/// `<=X`, `<X`, `=X` and bare `X` comparators over dotted numeric versions.
/// No OR, wildcards or pre-release suffixes.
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
        Self::new("/data/bridge-artifacts")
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
                description: "Private immutable artifact store outside instance roots. Derived from the service data root.".into(),
                field_type: ConfigFieldType::Path,
                default_value: ConfigValue::String(defaults.store_dir.to_string_lossy().into_owned()),
                requires_restart: true, group: "Bridge artifacts".into(),
            },
            ConfigFieldDef {
                key: "max_jar_bytes".into(), label: "Bridge JAR 大小上限".into(),
                description: "制品库读取和校验 Bridge JAR 的大小上限，新服务进程和使用数据目录的导入命令生效。".into(),
                field_type: ConfigFieldType::Integer { min: Some(1), max: Some(HARD_MAX_JAR as i64) },
                default_value: ConfigValue::Integer(defaults.max_jar_bytes as i64),
                requires_restart: true, group: "Bridge artifacts".into(),
            },
        ]
    }
    /// Caller registers Self::schema() under Self::NAMESPACE during startup.
    /// Errors propagate instead of silently bypassing configured governance.
    pub async fn from_store(store: &dyn ConfigStore, data_root: &Path) -> std::result::Result<Self, ConfigError> {
        // Older files can contain store_dir. It is not a source of filesystem authority.
        let limit = store.get(Self::NAMESPACE, "max_jar_bytes").await?;
        let limit = limit
            .as_u64()
            .filter(|v| *v > 0 && *v <= HARD_MAX_JAR)
            .ok_or_else(|| ConfigError::ValidationError {
                key: "max_jar_bytes".into(),
                reason: "expected integer in 1..=134217728".into(),
            })?;
        Ok(Self {
            store_dir: data_root.join("bridge-artifacts"),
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
// Schema 2 carries the same bounded declarations as schema 1, but they are
// validation hints only. Older managers reject schema 2 instead of installing it.
impl BridgeArtifactManifest {
    pub fn validation_only(&self) -> bool { matches!(self.schema, 2 | 4) }

    /// Schema 4 permits trials on any concrete build in the adapter's exact
    /// runtime profile. It is never itself proof of install compatibility.
    pub(crate) fn wildcard_trial(&self) -> bool { self.schema == 4 }

    pub(crate) fn trial_target(&self, mc: &str, build: &str) -> bool {
        self.mc_versions.iter().any(|v| v == mc) && safe_token(build)
    }

    /// Schema 3 is an installable declaration, not a validation result. Its
    /// exact MC list and bounded loader intervals are the packager's family
    /// envelope. Use disjoint intervals for holes (e.g. known-bad builds).
    fn optimistic(&self) -> bool {
        self.schema == 3
    }

    pub fn is_compatible(&self, target: &BridgeCompatibility) -> bool {
        if !self.runtime_compatible(target) {
            return false;
        }
        if self.wildcard_trial() {
            return self.trial_target(&target.mc_version, &target.loader_version);
        }
        if self.optimistic() {
            // Never select the known Forge shutdown failure, even if a future
            // range accidentally spans it. The MC list is exact, not numeric equality.
            return self.mc_versions.contains(&target.mc_version)
                && !(self.loader == "forge"
                    && target.mc_version == "1.21.9"
                    && target.loader_version == "59.0.5")
                && self.matches_optimistic_build(&target.loader_version);
        }
        matches_version(&self.mc_versions, &target.mc_version, compare_releases)
            && matches_version(
                &self.loader_versions,
                &target.loader_version,
                loader_comparison(&self.loader),
            )
    }
    fn matches_optimistic_build(&self, build: &str) -> bool {
        // A qualified coordinate is an opaque pin, never an ordered range
        // point. In particular Maven's beta/beta.0 equivalence does not apply.
        if !canonical_build(build) {
            return self.loader == "neoforge"
                && qualified_neo_pin(build)
                && self.loader_versions.iter().any(|spec| spec == build);
        }
        self.loader_versions.iter().any(|spec| {
            let Some(first) = spec.split_whitespace().next() else {
                return false;
            };
            split_comparator(first).1.split('.').count() == build.split('.').count()
                && matches_version(std::slice::from_ref(spec), build, compare_releases)
        })
    }
    fn runtime_compatible(&self, target: &BridgeCompatibility) -> bool {
        let target_loader_str = match target.loader {
            ModLoaderType::NeoForge => "neoforge",
            ModLoaderType::Forge => "forge",
            ModLoaderType::Fabric => "fabric",
            _ => return false,
        };
        matches!(self.schema, 1..=4)
            && self.loader == target_loader_str
            && self.protocol == 1
            && target.protocol == self.protocol
            // The declared Java major is the version the artifact was compiled for. Compiled
            // bytecode runs on that JVM and any newer one, so a Java 17 bridge is valid on a
            // Java 21/25 instance; a Java-8-only server still rejects a newer artifact.
            && self.java_major <= target.java_major
            // Candidate evidence and optimistic declarations are profile-specific.
            && (self.schema == 1 || self.java_major == target.java_major)
    }
    /// Read-only release verification used by import and offline rollback preparation.
    pub fn verify_release(&self, bytes: &[u8]) -> Result<()> {
        verify(bytes, self)?;
        let metadata = jar_identity(bytes)?.ok_or_else(|| invalid("missing bridge mod identity"))?;
        if metadata != self.bridge_version { return Err(invalid("bridge version mismatch")); }
        Ok(())
    }
    pub fn validate(&self, max: u64) -> Result<()> {
        if !matches!(self.schema, 1..=4)
            || (self.wildcard_trial() && (!self.mc_versions.iter().all(|v| canonical_build(v))
                || self.loader_versions != ["*"]))
            || (self.optimistic() && (!self.mc_versions.iter().all(|v| canonical_build(v))
                || !self.loader_versions.iter().all(|v| bounded_family(v)
                    || (self.loader == "neoforge" && qualified_neo_pin(v)))))
            || self.protocol != 1
            || !matches!(self.loader.as_str(), "neoforge" | "forge" | "fabric")
            || !matches!(self.java_major, 8 | 17 | 21 | 25)
            || !safe_token(&self.artifact_id)
            || !safe_token(&self.bridge_version)
            || !basename(&self.file)
            || !self.file.ends_with(".jar")
            || !digest_string(&self.sha256)
            || self.size == 0
            || self.size > max
            || !version_specs(&self.mc_versions, compare_releases)
            || (!self.wildcard_trial() && !version_specs(&self.loader_versions, loader_comparison(&self.loader)))
        {
            return Err(invalid(
                "unsupported manifest or invalid bounded version fields",
            ));
        }
        Ok(())
    }
}
/// A start during upgrade review may verify a bridge, but must not repair it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BridgeWritePolicy { Allow, VerifyOnly }
pub(crate) enum SelectionCheck<'a> { Automatic(&'a BridgeCompatibility), Manual(&'a BridgeCompatibility) }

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
    /// Read an optional, already provisioned private inventory. Unlike `new`,
    /// this never creates directories or adjusts permissions. Take the ordinary
    /// store operation lock during listing so an external CLI import is safe.
    pub(crate) fn list_existing(config: BridgeArtifactConfig) -> Result<Vec<BridgeArtifactManifest>> {
        Self::existing(config)?.map(|manager| manager.list()).transpose().map(Option::unwrap_or_default)
    }
    pub(crate) fn existing(config: BridgeArtifactConfig) -> Result<Option<Self>> {
        use std::os::unix::fs::PermissionsExt;
        reject_symlink_components(&config.store_dir)?;
        if !config.store_dir.try_exists()? { return Ok(None); }
        if config.max_jar_bytes == 0 || config.max_jar_bytes > HARD_MAX_JAR {
            return Err(invalid("invalid inventory size limit"));
        }
        for path in [config.store_dir.clone(), config.store_dir.join("objects"), config.store_dir.join("manifests")] {
            let meta = fs::symlink_metadata(&path)?;
            if !meta.is_dir() || meta.permissions().mode() & 0o022 != 0 {
                return Err(invalid("expected protected private store directory"));
            }
        }
        Ok(Some(Self { config, lock: Mutex::new(()) }))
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
        manifest.verify_release(&bytes)?;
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
            // An alias must not turn the same quarantined bytes into a release
            // (or create a misleading candidate for already automatic bytes).
            if self.list_locked()?.iter().any(|m| m.sha256 == manifest.sha256
                && (m.schema != manifest.schema || ((manifest.optimistic() || manifest.wildcard_trial()) && m.artifact_id != manifest.artifact_id))) {
                return Err(BridgeArtifactError::Conflict("digest already bound to a different installation policy".into()));
            }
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
    /// Read-only exact-id check before an offline upgrade creates its backup.
    /// Installation repeats the gate under the same lock as the write.
    pub fn check_installable(&self, id: &str, target: &BridgeCompatibility) -> Result<()> {
        let _lock = self.lock.lock().map_err(|_| invalid("manager lock poisoned"))?;
        let _guard = StoreGuard::acquire(&self.config.store_dir)?;
        let m: BridgeArtifactManifest = json(&bounded_read(&self.manifest_path(id)?, MAX_MANIFEST)?)?;
        m.validate(self.config.max_jar_bytes)?;
        if m.artifact_id != id || !self.auto_compatible(&m, target)? {
            return Err(BridgeArtifactError::Incompatible);
        }
        Ok(())
    }
    /// Reject ambiguity instead of guessing among overlapping ranges.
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
            if self.auto_compatible(&manifest, target)? {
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
    /// Prefer exact direct validation evidence, then optimistic boundary-inferred
    /// evidence, then manifest declarations. A merely unverified validation candidate
    /// is never automatically installed.
    pub fn select_preferred(&self, target: &BridgeCompatibility) -> Result<BridgeArtifactManifest> {
        self.select_preferred_ranked(target).map(|r| r.manifest)
    }

    pub(crate) fn select_preferred_ranked(
        &self,
        target: &BridgeCompatibility,
    ) -> Result<RankedArtifact> {
        let ranked = self.recommendations(target)?;
        let mut eligible = ranked.into_iter().filter(|r| r.automatic());
        let first = eligible.next().ok_or(BridgeArtifactError::Incompatible)?;
        if !first.verified
            && !first.optimistic_verified
            && eligible.next().is_some_and(|r| {
                !r.verified
                    && !r.optimistic_verified
                    && compare_bridge_versions(&r.manifest.bridge_version, &first.manifest.bridge_version)
                        .is_eq()
            })
        {
            return Err(BridgeArtifactError::Conflict(
                "multiple compatible artifacts; select artifact_id explicitly".into(),
            ));
        }
        Ok(first)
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
        if crate::instance::manager::bridge_mc_version(instance)
            .map_err(|_| BridgeArtifactError::Incompatible)? != target.mc_version
            || instance.loader != Some(target.loader)
        {
            return Err(BridgeArtifactError::Incompatible);
        }
        let manifest: BridgeArtifactManifest = json(&bounded_read(
            &self.manifest_path(artifact_id)?,
            MAX_MANIFEST,
        )?)?;
        manifest.validate(self.config.max_jar_bytes)?;
        if manifest.artifact_id != artifact_id || !self.auto_compatible(&manifest, target)? {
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
    /// Install an explicitly chosen artifact by `artifact_id` when the user manually
    /// selects or replaces the bridge from the UI (for example when `loader_version`
    /// is missing from the modpack metadata or when overriding range matching).
    /// Still enforces stopped state, same mod loader family, JVM bytecode major, and
    /// full CAS / receipt integrity.
    pub fn install_selected(
        &self,
        instance: &InstanceMetadata,
        artifact_id: &str,
        java_major: u32,
    ) -> Result<BridgeInstallReceipt> {
        self.selected_with_policy(instance, artifact_id, java_major, BridgeWritePolicy::Allow, None)
    }

    pub(crate) fn selected_with_policy(
        &self, instance: &InstanceMetadata, artifact_id: &str, java_major: u32, policy: BridgeWritePolicy,
        check: Option<SelectionCheck<'_>>,
    ) -> Result<BridgeInstallReceipt> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _store_guard = StoreGuard::acquire(&self.config.store_dir)?;
        stopped(instance)?;
        let expected_loader = match instance.loader {
            Some(ModLoaderType::NeoForge) => "neoforge",
            Some(ModLoaderType::Forge) => "forge",
            Some(ModLoaderType::Fabric) => "fabric",
            _ => return Err(BridgeArtifactError::Incompatible),
        };
        let manifest: BridgeArtifactManifest = json(&bounded_read(
            &self.manifest_path(artifact_id)?,
            MAX_MANIFEST,
        )?)?;
        manifest.validate(self.config.max_jar_bytes)?;
        if manifest.artifact_id != artifact_id
            || manifest.loader != expected_loader
            || manifest.java_major > java_major
            || match check {
                Some(SelectionCheck::Automatic(t)) => !self.auto_compatible(&manifest, t)?,
                Some(SelectionCheck::Manual(t)) if manifest.schema != 1 => !self.auto_compatible(&manifest, t)?,
                None => manifest.schema != 1,
                _ => false,
            }
        {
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
        let (mods, mcs) = self.instance_paths_policy(instance, policy)?;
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
        if policy == BridgeWritePolicy::VerifyOnly {
            return Err(BridgeArtifactError::Conflict("Bridge 需要修复，请先结束模组升级".into()));
        }
        let staged_jar = Staged::new(&jar, &bytes, false)?;
        let staged_receipt = Staged::new(&receipt_path, &encoded, false)?;
        staged_jar.commit(&jar)?;
        if let Err(error) = staged_receipt.commit(&receipt_path) {
            return rollback(error, restore(&jar, old_jar.as_deref()));
        }
        Ok(receipt)
    }

    /// Read-only inspection of the on-disk `.mcs/bridge-install.json` and
    /// `mods/mcs-bridge-companion.jar` pair so bridge installation status survives
    /// backend restarts.
    pub fn inspect_installed(
        &self,
        instance: &InstanceMetadata,
    ) -> Result<Option<BridgeInstallReceipt>> {
        reject_symlink_components(&instance.instance_dir)?;
        if !instance.instance_dir.is_dir() {
            return Ok(None);
        }
        let root = fs::canonicalize(&instance.instance_dir)?;
        let jar = root.join("mods").join(MANAGED_JAR);
        let receipt_path = root.join(".mcs").join(RECEIPT);
        reject_symlink_components(&jar)?;
        reject_symlink_components(&receipt_path)?;
        let Some(receipt_bytes) = optional_read(&receipt_path, MAX_MANIFEST)? else {
            return Ok(None);
        };
        let Some(jar_bytes) = optional_read(&jar, self.config.max_jar_bytes)? else {
            return Ok(None);
        };
        check_owned(instance, Some(&receipt_bytes), Some(&jar_bytes))?;
        let receipt: BridgeInstallReceipt = json(&receipt_bytes)?;
        Ok(Some(receipt))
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
    /// List every valid manifest in the store, sorted deterministically.
    ///
    /// Bounded exactly like [`Self::select`] (4096 manifests, [`MAX_MANIFEST`]
    /// bytes each). A manifest that cannot be read or fails validation is
    /// skipped with a warning rather than failing the whole listing, so a single
    /// corrupt file never hides the healthy artifacts. Read-only: nothing is
    /// mutated. Order is loader, then newest `bridge_version`, then
    /// `artifact_id` so the API projection is stable across directory order.
    pub fn list(&self) -> Result<Vec<BridgeArtifactManifest>> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _store_guard = StoreGuard::acquire(&self.config.store_dir)?;
        self.list_locked()
    }
    fn list_locked(&self) -> Result<Vec<BridgeArtifactManifest>> {
        let mut manifests = Vec::new();
        let mut count = 0;
        for entry in fs::read_dir(self.config.store_dir.join("manifests"))? {
            count += 1;
            if count > 4096 {
                return Err(invalid("too many artifact manifests"));
            }
            let entry = entry?;
            match bounded_read(&entry.path(), MAX_MANIFEST)
                .and_then(|bytes| json::<BridgeArtifactManifest>(&bytes))
                .and_then(|manifest| {
                    manifest.validate(self.config.max_jar_bytes)?;
                    Ok(manifest)
                }) {
                Ok(manifest) => manifests.push(manifest),
                Err(error) => {
                    tracing::warn!(%error, path = %entry.path().display(), "Skipping unreadable or invalid bridge manifest");
                }
            }
        }
        // Descending version: compare `right` against `left`, so the higher
        // version sorts first; ties fall through to the artifact id.
        manifests.sort_by(|left, right| {
            left.loader
                .cmp(&right.loader)
                .then_with(|| compare_bridge_versions(&right.bridge_version, &left.bridge_version))
                .then_with(|| left.artifact_id.cmp(&right.artifact_id))
        });
        Ok(manifests)
    }
    /// Remove one manifest and, when it was the last reference, its CAS object.
    ///
    /// Runs under the manager lock and store guard. `artifact_id` must satisfy
    /// the same [`safe_token`] rule manifest validation uses, so a path, `..` or
    /// an empty id is rejected and never resolved. Idempotent: a second call
    /// reports `false`. Never follows symlinks and never removes anything outside
    /// the store directory.
    ///
    /// Removing a manifest does **not** break an already-installed instance:
    /// install copies the jar into the instance's `mods` directory, so removal
    /// only prevents *future* selection of this artifact.
    pub fn remove(&self, artifact_id: &str) -> Result<bool> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| invalid("manager lock poisoned"))?;
        let _store_guard = StoreGuard::acquire(&self.config.store_dir)?;
        // `manifest_path` enforces `safe_token`, so this never accepts a path.
        let path = self.manifest_path(artifact_id)?;
        let Some(bytes) = optional_read(&path, MAX_MANIFEST)? else {
            return Ok(false);
        };
        // Fail closed: detach every edge before the id can ever be reused.
        self.forget_relations(artifact_id)?;
        // Drop the manifest first: a crash can then only leave an unreferenced
        // CAS object, never a manifest whose object is already gone.
        fs::remove_file(&path)?;
        let sha256 = match json::<BridgeArtifactManifest>(&bytes) {
            Ok(manifest) if digest_string(&manifest.sha256) => Some(manifest.sha256),
            Ok(_) => None,
            Err(error) => {
                tracing::warn!(%error, artifact_id, "Removed an unparseable bridge manifest; CAS object retained");
                None
            }
        };
        if let Some(sha256) = sha256 {
            if !self.sha_referenced(&sha256, artifact_id)? {
                // `sha256` is validated lowercase hex, so the path stays inside
                // `objects/`; `remove_file` never follows a planted symlink.
                match fs::remove_file(self.object_path(&sha256)) {
                    Ok(()) => (),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Ok(true)
    }
    /// Whether any manifest other than `exclude_id` still references `sha256`.
    /// Unreadable entries are skipped, exactly like [`Self::list`].
    fn sha_referenced(&self, sha256: &str, exclude_id: &str) -> Result<bool> {
        let mut count = 0;
        for entry in fs::read_dir(self.config.store_dir.join("manifests"))? {
            count += 1;
            if count > 4096 {
                return Err(invalid("too many artifact manifests"));
            }
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
                continue;
            };
            if id == exclude_id || !safe_token(id) {
                continue;
            }
            let Ok(bytes) = bounded_read(&entry.path(), MAX_MANIFEST) else {
                continue;
            };
            if json::<BridgeArtifactManifest>(&bytes)
                .map(|manifest| manifest.sha256 == sha256)
                .unwrap_or(false)
            {
                return Ok(true);
            }
        }
        Ok(false)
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
        self.instance_paths_policy(instance, BridgeWritePolicy::Allow)
    }
    fn instance_paths_policy(&self, instance: &InstanceMetadata, policy: BridgeWritePolicy) -> Result<(PathBuf, PathBuf)> {
        reject_symlink_components(&instance.instance_dir)?;
        let root = fs::canonicalize(&instance.instance_dir)?;
        if root.starts_with(&self.config.store_dir) || self.config.store_dir.starts_with(&root) {
            return Err(invalid("CAS and instance roots must be disjoint"));
        }
        let mods = root.join("mods");
        let mcs = root.join(".mcs");
        if policy == BridgeWritePolicy::Allow {
            directory(&mods)?;
            directory(&mcs)?;
        } else {
            for path in [&mods, &mcs] {
                reject_symlink_components(path)?;
                if !fs::symlink_metadata(path)?.is_dir() { return Err(invalid("expected existing bridge directory")); }
            }
        }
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
/// The exact id rule manifest validation uses ([`safe_token`]). Exposed so the
/// API layer can reject an unsafe artifact id with a `400` before it reaches the
/// store, without duplicating the token grammar.
pub fn safe_artifact_id(id: &str) -> bool {
    safe_token(id)
}
fn basename(s: &str) -> bool {
    safe_token(s) && !s.contains(['/', '\\'])
}
fn digest_string(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
/// Historical Forge published branch labels after a dash on its legacy builds
/// (e.g. 10.13.3.1389-1710ls and 10.13.4.1614-1.7.10). Keep numeric-core
/// matching there, not on Minecraft releases, Fabric, or modern Forge.
fn parse_forge_build(version: &str) -> Option<Vec<u64>> {
    let version = version.trim();
    let Some((core, branch)) = version.split_once('-') else { return parse_bridge_version(version); };
    let core = parse_bridge_version(core)?;
    // Forge through MC 1.12.2 (14.23.x) used these decorated coordinates.
    if core[0] > 14 || branch.is_empty() || !branch.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.') {
        return None;
    }
    Some(core)
}
/// Compare dotted numeric versions segment by segment. A missing segment counts
/// as `0`, so `1.20` compares equal to `1.20.0`.
fn compare_dotted(a: &[u64], b: &[u64]) -> std::cmp::Ordering {
    for index in 0..a.len().max(b.len()) {
        let left = a.get(index).copied().unwrap_or(0);
        let right = b.get(index).copied().unwrap_or(0);
        match left.cmp(&right) {
            std::cmp::Ordering::Equal => continue,
            other => return other,
        }
    }
    std::cmp::Ordering::Equal
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Comparator {
    Ge,
    Gt,
    Le,
    Lt,
    Eq,
}
impl Comparator {
    fn matches(self, ordering: std::cmp::Ordering) -> bool {
        match self {
            Comparator::Ge => ordering != std::cmp::Ordering::Less,
            Comparator::Gt => ordering == std::cmp::Ordering::Greater,
            Comparator::Le => ordering != std::cmp::Ordering::Greater,
            Comparator::Lt => ordering == std::cmp::Ordering::Less,
            Comparator::Eq => ordering == std::cmp::Ordering::Equal,
        }
    }
}
/// Parse one comparator token (`>=X`, `>X`, `<=X`, `<X`, `=X` or bare `X`) with
/// `X` a dotted numeric version. The longest operator wins, so `>=` and `<=`
/// are recognised before `>` and `<`.
fn split_comparator(token: &str) -> (Comparator, &str) {
    if let Some(rest) = token.strip_prefix(">=") {
        (Comparator::Ge, rest)
    } else if let Some(rest) = token.strip_prefix("<=") {
        (Comparator::Le, rest)
    } else if let Some(rest) = token.strip_prefix('>') {
        (Comparator::Gt, rest)
    } else if let Some(rest) = token.strip_prefix('<') {
        (Comparator::Lt, rest)
    } else if let Some(rest) = token.strip_prefix('=') {
        (Comparator::Eq, rest)
    } else {
        (Comparator::Eq, token)
    }
}
type VersionComparison = fn(&str, &str) -> Option<std::cmp::Ordering>;

fn compare_releases(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    Some(compare_dotted(&parse_bridge_version(a.trim())?, &parse_bridge_version(b.trim())?))
}

fn loader_comparison(loader: &str) -> VersionComparison {
    match loader {
        "neoforge" => crate::modmeta::compare_neoforge_loader_versions,
        "forge" => |a, b| Some(compare_dotted(&parse_forge_build(a)?, &parse_forge_build(b)?)),
        _ => compare_releases,
    }
}

// Optimistic declarations concern stable, concrete loader builds, never
// snapshots, qualification guesses, missing facts, or an open-ended range.
fn canonical_build(s: &str) -> bool {
    s.len() <= 64
        && s.split('.').all(|p| {
            !p.is_empty()
                && (p == "0" || !p.starts_with('0'))
                && p.bytes().all(|b| b.is_ascii_digit())
                && p.parse::<u64>().is_ok()
        })
}
/// Bare descriptor pin only: no comparator, whitespace, snapshot metadata or
/// range expression; the optional milestone must be a single canonical number.
fn qualified_neo_pin(pin: &str) -> bool {
    let Some((core, qualifier)) = pin.split_once('-') else {
        return false;
    };
    let (stage, milestone) = qualifier.split_once('.').unwrap_or((qualifier, "0"));
    pin.len() <= 64
        && canonical_build(core)
        && matches!(stage, "alpha" | "beta" | "rc")
        && !milestone.contains('.')
        && canonical_build(milestone)
}
fn bounded_family(spec: &str) -> bool {
    let mut terms = spec.split_whitespace().map(split_comparator);
    match (terms.next(), terms.next(), terms.next()) {
        (Some((Comparator::Eq, pin)), None, None) => canonical_build(pin),
        (Some((Comparator::Ge, low)), Some((Comparator::Lt | Comparator::Le, high)), None) => {
            canonical_build(low)
                && canonical_build(high)
                && low.split('.').count() == high.split('.').count()
                && compare_releases(low, high).is_some_and(|ord| ord.is_lt())
        }
        _ => false,
    }
}
/// A version spec is a non-empty whitespace-separated conjunction of valid
/// comparators. Empty input, trailing/leading operators, non-numeric segments,
/// unknown operators, `||`, `*` and spaces inside a version are rejected.
fn version_spec(spec: &str, compare: VersionComparison) -> bool {
    if spec.len() > 128 {
        return false;
    }
    let mut tokens = spec.split_whitespace().peekable();
    if tokens.peek().is_none() {
        return false;
    }
    tokens.all(|token| {
        let (_, bound) = split_comparator(token);
        compare(bound, bound).is_some()
    })
}
/// Bounded, duplicate-free list of version specs, each either an exact dotted
/// version or a comparator expression (see [`version_spec`]).
fn version_specs(v: &[String], compare: VersionComparison) -> bool {
    !v.is_empty()
        && v.len() <= 256
        && v.iter()
            .enumerate()
            .all(|(i, s)| version_spec(s, compare) && !v[..i].contains(s))
}
/// Whether any spec entry matches `target`. A bare exact entry is equality; a
/// comparator entry must have every conjunction term satisfied.
fn matches_version(specs: &[String], target: &str, compare: VersionComparison) -> bool {
    specs.iter().any(|spec| {
        let mut tokens = spec.split_whitespace().peekable();
        if tokens.peek().is_none() {
            return false;
        }
        tokens.all(|token| {
            let (comparator, bound) = split_comparator(token);
            compare(target, bound).is_some_and(|order| comparator.matches(order))
        })
    })
}
/// Parse a bridge version into comparable dotted numeric segments. A single
/// leading `v` is accepted; anything else (empty, non-numeric, or a trailing
/// dot) is rejected so ordering is never guessed.
fn parse_bridge_version(version: &str) -> Option<Vec<u64>> {
    let digits = version.strip_prefix('v').unwrap_or(version);
    if digits.is_empty() {
        return None;
    }
    let mut segments = Vec::new();
    for segment in digits.split('.') {
        if segment.is_empty() || !segment.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        segments.push(segment.parse::<u64>().ok()?);
    }
    Some(segments)
}
/// Order two bridge versions ascending. Both are parsed as dotted numeric
/// segments when possible (a single leading `v` is allowed); otherwise the raw
/// strings are compared so the order stays total and deterministic even for a
/// syntactically odd but valid `safe_token` version.
pub(crate) fn compare_bridge_versions(a: &str, b: &str) -> std::cmp::Ordering {
    match (parse_bridge_version(a), parse_bridge_version(b)) {
        (Some(a), Some(b)) => compare_dotted(&a, &b),
        _ => a.cmp(b),
    }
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
            // An oversized/unreadable jar cannot be a managed bridge jar; skip it.
            let Ok(bytes) = bounded_read(&path, HARD_MAX_JAR) else { continue; };
            let suspicious_name = entry
                .file_name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .replace('_', "-")
                .contains("mcs-bridge");
            // Only a POSITIVELY identified bridge mod conflicts. A jar we cannot parse
            // (odd/legacy/corrupt) is simply not the bridge, and must not fail the install
            // of an otherwise valid, stopped instance.
            let is_bridge = jar_identity(&bytes).ok().flatten().is_some();
            if suspicious_name || is_bridge {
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
// Keep a stable inode: unlinking a locked file lets another process lock a
// replacement while the original owner is still publishing. The OS releases the
// advisory lock on exit (including SIGKILL), so resumed jobs need no cleanup.
struct StoreGuard { file: fs::File }
impl StoreGuard {
    fn acquire(root: &Path) -> Result<Self> {
        let path = root.join(".artifact-operation-lock");
        reject_symlink_components(&path)?;
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(&path)?;
        if !file.metadata()?.is_file() {
            return Err(invalid("invalid artifact store lock file"));
        }
        file.try_lock().map_err(|e| match e {
            std::fs::TryLockError::WouldBlock => BridgeArtifactError::Conflict("artifact store is busy".into()),
            std::fs::TryLockError::Error(err) => err.into(),
        })?;
        Ok(Self { file })
    }
}
impl Drop for StoreGuard {
    fn drop(&mut self) {
        // A concurrent fork can briefly inherit the open file description before
        // exec closes its descriptor. Unlock explicitly at the end of our scope.
        let _ = self.file.unlock();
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
