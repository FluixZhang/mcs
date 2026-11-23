use super::{config::ApplicationConfig, AppError};
use crate::installer::types::LaunchSpec;
use crate::instance::{InstanceMetadata, InstanceState};
use crate::jvm::{DefaultJvmRuleEngine, JvmProbe, JvmRuleEngine, SystemProcessProbe};
use crate::modpack::{ModLoaderType, ModpackProvider};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LaunchEntrypoint {
    Jar { path: PathBuf },
    ArgsFile { path: PathBuf },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterInstance {
    pub id: String,
    pub name: String,
    pub mc_version: String,
    pub loader: Option<ModLoaderType>,
    pub instance_dir: PathBuf,
    pub java_path: PathBuf,
    pub entrypoint: LaunchEntrypoint,
    #[serde(default = "default_min_memory")]
    pub min_memory_mb: u32,
    #[serde(default = "default_max_memory")]
    pub max_memory_mb: u32,
}
fn default_min_memory() -> u32 {
    512
}
fn default_max_memory() -> u32 {
    1024
}

pub(super) fn canonical_child(path: &Path, root: &Path) -> Result<PathBuf, AppError> {
    let root = root
        .canonicalize()
        .map_err(|_| AppError::Invalid("Configured root is unavailable".into()))?;
    let path = path
        .canonicalize()
        .map_err(|_| AppError::Invalid("Requested path does not exist".into()))?;
    if path == root || !path.starts_with(&root) {
        return Err(AppError::Invalid(
            "Path must be strictly inside an administrator-configured root".into(),
        ));
    }
    Ok(path)
}

impl RegisterInstance {
    pub(super) async fn metadata(
        &self,
        config: &ApplicationConfig,
    ) -> Result<InstanceMetadata, AppError> {
        if self.id.is_empty()
            || self.id.len() > 64
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(AppError::Invalid(
                "id must contain 1..64 ASCII letters, digits, '-' or '_'".into(),
            ));
        }
        validate_name(&self.name)?;
        // Mojang has two release schemes: the legacy `1.<major>[.<patch>]` and the calendar
        // scheme `<year>.<minor>[.<patch>]` (for example 26.1, 26.3). Both are numeric dotted
        // versions; a first segment of 1 is legacy, 20..=99 is a calendar year.
        let version: Vec<_> = self.mc_version.split('.').collect();
        let numeric = (2..=3).contains(&version.len())
            && version
                .iter()
                .all(|v| !v.is_empty() && v.parse::<u32>().is_ok());
        let legacy = version.first() == Some(&"1");
        let plausible_major = version
            .first()
            .and_then(|v| v.parse::<u32>().ok())
            .is_some_and(|major| major == 1 || (20..=99).contains(&major));
        if !numeric || !plausible_major {
            return Err(AppError::Invalid(
                "mc_version must be a release version such as 1.20.4 or 26.3".into(),
            ));
        }
        if legacy
            && self.loader == Some(ModLoaderType::NeoForge)
            && version[1].parse::<u32>().unwrap_or(0) < 20
        {
            return Err(AppError::Invalid(
                "NeoForge does not support this Minecraft release; use Forge for 1.12.2".into(),
            ));
        }
        if self.min_memory_mb < 128
            || self.max_memory_mb > 65536
            || self.min_memory_mb > self.max_memory_mb
        {
            return Err(AppError::Invalid(
                "Memory must satisfy 128 <= min_memory_mb <= max_memory_mb <= 65536".into(),
            ));
        }
        let directory = canonical_child(&self.instance_dir, &config.instances_root)?;
        if !directory.is_dir() {
            return Err(AppError::Invalid("instance_dir must be a directory".into()));
        }
        let java = self
            .java_path
            .canonicalize()
            .map_err(|_| AppError::Invalid("Java executable does not exist".into()))?;
        if !config.contains_java(&java) {
            return Err(AppError::Invalid(
                "java_path must be a java executable inside the managed runtimes/java directory".into(),
            ));
        }
        let relative = match &self.entrypoint {
            LaunchEntrypoint::Jar { path } | LaunchEntrypoint::ArgsFile { path } => path,
        };
        if relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(AppError::Invalid(
                "Entrypoint must be a relative path without traversal".into(),
            ));
        }
        let entrypoint = canonical_child(&directory.join(relative), &directory)?;
        if !entrypoint.is_file() {
            return Err(AppError::Invalid(
                "Entrypoint must be a regular file".into(),
            ));
        }
        let relative = relative
            .to_str()
            .filter(|s| !s.chars().any(char::is_control))
            .ok_or_else(|| {
                AppError::Invalid("Entrypoint must be UTF-8 without control characters".into())
            })?;
        let probe = tokio::time::timeout(
            Duration::from_secs(10),
            SystemProcessProbe::new().probe(&java),
        )
        .await
        .map_err(|_| AppError::Invalid("Java version probe timed out".into()))?
        .map_err(|_| AppError::Invalid("Java version probe failed".into()))?;
        let requirement = DefaultJvmRuleEngine::new()
            .resolve_requirement(&self.mc_version, self.loader)
            .map_err(|_| AppError::Invalid("Unsupported Minecraft version".into()))?;
        if probe.major_version < requirement.min_major
            || requirement
                .max_major
                .is_some_and(|max| probe.major_version > max)
        {
            return Err(AppError::Invalid(format!(
                "Java {} is incompatible: {}",
                probe.major_version, requirement.explanation
            )));
        }
        let mut args = vec![
            format!("-Xms{}M", self.min_memory_mb),
            format!("-Xmx{}M", self.max_memory_mb),
        ];
        match &self.entrypoint {
            LaunchEntrypoint::Jar { .. } => args.extend(["-jar".into(), relative.into()]),
            LaunchEntrypoint::ArgsFile { .. } => {
                if probe.major_version < 9 {
                    return Err(AppError::Invalid(
                        "Java argument files require Java 9+".into(),
                    ));
                }
                args.push(format!("@{relative}"));
            }
        }
        args.push("nogui".into());
        let now = super::now();
        Ok(InstanceMetadata {
            id: self.id.clone(),
            name: self.name.clone(),
            mc_version: self.mc_version.clone(),
            loader: self.loader,
            loader_version: None,
            instance_dir: directory.clone(),
            launch_spec: LaunchSpec {
                working_dir: directory,
                java_path: java,
                jvm_args: args,
                env: HashMap::new(),
            },
            jvm_options: None,
            state: InstanceState::Stopped,
            pid: None,
            modpack_info: None,
            created_at: now.clone(),
            updated_at: now,
        })
    }
}

