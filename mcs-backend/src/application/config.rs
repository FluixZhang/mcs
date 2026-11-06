use std::path::PathBuf;

/// Administrator-owned paths. HTTP requests cannot alter these trust boundaries.
#[derive(Clone, Debug)]
pub struct ApplicationConfig {
    pub database_path: PathBuf,
    pub instances_root: PathBuf,
    pub java_roots: Vec<PathBuf>,
}

impl ApplicationConfig {
    pub fn from_env() -> Result<Self, String> {
        let path = |name: &str, default: &str| -> Result<PathBuf, String> {
            let value = match std::env::var(name) {
                Ok(value) if !value.trim().is_empty() => value,
                Ok(_) => return Err(format!("{name} must not be empty")),
                Err(std::env::VarError::NotPresent) => default.into(),
                Err(error) => return Err(format!("{name}: {error}")),
            };
            let path = PathBuf::from(value);
            if !path.is_absolute() { return Err(format!("{name} must be absolute")); }
            Ok(path)
        };
        let roots = std::env::var_os("MCS_JAVA_ROOTS")
            .map(|value| std::env::split_paths(&value).collect())
            .unwrap_or_else(|| vec![PathBuf::from("/data/srv/mcs/data/runtimes/java"), PathBuf::from("/usr/lib/jvm")]);
        let config = Self {
            database_path: path("MCS_DATABASE_PATH", "/data/srv/mcs/data/state/mcs.sqlite3")?,
            instances_root: path("MCS_INSTANCES_ROOT", "/data/srv/mcs/data/instances")?,
            java_roots: roots,
        };
        if config.java_roots.is_empty() || config.java_roots.iter().any(|p| !p.is_absolute()) {
            return Err("MCS_JAVA_ROOTS must contain absolute directories".into());
        }
        Ok(config)
    }
}
