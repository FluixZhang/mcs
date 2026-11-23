use std::path::{Path, PathBuf};

/// Administrator-owned paths. HTTP requests cannot alter these trust boundaries.
#[derive(Clone, Debug)]
pub struct ApplicationConfig {
    pub database_path: PathBuf,
    pub instances_root: PathBuf,
    pub java_roots: Vec<PathBuf>,
}

impl ApplicationConfig {
    /// Production mounts the service data directory at `/data`. Operators can
    /// relocate the entire layout, never its individual trust boundaries.
    pub fn from_data_root(root: &Path) -> Result<Self, String> {
        if !root.is_absolute() || root.components().any(|c| c == std::path::Component::ParentDir) {
            return Err("MCS_DATA_PATH must be an absolute directory without '..'".into());
        }
        Ok(Self {
            database_path: root.join("state/mcs.sqlite3"),
            instances_root: root.join("instances"),
            java_roots: vec![root.join("runtimes/java")],
        })
    }

    pub fn from_env() -> Result<Self, String> {
        let root = std::env::var_os("MCS_DATA_PATH").map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/data"));
        Self::from_data_root(&root)
    }

    /// The supplied executable must already be canonical. Do not trust a root
    /// that is itself redirected through a symlink.
    pub fn contains_java(&self, java: &Path) -> bool {
        java.ends_with("java") && java.is_file() && java.canonicalize().ok().as_deref() == Some(java)
            && self.java_roots.iter().any(|root| java.starts_with(root)
                && root.canonicalize().ok().as_ref() == Some(root))
    }

    pub fn data_root(&self) -> &Path {
        self.database_path.parent().and_then(std::path::Path::parent)
            .expect("application database must live in a state directory")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_the_mounted_layout() {
        let config = ApplicationConfig::from_data_root(Path::new("/data")).unwrap();
        assert_eq!(config.database_path, Path::new("/data/state/mcs.sqlite3"));
        assert_eq!(config.instances_root, Path::new("/data/instances"));
        assert_eq!(config.java_roots, [Path::new("/data/runtimes/java")]);
        assert_eq!(config.data_root(), Path::new("/data"));
        for invalid in ["", "relative", "/data/../etc"] {
            assert!(ApplicationConfig::from_data_root(Path::new(invalid)).is_err());
        }
    }
}
