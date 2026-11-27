use super::*;

// ---------------------------------------------------------------------------
// Response shapes
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Clone, Default, PartialEq, Eq)]
pub(super) struct Counts {
    pub(super) total: usize,
    pub(super) enabled: usize,
    pub(super) disabled_user: usize,
    pub(super) disabled_platform: usize,
    pub(super) incompatible: usize,
    pub(super) missing_deps: usize,
    pub(super) disabled_deps: usize,
    pub(super) version_mismatch_deps: usize,
    pub(super) conflicts: usize,
    pub(super) duplicate: usize,
    pub(super) unparsed: usize,
}

#[derive(Debug, Serialize, Clone)]
pub(super) struct DependencyEntry {
    pub(super) mod_id: String,
    pub(super) kind: &'static str,
    pub(super) satisfied: bool,
    pub(super) version_range: Option<String>,
    pub(super) satisfied_by: Option<String>,
    /// `satisfied` | `missing` | `disabled` | `release_id_mismatch` | `conflict` |
    /// `no_problem`. Only verified platform declarations produce entries.
    pub(super) status: &'static str,
    /// Short Chinese label for `status` (never contains trailing punctuation).
    pub(super) status_label: &'static str,
    /// The jar that was found to provide/reference this dependency, when any.
    pub(super) provider_file: Option<String>,
    pub(super) provider_version: Option<String>,
    /// Whether the found provider is enabled; `null` when nothing was found.
    pub(super) provider_enabled: Option<bool>,
}

#[derive(Debug, Serialize, Clone)]
pub(super) struct ModEntry {
    pub(super) file: String,
    pub(super) path: String,
    pub(super) size: u64,
    pub(super) modified_ms: i64,
    pub(super) sha256: String,
    pub(super) hashes: Hashes,
    pub(super) enabled: bool,
    pub(super) disabled_reason: Option<&'static str>,
    pub(super) disabled_reason_label: Option<&'static str>,
    pub(super) disabled_by: Option<&'static str>,
    pub(super) disabled_detail: Option<String>,
    pub(super) disabled_at_ms: Option<u64>,
    pub(super) mod_id: Option<String>,
    pub(super) name: Option<String>,
    pub(super) version: Option<String>,
    pub(super) authors: Vec<String>,
    pub(super) description: Option<String>,
    pub(super) environment: Option<&'static str>,
    pub(super) source: &'static str,
    pub(super) pack_project_id: Option<u64>,
    pub(super) pack_file_id: Option<u64>,
    pub(super) dependencies: Vec<DependencyEntry>,
    pub(super) mc_range: Option<String>,
    pub(super) loader_range: Option<String>,
    pub(super) compatible: bool,
    pub(super) metadata_assessment: crate::mod_platform::EffectiveMetadata,
    pub(super) dependency_graphs: Vec<crate::platform_dependencies::Graph>,
    pub(super) incompatible_reason: Option<String>,
    pub(super) duplicate_of: Option<String>,
    pub(super) parse_error: Option<String>,
    pub(super) is_bridge: bool,
    pub(super) deletable: bool,
    pub(super) toggleable: bool,
    // Provider enrichment & associations.
    pub(super) platforms: Vec<PlatformAssociation>,
    pub(super) preferred_provider: Option<String>,
    pub(super) icon_url: Option<String>,
    pub(super) provider: Option<String>,
    pub(super) provider_mod_id: Option<String>,
    pub(super) provider_file_id: Option<String>,
    pub(super) provider_url: Option<String>,
    pub(super) provider_title: Option<String>,
    pub(super) provider_author: Option<String>,
    pub(super) provider_summary: Option<String>,
    pub(super) downloads: Option<u64>,
    pub(super) categories: Vec<String>,
    pub(super) provider_updated_ms: Option<u64>,
    pub(super) provider_checked_ms: Option<u64>,
}

// ---------------------------------------------------------------------------
// Persisted per-file state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ModStateRecord {
    pub(super) by: String,
    pub(super) reason: String,
    #[serde(default)]
    pub(super) detail: Option<String>,
    #[serde(default)]
    pub(super) at_ms: Option<u64>,
}

pub(super) type ModsStateFile = BTreeMap<String, ModStateRecord>;

// ---------------------------------------------------------------------------
// Context
// ---------------------------------------------------------------------------

/// Why a write to this instance's `mods/` directory must be refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WriteRefusal {
    /// The instance is live or mid-transition (`Starting`/`Running`/`Stopping`).
    Live(InstanceState),
    /// `Crashed` with unknown process ownership, so an old JVM may still be
    /// reading the directory; the operator must recover (confirm stopped) first.
    RecoveryRequired,
}

