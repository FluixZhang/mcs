//! Durable, file-backed [`ConfigStore`].
//!
//! Only *overrides* — values that differ from the schema default — are
//! persisted, to `<data_root>/config/overrides.json`. Schema defaults are never
//! written and always remain intact, so a damaged file can only ever lose
//! overrides, never the declared contract.
//!
//! Writes are atomic (temp file in the same directory, `fsync`, then `rename`,
//! then a directory `fsync`). The overrides file is `0o600` inside a `0o700`
//! directory. A missing or corrupt file is treated as "no overrides": startup
//! falls back to defaults instead of panicking. Concurrent writers are
//! serialized by an in-process mutex and each writer's `rename` is atomic, so
//! the on-disk file is always a complete document.

use crate::config::traits::ConfigStore;
use crate::config::types::*;
use crate::config::validator::validate_field_value;
use async_trait::async_trait;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

/// Subdirectory of the application data root that holds configuration state.
const CONFIG_DIR: &str = "config";
/// Persisted override file name.
const OVERRIDES_FILE: &str = "overrides.json";
/// Private directory mode.
const DIR_MODE: u32 = 0o700;
/// Private file mode.
const FILE_MODE: u32 = 0o600;
/// Disambiguates temp files created by concurrent writers in one process.
static TMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

type OverrideMap = HashMap<String, HashMap<String, ConfigValue>>;

#[derive(Default)]
struct StoreState {
    schemas: HashMap<String, HashMap<String, ConfigFieldDef>>,
    overrides: OverrideMap,
}

/// File-backed configuration store. Schemas live in memory (declared by the
/// process at boot); overrides are durable on disk.
pub struct FileConfigStore {
    path: PathBuf,
    inner: Mutex<StoreState>,
}

impl FileConfigStore {
    /// Open the store rooted at `data_root`, creating `<data_root>/config` with
    /// private permissions and loading any existing overrides. A missing or
    /// corrupt overrides file yields an empty override set (never an error).
    pub fn open(data_root: &Path) -> Result<Self, ConfigError> {
        let dir = data_root.join(CONFIG_DIR);
        ensure_private_dir(&dir)?;
        let path = dir.join(OVERRIDES_FILE);
        let overrides = load_overrides(&path)?;
        Ok(Self {
            path,
            inner: Mutex::new(StoreState {
                schemas: HashMap::new(),
                overrides,
            }),
        })
    }

    /// Absolute path of the persisted overrides file (diagnostics and tests).
    pub fn overrides_path(&self) -> &Path {
        &self.path
    }

    fn state(&self) -> Result<MutexGuard<'_, StoreState>, ConfigError> {
        self.inner
            .lock()
            .map_err(|_| ConfigError::StoreError("config store lock poisoned".into()))
    }
}

#[async_trait]
impl ConfigStore for FileConfigStore {
    async fn register_schema(
        &self,
        namespace: &str,
        fields: Vec<ConfigFieldDef>,
    ) -> Result<(), ConfigError> {
        let mut state = self.state()?;
        let map = fields.into_iter().map(|field| (field.key.clone(), field)).collect();
        state.schemas.insert(namespace.to_string(), map);
        Ok(())
    }

    async fn get_schema(&self, namespace: &str) -> Result<Vec<ConfigFieldDef>, ConfigError> {
        let state = self.state()?;
        let map = state
            .schemas
            .get(namespace)
            .ok_or_else(|| ConfigError::NamespaceNotFound(namespace.to_string()))?;
        Ok(map.values().cloned().collect())
    }

    async fn get(&self, namespace: &str, key: &str) -> Result<ConfigValue, ConfigError> {
        let state = self.state()?;
        let field = state
            .schemas
            .get(namespace)
            .ok_or_else(|| ConfigError::NamespaceNotFound(namespace.to_string()))?
            .get(key)
            .ok_or_else(|| ConfigError::KeyNotFound {
                namespace: namespace.to_string(),
                key: key.to_string(),
            })?;
        if let Some(value) = state.overrides.get(namespace).and_then(|map| map.get(key)) {
            return Ok(value.clone());
        }
        Ok(field.default_value.clone())
    }

    async fn set(
        &self,
        namespace: &str,
        key: &str,
        value: ConfigValue,
    ) -> Result<(), ConfigError> {
        let mut state = self.state()?;
        let default = {
            let field = state
                .schemas
                .get(namespace)
                .ok_or_else(|| ConfigError::NamespaceNotFound(namespace.to_string()))?
                .get(key)
                .ok_or_else(|| ConfigError::KeyNotFound {
                    namespace: namespace.to_string(),
                    key: key.to_string(),
                })?;
            validate_field_value(field, &value)?;
            field.default_value.clone()
        };
        // Compute the next override set without mutating the live state so a
        // failed persist never leaves memory ahead of disk.
        let mut updated = state.overrides.clone();
        if value == default {
            if let Some(ns) = updated.get_mut(namespace) {
                ns.remove(key);
                if ns.is_empty() {
                    updated.remove(namespace);
                }
            }
        } else {
            updated
                .entry(namespace.to_string())
                .or_default()
                .insert(key.to_string(), value);
        }
        persist_overrides(&self.path, &updated)?;
        state.overrides = updated;
        Ok(())
    }