pub(super) fn validate_name(name: &str) -> Result<(), AppError> {
    if name.trim().is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
        return Err(AppError::Invalid("Invalid instance name".into()));
    }
    Ok(())
}

/// Repair the synthetic base-server provenance of pre-existing records.
///
/// Instances installed before [`crate::instance::ModpackOriginInfo::disabled`]
/// existed persisted a synthetic "vanilla" origin without the field, so serde
/// defaults it to `false` and the UI still renders a bogus "整合包版本"/modpack
/// content for a plain base server. This treats the synthetic placeholder as
/// disabled on read, matching newly installed base servers.
///
/// Detection is deliberately narrow: only a `Local` provider whose `project_id`
/// is exactly `"vanilla"` or whose `project_slug` is exactly
/// `"minecraft-vanilla"` is the placeholder. A real local-upload pack (which
/// carries a real project id/slug) and any CurseForge/Modrinth origin are never
/// touched.
///
/// Idempotent: a placeholder already marked disabled, or any non-placeholder
/// origin, is left unchanged. Returns `true` only when the record was actually
/// modified, so callers can persist lazily instead of on every read.
pub(super) fn normalize_synthetic_origin(metadata: &mut InstanceMetadata) -> bool {
    let Some(origin) = metadata.modpack_info.as_mut() else {
        return false;
    };
    if origin.disabled {
        return false;
    }
    let synthetic = origin.provider == ModpackProvider::Local
        && (origin.project_id == "vanilla"
            || origin.project_slug.as_deref() == Some("minecraft-vanilla"));
    if synthetic {
        origin.disabled = true;
        true
    } else {
        false
    }
}

