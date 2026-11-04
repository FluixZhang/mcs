use crate::config::types::*;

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