    async fn get_all(&self, namespace: &str) -> Result<HashMap<String, ConfigValue>, ConfigError> {
        let state = self.state()?;
        let schema_map = state
            .schemas
            .get(namespace)
            .ok_or_else(|| ConfigError::NamespaceNotFound(namespace.to_string()))?;
        let custom = state.overrides.get(namespace);
        let mut result = HashMap::new();
        for (key, field) in schema_map {
            let value = custom
                .and_then(|map| map.get(key))
                .cloned()
                .unwrap_or_else(|| field.default_value.clone());
            result.insert(key.clone(), value);
        }
        Ok(result)
    }

    async fn reset(&self, namespace: &str, key: &str) -> Result<ConfigValue, ConfigError> {
        let mut state = self.state()?;
        let default = {
            let field = state
                .schemas
                .get(namespace)
                .ok_or_else(|| ConfigError::NamespaceNotFound(namespace.to_string()))?
                .get(key)
                .ok_or_else(|| ConfigError::KeyNotFound {
                    namespace: namespace.to_string(),
                    key: key.to_string(),
                })?;
            field.default_value.clone()
        };
        let mut updated = state.overrides.clone();
        if let Some(ns) = updated.get_mut(namespace) {
            ns.remove(key);
            if ns.is_empty() {
                updated.remove(namespace);
            }
        }
        persist_overrides(&self.path, &updated)?;
        state.overrides = updated;
        Ok(default)
    }

    async fn export_all(
        &self,
        mask_secrets: bool,
    ) -> Result<HashMap<String, HashMap<String, ConfigValue>>, ConfigError> {
        let state = self.state()?;
        let mut root = HashMap::new();
        for (namespace, schema_map) in state.schemas.iter() {
            let custom = state.overrides.get(namespace);
            let mut ns_map = HashMap::new();
            for (key, field) in schema_map {
                let value = custom
                    .and_then(|map| map.get(key))
                    .cloned()
                    .unwrap_or_else(|| field.default_value.clone());
                let final_value = if mask_secrets && field.field_type == ConfigFieldType::Secret {
                    value.masked()
                } else {
                    value
                };
                ns_map.insert(key.clone(), final_value);
            }
            root.insert(namespace.clone(), ns_map);
        }
        Ok(root)
    }
}

/// Create `dir` if needed and force it to `0o700`.
fn ensure_private_dir(dir: &Path) -> Result<(), ConfigError> {
    fs::create_dir_all(dir)
        .map_err(|error| ConfigError::StoreError(format!("create config dir: {error}")))?;
    let metadata = fs::metadata(dir)
        .map_err(|error| ConfigError::StoreError(format!("config dir metadata: {error}")))?;
    if !metadata.is_dir() {
        return Err(ConfigError::StoreError("config path is not a directory".into()));
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(DIR_MODE))
        .map_err(|error| ConfigError::StoreError(format!("config dir permissions: {error}")))?;
    Ok(())
}

/// Load overrides, treating a missing or corrupt document as "no overrides".
fn load_overrides(path: &Path) -> Result<OverrideMap, ConfigError> {
    match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<OverrideMap>(&bytes) {
            Ok(overrides) => Ok(overrides),
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "Ignoring corrupt config overrides; falling back to schema defaults");
                Ok(HashMap::new())
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
        Err(error) => Err(ConfigError::StoreError(format!("read overrides: {error}"))),
    }
}