#[derive(Debug, Clone)]
pub(super) struct ModsContext {
    pub(super) id: String,
    pub(super) dir: PathBuf,
    pub(super) mc_version: String,
    pub(super) loader: Option<ModLoaderType>,
    pub(super) loader_version: Option<String>,
    pub(super) java_version: Option<String>,
    pub(super) state: InstanceState,
    pub(super) recovery_required: bool,
    pub(super) has_pack_provenance: bool,
}

impl ModsContext {
    pub(super) fn mods_dir(&self) -> PathBuf {
        self.dir.join("mods")
    }

    /// The gate every mutation passes through. `Stopped` and a genuinely dead
    /// `Crashed` instance are writable; everything else is refused.
    pub(super) fn write_refusal(&self) -> Option<WriteRefusal> {
        if self.recovery_required {
            return Some(WriteRefusal::RecoveryRequired);
        }
        match self.state {
            InstanceState::Stopped | InstanceState::Crashed => None,
            other => Some(WriteRefusal::Live(other)),
        }
    }

    /// `true` when this instance's `mods/` directory may be mutated.
    pub(super) fn writable(&self) -> bool {
        self.write_refusal().is_none()
    }
}

fn resolve_instance_java_version(java_path: &FsPath) -> Option<String> {
    // A symlink such as /usr/bin/java is not its runtime home. Only a release
    // file beside the selected, canonical executable is evidence; arbitrary
    // quoted text in scripts or another JDK's release file is not.
    let java = java_path.canonicalize().ok()?;
    let release = java.parent()?.parent()?.join("release");
    let text = std::fs::read_to_string(release).ok()?;
    let version = text.lines().find_map(|line| line.strip_prefix(r#"JAVA_VERSION=""#))?.strip_suffix('"')?;
    crate::jvm::probe::parse_version_output(&format!("version \"{version}\""), &java).ok().map(|runtime| runtime.full_version)
}

pub(super) fn resolve_fabric_loader_from_disk(instance_dir: &FsPath) -> Option<String> {
    let dir = instance_dir.join("libraries/net/fabricmc/fabric-loader");
    let entries = std::fs::read_dir(dir).ok()?;
    let mut found: Option<String> = None;
    for entry in entries.flatten() {
        if entry.file_type().ok().map(|ft| ft.is_dir() && !ft.is_symlink()).unwrap_or(false) {
            let ver = entry.file_name().to_string_lossy().trim().to_string();
            if !ver.is_empty() {
                found = Some(ver);
            }
        }
    }
    found
}

pub(super) async fn load_context(app: &Application, id: &str) -> Result<ModsContext, ApiError> {
    Ok(context_from_instance(app.get(id).await?))
}

// Write callers receive this snapshot from the lifecycle gate, never from a
// preceding GET whose ID could have been deleted and registered again.
pub(super) fn context_from_instance(stored: crate::application::StoredInstance) -> ModsContext {
    let meta = stored.metadata;
    let has_pack_provenance = meta
        .modpack_info
        .as_ref()
        .map(|info| !info.disabled && !info.project_id.is_empty())
        .unwrap_or(false);
    let loader_version = meta.loader_version.clone().or_else(|| {
        if meta.loader == Some(ModLoaderType::Fabric) {
            resolve_fabric_loader_from_disk(&meta.instance_dir)
        } else {
            None
        }
    });
    let java_version = resolve_instance_java_version(&meta.launch_spec.java_path);
    ModsContext {
        id: meta.id.clone(),
        dir: meta.instance_dir.clone(),
        mc_version: meta.mc_version.clone(),
        loader: meta.loader,
        loader_version,
        java_version,
        state: meta.state,
        recovery_required: stored.recovery_required,
        has_pack_provenance,
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------


#[derive(Debug, Deserialize, Default)]
pub(super) struct DescriptionQuery {
    #[serde(default)]
    pub(super) provider: Option<String>,
}


#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EnableBody {
    #[serde(default)]
    pub(super) force: bool,
}
// ---------------------------------------------------------------------------
// Core logic (blocking; directly unit-tested)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileState {
    Enabled,
    DisabledUser,
    DisabledPlatform,
}

impl FileState {
    pub(crate) fn enabled(self) -> bool {
        matches!(self, FileState::Enabled)
    }
    pub(crate) fn platform(self) -> bool {
        matches!(self, FileState::DisabledPlatform)
    }
}

pub(super) struct ModRecord {
    /// Physical file name on disk (includes any disable suffix).
    pub(super) file: String,
    /// Logical enabled file name (`<name>.jar`).
    pub(super) enabled_name: String,
    pub(super) state: FileState,
    pub(super) path: PathBuf,
    pub(super) size: u64,
    pub(super) modified_ms: i64,
    pub(super) hashes: Hashes,
    pub(super) metadata: ModMetadata,
    pub(super) provided: Vec<modmeta::ProvidedId>,
    pub(super) enrichment: Enrichment,
}

pub(super) struct BuiltEntries {
    pub(super) entries: Vec<ModEntry>,
    pub(super) counts: Counts,
}