/// One historical base-server registration recorded the requested family (26.1)
/// instead of the installed game (26.1.2). Never infer a game patch from the
/// loader build alone, or from an inactive installer's files in libraries/.
/// Only change the game field when the active, official coordinate and the
/// generated launch flags independently agree. Missing/unsafe facts are a no-op.
pub(super) fn repair_legacy_neoforge_game(meta: &mut InstanceMetadata, instances_root: &Path) -> bool {
    use crate::instance::manager::{open_directory_nofollow, open_relative, require_single_link_regular};
    use std::io::Read;
    const DIR: &str = "libraries/net/neoforged/neoforge/26.1.2.127";
    const LIMIT: u64 = 128 * 1024;
    if meta.mc_version != "26.1" || meta.loader != Some(ModLoaderType::NeoForge)
        || meta.loader_version.as_deref().is_some_and(|s| s != "26.1.2.127")
        || meta.instance_dir != meta.launch_spec.working_dir || !meta.launch_spec.env.is_empty() {
        return false;
    }
    let expected = format!("@{DIR}/unix_args.txt");
    // Accept the generated launch shape only. Another entrypoint, argument
    // file, or overriding game argument makes the effective version uncertain.
    let mut args = meta.launch_spec.jvm_args.iter().map(String::as_str)
        .skip_while(|s| s.starts_with("-Xms") || s.starts_with("-Xmx"));
    if args.next() != Some(expected.as_str()) || !matches!(args.next(), None | Some("nogui")) || args.next().is_some() {
        return false;
    }
    if canonical_child(&meta.instance_dir, instances_root).as_ref().ok() != Some(&meta.instance_dir) { return false; }
    let read = || -> std::io::Result<String> {
        let dir = open_directory_nofollow(&meta.instance_dir.join(DIR))?;
        let file = open_relative(&dir, "unix_args.txt".as_ref(), libc::O_RDONLY | libc::O_NONBLOCK)?;
        require_single_link_regular(&file)?;
        let mut text = String::new();
        file.take(LIMIT + 1).read_to_string(&mut text)?;
        Ok(text)
    };
    let Ok(text) = read() else { return false; };
    let confirms = |key, value| {
        let mut lines = text.lines().filter(|line| line.contains(key));
        lines.next().is_some_and(|line| line.split_ascii_whitespace().eq([key, value])) && lines.next().is_none()
    };
    if text.len() as u64 > LIMIT || !confirms("--fml.mcVersion", "26.1.2")
        || !confirms("--fml.neoForgeVersion", "26.1.2.127") { return false; }
    meta.mc_version = "26.1.2".into();
    true
}

/// Validate using exactly the same root, release, entrypoint and Java probe
/// policy as manual registration, then retain the installer's launch contract.
pub(super) async fn installed_metadata(
    name: String,
    result: crate::installer::InstallResult,
    config: &ApplicationConfig,
) -> Result<InstanceMetadata, AppError> {
    if result.instance_id != result.receipt.instance_id {
        return Err(AppError::Invalid(
            "Install receipt instance ID mismatch".into(),
        ));
    }
    let spec = &result.launch_spec;
    let jar = spec
        .jvm_args
        .windows(2)
        .find(|pair| pair[0] == "-jar")
        .map(|pair| &pair[1]);
    let entrypoint = if let Some(path) = jar {
        LaunchEntrypoint::Jar { path: path.into() }
    } else if let Some(path) = spec.jvm_args.iter().find_map(|arg| arg.strip_prefix('@')) {
        LaunchEntrypoint::ArgsFile { path: path.into() }
    } else {
        return Err(AppError::Invalid(
            "Installer produced no launch entrypoint".into(),
        ));
    };
    // All argument-file references are launch artifacts, not only the first.
    for path in spec.jvm_args.iter().filter_map(|arg| arg.strip_prefix('@')) {
        let relative = Path::new(path);
        if relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|p| !matches!(p, Component::Normal(_)))
            || !canonical_child(&spec.working_dir.join(relative), &spec.working_dir)?.is_file()
        {
            return Err(AppError::Invalid("Invalid installer argument file".into()));
        }
    }
    let request = RegisterInstance {
        id: result.instance_id.clone(),
        name,
        mc_version: result.receipt.mc_version.clone(),
        loader: result.receipt.loader,
        instance_dir: spec.working_dir.clone(),
        java_path: spec.java_path.clone(),
        entrypoint,
        min_memory_mb: 512,
        max_memory_mb: 1024,
    };
    let mut metadata = request.metadata(config).await?;
    // Do not silently rewrite the installer's exact Java / working directory.
    if metadata.instance_dir != spec.working_dir || metadata.launch_spec.java_path != spec.java_path
    {
        return Err(AppError::Invalid(
            "Installer paths must be canonical".into(),
        ));
    }
    metadata.jvm_options = structured_options(spec);
    metadata.launch_spec = result.launch_spec;
    // The installer receipt is the authoritative loader build for the bridge
    // target; Fabric has no `@unix_args.txt` to derive it from later.
    metadata.loader_version = result.receipt.loader_version.clone();
    metadata.modpack_info = result.receipt.modpack_origin;
    metadata.created_at = result.receipt.installed_at.clone();
    metadata.updated_at = result.receipt.installed_at;
    Ok(metadata)
}