/// Atomically write `overrides`: temp file in the same directory, `fsync`,
/// `rename` over the target, then `fsync` the directory entry.
fn persist_overrides(path: &Path, overrides: &OverrideMap) -> Result<(), ConfigError> {
    let serialized = serde_json::to_vec_pretty(overrides)
        .map_err(|error| ConfigError::StoreError(format!("serialize overrides: {error}")))?;
    let dir = path
        .parent()
        .ok_or_else(|| ConfigError::StoreError("overrides path has no parent directory".into()))?;
    let temp = dir.join(format!(
        ".overrides.{}.{}.tmp",
        std::process::id(),
        TMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let write = || -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(FILE_MODE)
            .open(&temp)?;
        file.write_all(&serialized)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        // Persist the directory entry so the rename survives a crash.
        File::open(dir)?.sync_all()?;
        Ok(())
    };
    if let Err(error) = write() {
        let _ = fs::remove_file(&temp);
        return Err(ConfigError::StoreError(format!("persist overrides: {error}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn demo_schema() -> Vec<ConfigFieldDef> {
        vec![
            ConfigFieldDef {
                key: "timeout_secs".into(),
                label: "Timeout".into(),
                description: "Request timeout".into(),
                field_type: ConfigFieldType::Integer {
                    min: Some(1),
                    max: Some(60),
                },
                default_value: ConfigValue::Integer(30),
                requires_restart: false,
                group: "Network".into(),
            },
            ConfigFieldDef {
                key: "api_token".into(),
                label: "Token".into(),
                description: "Secret token".into(),
                field_type: ConfigFieldType::Secret,
                default_value: ConfigValue::String("".into()),
                requires_restart: false,
                group: "Auth".into(),
            },
        ]
    }

    async fn register(store: &FileConfigStore) {
        store.register_schema("demo", demo_schema()).await.unwrap();
    }

    #[tokio::test]
    async fn override_survives_reopen() {
        let temp = tempfile::tempdir().unwrap();
        {
            let store = FileConfigStore::open(temp.path()).unwrap();
            register(&store).await;
            store
                .set("demo", "timeout_secs", ConfigValue::Integer(45))
                .await
                .unwrap();
        }
        let reopened = FileConfigStore::open(temp.path()).unwrap();
        register(&reopened).await;
        assert_eq!(
            reopened.get("demo", "timeout_secs").await.unwrap(),
            ConfigValue::Integer(45)
        );
        assert!(reopened.overrides_path().is_file());
    }

    #[tokio::test]
    async fn file_and_directory_are_private() {
        let temp = tempfile::tempdir().unwrap();
        let store = FileConfigStore::open(temp.path()).unwrap();
        register(&store).await;
        store
            .set("demo", "timeout_secs", ConfigValue::Integer(45))
            .await
            .unwrap();
        let dir_mode = fs::metadata(store.overrides_path().parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let file_mode = fs::metadata(store.overrides_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, DIR_MODE);
        assert_eq!(file_mode, FILE_MODE);
    }

    #[tokio::test]
    async fn value_equal_to_default_is_not_persisted() {
        let temp = tempfile::tempdir().unwrap();
        let store = FileConfigStore::open(temp.path()).unwrap();
        register(&store).await;
        // Writing the default leaves the file empty...
        store
            .set("demo", "timeout_secs", ConfigValue::Integer(30))
            .await
            .unwrap();
        let parsed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(store.overrides_path()).unwrap()).unwrap();
        assert_eq!(parsed, serde_json::json!({}));
        // ...and resetting an override to the default removes it again.
        store
            .set("demo", "timeout_secs", ConfigValue::Integer(45))
            .await
            .unwrap();
        store
            .set("demo", "timeout_secs", ConfigValue::Integer(30))
            .await
            .unwrap();
        let parsed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(store.overrides_path()).unwrap()).unwrap();
        assert_eq!(parsed, serde_json::json!({}));
    }

    #[tokio::test]
    async fn missing_or_corrupt_file_falls_back_to_defaults() {
        let temp = tempfile::tempdir().unwrap();
        // Missing file.
        let store = FileConfigStore::open(temp.path()).unwrap();
        register(&store).await;
        assert_eq!(
            store.get("demo", "timeout_secs").await.unwrap(),
            ConfigValue::Integer(30)
        );

        // Corrupt file: opening must succeed and expose defaults, not panic.
        let path = temp.path().join(CONFIG_DIR).join(OVERRIDES_FILE);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{ this is not valid json").unwrap();
        let store = FileConfigStore::open(temp.path()).unwrap();
        register(&store).await;
        assert_eq!(
            store.get("demo", "timeout_secs").await.unwrap(),
            ConfigValue::Integer(30)
        );
    }

    #[tokio::test]
    async fn concurrent_writes_do_not_corrupt_the_file() {
        let temp = tempfile::tempdir().unwrap();
        let store = Arc::new(FileConfigStore::open(temp.path()).unwrap());
        register(&store).await;
        let mut tasks = Vec::new();
        for index in 0..32i64 {
            let store = store.clone();
            tasks.push(tokio::spawn(async move {
                store
                    .set("demo", "timeout_secs", ConfigValue::Integer(1 + index % 60))
                    .await
                    .unwrap();
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        let raw = fs::read_to_string(store.overrides_path()).unwrap();
        let parsed: OverrideMap = serde_json::from_str(&raw).expect("file must stay valid JSON");
        assert!(parsed
            .get("demo")
            .and_then(|map| map.get("timeout_secs"))
            .is_some());
    }

    #[tokio::test]
    async fn validation_and_masking_match_the_memory_store() {
        let temp = tempfile::tempdir().unwrap();
        let store = FileConfigStore::open(temp.path()).unwrap();
        register(&store).await;
        assert!(matches!(
            store
                .set("demo", "timeout_secs", ConfigValue::Integer(100))
                .await,
            Err(ConfigError::ValidationError { .. })
        ));
        store
            .set("demo", "api_token", ConfigValue::String("hunter2".into()))
            .await
            .unwrap();
        let masked = store.export_all(true).await.unwrap();
        assert_eq!(
            masked["demo"]["api_token"],
            ConfigValue::String("******".into())
        );
        let raw = store.export_all(false).await.unwrap();
        assert_eq!(raw["demo"]["api_token"], ConfigValue::String("hunter2".into()));
    }
}
