use crate::config::types::*;

/// Reject ambiguous raw URL spellings as well as non-HTTP schemes and userinfo.
pub(crate) fn service_setting_valid(key: &str, value: &str) -> bool {
    if key == "fabric_installer_version" {
        if value.eq_ignore_ascii_case("auto") {
            return true;
        }
        return value.len() <= 255 && value.split('.').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    }
    if !key.ends_with("_base_url") && key != "mojang_manifest_url" && key != "prism_commits_url" { return true; }
    let Some((_, rest)) = value.split_once("://") else { return false; };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !authority.is_empty() && !authority.contains('@') && !value.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\')
        && reqwest::Url::parse(value).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https") && url.host().is_some() && url.username().is_empty()
                && url.password().is_none() && url.fragment().is_none() && (key == "mojang_manifest_url" || url.query().is_none())
        })
}

/// 对指定字段定义和待写入的值执行边界校验
pub fn validate_field_value(field: &ConfigFieldDef, value: &ConfigValue) -> Result<(), ConfigError> {
    match (&field.field_type, value) {
        (ConfigFieldType::Boolean, ConfigValue::Boolean(_)) => Ok(()),

        (ConfigFieldType::Integer { min, max }, ConfigValue::Integer(i)) => {
            if let Some(min_val) = min {
                if *i < *min_val {
                    return Err(ConfigError::ValidationError {
                        key: field.key.clone(),
                        reason: format!("Value {} is less than minimum allowed {}", i, min_val),
                    });
                }
            }
            if let Some(max_val) = max {
                if *i > *max_val {
                    return Err(ConfigError::ValidationError {
                        key: field.key.clone(),
                        reason: format!("Value {} exceeds maximum allowed {}", i, max_val),
                    });
                }
            }
            Ok(())
        }

        (ConfigFieldType::Float { min, max }, val) => {
            if let Some(f) = val.as_f64() {
                if let Some(min_val) = min {
                    if f < *min_val {
                        return Err(ConfigError::ValidationError {
                            key: field.key.clone(),
                            reason: format!("Value {} is less than minimum allowed {}", f, min_val),
                        });
                    }
                }
                if let Some(max_val) = max {
                    if f > *max_val {
                        return Err(ConfigError::ValidationError {
                            key: field.key.clone(),
                            reason: format!("Value {} exceeds maximum allowed {}", f, max_val),
                        });
                    }
                }
                Ok(())
            } else {
                Err(ConfigError::ValidationError {
                    key: field.key.clone(),
                    reason: "Expected a float or integer numeric value".into(),
                })
            }
        }

        (ConfigFieldType::String { min_len, max_len }, ConfigValue::String(s)) => {
            if !service_setting_valid(&field.key, s) {
                return Err(ConfigError::ValidationError { key: field.key.clone(), reason: if field.key == "fabric_installer_version" {
                    "Expected a Fabric installer version, not a URL or path"
                } else { "Expected an absolute HTTP(S) service URL without credentials or fragment" }.into() });
            }
            if let Some(min_l) = min_len {
                if s.len() < *min_l {
                    return Err(ConfigError::ValidationError {
                        key: field.key.clone(),
                        reason: format!("String length {} is less than minimum length {}", s.len(), min_l),
                    });
                }
            }
            if let Some(max_l) = max_len {
                if s.len() > *max_l {
                    return Err(ConfigError::ValidationError {
                        key: field.key.clone(),
                        reason: format!("String length {} exceeds maximum length {}", s.len(), max_l),
                    });
                }
            }
            Ok(())
        }

        (ConfigFieldType::Secret, ConfigValue::String(_))
        | (ConfigFieldType::Path, ConfigValue::String(_)) => Ok(()),

        (ConfigFieldType::Enum { options }, ConfigValue::String(s)) => {
            if !options.contains(s) {
                return Err(ConfigError::ValidationError {
                    key: field.key.clone(),
                    reason: format!(
                        "Value '{}' is not a valid option. Allowed: {:?}",
                        s, options
                    ),
                });
            }
            Ok(())
        }

        _ => Err(ConfigError::ValidationError {
            key: field.key.clone(),
            reason: format!(
                "Type mismatch: expected {:?}, got {:?}",
                field.field_type, value
            ),
        }),
    }
}