/// Expose a structured view only when it can faithfully reproduce the launch
/// contract. In particular, JVM defaults / heap settings hidden in @files are
/// unknown, not invented 1024M/2048M values.
pub(super) fn structured_options(
    spec: &LaunchSpec,
) -> Option<crate::instance::launch_args::InstanceJvmOptions> {
    use crate::instance::launch_args::InstanceJvmOptions;
    let args = &spec.jvm_args;
    let entry = args
        .iter()
        .position(|arg| arg == "-jar" || arg.starts_with('@'))?;
    let (jar, file, end) = if args[entry] == "-jar" {
        (Some(args.get(entry + 1)?.as_str()), None, entry + 2)
    } else {
        (
            None,
            Some(Path::new(args[entry].strip_prefix('@')?)),
            entry + 1,
        )
    };
    let mut xms = None;
    let mut xmx = None;
    let mut flags = Vec::new();
    for arg in &args[..entry] {
        if let Some(value) = arg.strip_prefix("-Xms") {
            xms = Some(value.to_owned());
        } else if let Some(value) = arg.strip_prefix("-Xmx") {
            xmx = Some(value.to_owned());
        } else {
            flags.push(arg.clone());
        }
    }
    let options = InstanceJvmOptions {
        java_path: spec.java_path.clone(),
        xms: xms?,
        xmx: xmx?,
        custom_flags: flags,
        game_args: args[end..].to_vec(),
        env: spec.env.clone(),
    };
    if options.synthesize_args(&spec.working_dir, file, jar) != *args {
        return None;
    }
    Some(options)
}

#[cfg(test)]
mod installed_tests {
    use super::*;

