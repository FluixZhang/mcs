use super::{AppError, LIFECYCLE_DELAYS};
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RestartSettings {
    pub enabled: bool,
    pub time: String,
    pub delay_seconds: u64,
    pub delay_options: &'static [u64],
    pub timezone: &'static str,
}

impl Default for RestartSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            time: "01:00".into(),
            delay_seconds: 60,
            delay_options: LIFECYCLE_DELAYS,
            timezone: "Asia/Shanghai",
        }
    }
}

impl RestartSettings {
    pub(super) fn validated(
        enabled: bool,
        time: String,
        delay_seconds: u64,
    ) -> Result<Self, AppError> {
        let valid = matches!(time.as_bytes(), [h1, h2, b':', b'0'..=b'5', b'0'..=b'9']
            if matches!((h1,h2), (b'0'..=b'1', b'0'..=b'9') | (b'2', b'0'..=b'3')));
        if !valid {
            return Err(AppError::Invalid(
                "Daily restart time must be HH:mm (00:00–23:59)".into(),
            ));
        }
        if delay_seconds != 0 && !LIFECYCLE_DELAYS.contains(&delay_seconds) {
            return Err(AppError::Invalid("Unsupported lifecycle delay".into()));
        }
        Ok(Self {
            enabled,
            time,
            delay_seconds,
            ..Self::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_canonical_values_even_when_disabled() {
        for time in [
            "9:00",
            " 09:00",
            "09:0",
            "09:00:00",
            "00:60",
            "24:00",
            "０１:００",
            "",
        ] {
            assert!(RestartSettings::validated(false, time.into(), 60).is_err());
        }
        for time in ["00:00", "23:59", "09:01"] {
            assert!(RestartSettings::validated(true, time.into(), 0).is_ok());
        }
        assert!(RestartSettings::validated(true, "00:00".into(), 9).is_err());
    }
}
