use super::AppError;
use serde::{Deserialize, Serialize};

/// Storage limits are binary gigabytes (GiB); retention always keeps the newest archive.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BackupSettings {
    pub enabled: bool,
    pub interval_minutes: u32,
    pub max_storage_gb: u32,
    pub max_count: u32,
}

impl Default for BackupSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_minutes: 180,
            max_storage_gb: 10,
            max_count: 5,
        }
    }
}

impl BackupSettings {
    pub fn storage_bytes(&self) -> u64 {
        u64::from(self.max_storage_gb) << 30
    }

    pub(super) fn validate(&self) -> Result<(), AppError> {
        if !matches!(self.interval_minutes, 30 | 60 | 120 | 180 | 300 | 480) {
            return Err(AppError::Invalid("Unsupported backup interval".into()));
        }
        if !(1..=1_048_576).contains(&self.max_storage_gb) {
            return Err(AppError::Invalid(
                "Backup storage must be 1–1048576 GiB".into(),
            ));
        }
        if !(1..=1_000_000).contains(&self.max_count) {
            return Err(AppError::Invalid(
                "Backup retention must be 1–1000000 archives".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_settings_defaults_and_validation() {
        let s = BackupSettings::default();
        assert_eq!(
            (s.enabled, s.interval_minutes, s.max_storage_gb, s.max_count),
            (false, 180, 10, 5)
        );
        assert_eq!(s.storage_bytes(), 10 * (1u64 << 30));
        for minutes in [30, 60, 120, 180, 300, 480] {
            assert!(BackupSettings {
                interval_minutes: minutes,
                ..s
            }
            .validate()
            .is_ok());
        }
        for minutes in [0, 1, 59, 90, 240, 481, u32::MAX] {
            assert!(BackupSettings {
                interval_minutes: minutes,
                ..s
            }
            .validate()
            .is_err());
        }
        assert!(BackupSettings { max_count: 0, ..s }.validate().is_err());
        assert!(BackupSettings {
            max_storage_gb: 0,
            ..s
        }
        .validate()
        .is_err());
        assert!(BackupSettings {
            max_count: u32::MAX,
            ..s
        }
        .validate()
        .is_err());
        assert!(BackupSettings {
            max_storage_gb: u32::MAX,
            ..s
        }
        .validate()
        .is_err());
    }
}