    #[test]
    fn structured_view_never_invents_heap_or_reorders_flags() {
        let mut spec = LaunchSpec {
            java_path: "/java/bin/java".into(),
            working_dir: "/instance".into(),
            jvm_args: vec!["@libraries/unix_args.txt".into(), "nogui".into()],
            env: HashMap::new(),
        };
        assert!(structured_options(&spec).is_none());
        spec.jvm_args = [
            "-Xms512M",
            "-Xmx4G",
            "-Dreal=true",
            "-jar",
            "server.jar",
            "nogui",
        ]
        .map(str::to_owned)
        .to_vec();
        let view = structured_options(&spec).unwrap();
        assert_eq!(view.xms, "512M");
        assert_eq!(view.xmx, "4G");
        assert_eq!(view.custom_flags, ["-Dreal=true"]);
        assert_eq!(view.game_args, ["nogui"]);
        spec.jvm_args.swap(0, 2);
        assert!(structured_options(&spec).is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn installed_metadata_persists_receipt_loader_version() {
        use crate::installer::types::{InstallReceipt, InstallResult};
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let instances_root = root.join("instances");
        let java_root = root.join("java");
        let instance_dir = instances_root.join("fabric-one");
        std::fs::create_dir_all(&instance_dir).unwrap();
        std::fs::create_dir_all(&java_root).unwrap();
        let java = java_root.join("java");
        std::fs::write(&java, "#!/bin/sh\necho 'openjdk version \"17.0.12\"' >&2\n").unwrap();
        std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(instance_dir.join("server.jar"), "fixture").unwrap();
        let config = ApplicationConfig {
            database_path: root.join("state/db.sqlite"),
            instances_root,
            java_roots: vec![java_root],
        };
        let result = InstallResult {
            instance_id: "fabric-one".into(),
            launch_spec: LaunchSpec {
                working_dir: instance_dir.clone(),
                java_path: java.clone(),
                jvm_args: vec!["-jar".into(), "server.jar".into(), "nogui".into()],
                env: HashMap::new(),
            },
            receipt: InstallReceipt {
                instance_id: "fabric-one".into(),
                mc_version: "1.20.1".into(),
                loader: Some(ModLoaderType::Fabric),
                loader_version: Some("0.15.11".into()),
                server_jar_path: instance_dir.join("server.jar"),
                installed_at: "2026-01-01T00:00:00Z".into(),
                modpack_origin: None,
            },
            warnings: vec![],
        };
        let metadata = installed_metadata("Fabric".into(), result, &config)
            .await
            .unwrap();
        assert_eq!(metadata.loader, Some(ModLoaderType::Fabric));
        assert_eq!(metadata.loader_version.as_deref(), Some("0.15.11"));
    }

    fn origin(disabled: bool) -> crate::instance::ModpackOriginInfo {
        crate::instance::ModpackOriginInfo {
            provider: crate::modpack::ModpackProvider::Local,
            project_id: "vanilla".into(),
            project_name: "Minecraft Vanilla".into(),
            project_slug: Some("minecraft-vanilla".into()),
            version_id: "1.20.1".into(),
            version_name: "1.20.1".into(),
            icon_url: None,
            summary: None,
            website_url: None,
            file_hashes: HashMap::new(),
            disabled,
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn base_server_registration_disables_origin_while_modpack_keeps_it_enabled() {
        use crate::installer::types::{InstallReceipt, InstallResult};
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let instances_root = root.join("instances");
        let java_root = root.join("java");
        let instance_dir = instances_root.join("one");
        std::fs::create_dir_all(&instance_dir).unwrap();
        std::fs::create_dir_all(&java_root).unwrap();
        let java = java_root.join("java");
        std::fs::write(&java, "#!/bin/sh\necho 'openjdk version \"17.0.12\"' >&2\n").unwrap();
        std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(instance_dir.join("server.jar"), "fixture").unwrap();
        let config = ApplicationConfig {
            database_path: root.join("state/db.sqlite"),
            instances_root,
            java_roots: vec![java_root],
        };
        let result = |disabled| InstallResult {
            instance_id: "one".into(),
            launch_spec: LaunchSpec {
                working_dir: instance_dir.clone(),
                java_path: java.clone(),
                jvm_args: vec!["-jar".into(), "server.jar".into(), "nogui".into()],
                env: HashMap::new(),
            },
            receipt: InstallReceipt {
                instance_id: "one".into(),
                mc_version: "1.20.1".into(),
                loader: None,
                loader_version: None,
                server_jar_path: instance_dir.join("server.jar"),
                installed_at: "2026-01-01T00:00:00Z".into(),
                modpack_origin: Some(origin(disabled)),
            },
            warnings: vec![],
        };
        // A base server (vanilla / bare loader) is registered with disabled=true;
        // a real modpack keeps disabled=false.
        let base = installed_metadata("Base".into(), result(true), &config).await.unwrap();
        assert!(base.modpack_info.unwrap().disabled);
        let pack = installed_metadata("Pack".into(), result(false), &config).await.unwrap();
        assert!(!pack.modpack_info.unwrap().disabled);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn modpack_disabled_flag_round_trips_through_sqlite() {
        use crate::application::{ApplicationStore, SqliteStore, StoredInstance};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let store = SqliteStore::open(root.join("db.sqlite")).await.unwrap();
        for disabled in [true, false] {
            let id = format!("inst-{disabled}");
            let instance_dir = root.join(&id);
            std::fs::create_dir_all(&instance_dir).unwrap();
            let metadata = InstanceMetadata {
                id: id.clone(),
                name: "n".into(),
                mc_version: "1.20.1".into(),
                loader: None,
                loader_version: None,
                instance_dir: instance_dir.clone(),
                launch_spec: LaunchSpec {
                    working_dir: instance_dir,
                    java_path: root.join("java"),
                    jvm_args: vec![],
                    env: HashMap::new(),
                },
                jvm_options: None,
                state: InstanceState::Stopped,
                pid: None,
                modpack_info: Some(origin(disabled)),
                created_at: String::new(),
                updated_at: String::new(),
            };
            store
                .insert_instance(StoredInstance {
                    metadata,
                    last_error: None,
                    recovery_required: false,
                })
                .await
                .unwrap();
            let loaded = store.get_instance(&id).await.unwrap();
            assert_eq!(loaded.metadata.modpack_info.unwrap().disabled, disabled);
        }
    }

    fn metadata_with_origin(
        origin: Option<crate::instance::ModpackOriginInfo>,
    ) -> InstanceMetadata {
        InstanceMetadata {
            id: "one".into(),
            name: "one".into(),
            mc_version: "1.20.1".into(),
            loader: None,
            loader_version: None,
            instance_dir: "/instance".into(),
            launch_spec: LaunchSpec {
                working_dir: "/instance".into(),
                java_path: "/java/bin/java".into(),
                jvm_args: vec!["-jar".into(), "server.jar".into()],
                env: HashMap::new(),
            },
            jvm_options: None,
            state: InstanceState::Stopped,
            pid: None,
            modpack_info: origin,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn normalize_marks_only_the_synthetic_base_placeholder() {
        // A legacy synthetic vanilla placeholder (no `disabled` persisted yet)
        // is repaired to `disabled: true`.
        let mut meta = metadata_with_origin(Some(origin(false)));
        assert!(normalize_synthetic_origin(&mut meta));
        assert!(meta.modpack_info.as_ref().unwrap().disabled);

        // The same placeholder reached through the slug is also repaired.
        let mut slug_only = origin(false);
        slug_only.project_id = "anything".into();
        slug_only.project_slug = Some("minecraft-vanilla".into());
        let mut meta = metadata_with_origin(Some(slug_only));
        assert!(normalize_synthetic_origin(&mut meta));
        assert!(meta.modpack_info.as_ref().unwrap().disabled);

        // A real local-upload pack (real project id and slug) is never touched.
        let mut local = origin(false);
        local.project_id = "my-local-pack".into();
        local.project_slug = Some("my-local-pack".into());
        let mut meta = metadata_with_origin(Some(local));
        assert!(!normalize_synthetic_origin(&mut meta));
        assert!(!meta.modpack_info.as_ref().unwrap().disabled);

        // A Modrinth origin is never the synthetic placeholder.
        let mut modrinth = origin(false);
        modrinth.provider = ModpackProvider::Modrinth;
        let mut meta = metadata_with_origin(Some(modrinth));
        assert!(!normalize_synthetic_origin(&mut meta));
        assert!(!meta.modpack_info.as_ref().unwrap().disabled);

        // A CurseForge origin is never the synthetic placeholder.
        let mut curseforge = origin(false);
        curseforge.provider = ModpackProvider::CurseForge;
        let mut meta = metadata_with_origin(Some(curseforge));
        assert!(!normalize_synthetic_origin(&mut meta));
        assert!(!meta.modpack_info.as_ref().unwrap().disabled);

        // No provenance at all stays untouched.
        let mut meta = metadata_with_origin(None);
        assert!(!normalize_synthetic_origin(&mut meta));
    }

    #[test]
    fn normalize_is_idempotent() {
        let mut meta = metadata_with_origin(Some(origin(false)));
        assert!(normalize_synthetic_origin(&mut meta));
        // A second pass observes `disabled: true` and reports no change.
        assert!(!normalize_synthetic_origin(&mut meta));
        assert!(meta.modpack_info.as_ref().unwrap().disabled);
    }
}
