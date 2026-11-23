//! Size presentation is additive: the durable store, runtime consumers and existing
//! JSON number clients all continue using each setting's original integer unit.
use crate::config::{ConfigFieldDef, ConfigFieldType, ConfigValue};
use serde::Serialize;

const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];

pub(super) fn base_unit(namespace: &str, key: &str) -> Option<usize> {
    match (namespace, key) {
        ("fetcher", "cache_max_size_gb") => Some(3),
        (
            "installer",
            "manual_mod_file_limit_mb"
            | "manual_mod_task_limit_mb"
            | "import_archive_limit_mb"
            | "retained_import_limit_mb"
            | "modrinth_metadata_limit_mb",
        ) => Some(2),
        ("installer", "max_archive_file_bytes" | "max_archive_total_bytes")
        | ("bridge_artifacts", "max_jar_bytes")
        | (crate::relation_settings::NAMESPACE, "max_bytes")
        | ("bridge", "max_frame_bytes") => Some(0),
        _ => None,
    }
}

#[derive(Debug, Serialize)]
pub(super) struct SizeView {
    unit: &'static str,
    value: String,
    default: String,
    min: Option<String>,
    max: Option<String>,
}

pub(super) fn view(
    namespace: &str,
    field: &ConfigFieldDef,
    value: &ConfigValue,
) -> Option<SizeView> {
    let unit = base_unit(namespace, &field.key)?;
    let ConfigFieldType::Integer { min, max } = field.field_type else {
        return None;
    };
    Some(SizeView {
        unit: UNITS[unit],
        value: format_size(value.as_i64()?, unit),
        default: format_size(field.default_value.as_i64()?, unit),
        min: min.map(|n| format_size(n, unit)),
        max: max.map(|n| format_size(n, unit)),
    })
}

// Prefer the largest exact representation with at most three decimal places.
fn format_size(value: i64, base: usize) -> String {
    let bytes = i128::from(value) << (10 * base);
    for (unit, name) in UNITS.iter().enumerate().rev() {
        let factor = 1_i128 << (10 * unit);
        if bytes >= factor && bytes * 1000 % factor == 0 {
            let whole = bytes / factor;
            let fraction = bytes % factor * 1000 / factor;
            if fraction == 0 {
                return format!("{whole} {name}");
            }
            let fraction = format!("{fraction:03}");
            return format!("{whole}.{} {name}", fraction.trim_end_matches('0'));
        }
    }
    format!("{bytes} B")
}

/// Convert a decimal literal exactly, without float rounding or truncation.
/// KB/MB/GB have the same 1024-based meanings used by legacy numeric values.
pub(super) fn parse(text: &str, base: usize) -> Result<i64, &'static str> {
    const INVALID: &str = "请输入非负大小，例如 512 KB、128 MB 或 1.5 GB（按 1024 进位）";
    const OVERFLOW: &str = "大小超出支持的数值范围";
    let text = text.trim();
    let (number, suffix) = text.split_at(
        text.find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(text.len()),
    );
    let unit = match suffix.trim().to_ascii_lowercase().as_str() {
        "" => base,
        "b" => 0,
        "k" | "kb" | "kib" => 1,
        "m" | "mb" | "mib" => 2,
        "g" | "gb" | "gib" => 3,
        "t" | "tb" | "tib" => 4,
        _ => return Err(INVALID),
    };
    let (whole, fraction) = match number.split_once('.') {
        Some((whole, fraction))
            if !fraction.is_empty() && fraction.bytes().all(|b| b.is_ascii_digit()) =>
        {
            (whole, fraction.trim_end_matches('0'))
        }
        Some(_) => return Err(INVALID),
        None => (number, ""),
    };
    if whole.is_empty() {
        return Err(INVALID);
    }
    let digits = format!("{whole}{fraction}")
        .parse::<u128>()
        .map_err(|_| OVERFLOW)?;
    let scale = 10_u128
        .checked_pow(u32::try_from(fraction.len()).map_err(|_| OVERFLOW)?)
        .ok_or(OVERFLOW)?;
    let numerator = digits.checked_mul(1_u128 << (10 * unit)).ok_or(OVERFLOW)?;
    let denominator = scale.checked_mul(1_u128 << (10 * base)).ok_or(OVERFLOW)?;
    if numerator % denominator != 0 {
        return Err("大小须能精确换算为该配置原单位的整数");
    }
    i64::try_from(numerator / denominator).map_err(|_| OVERFLOW)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_ops::{build_entry, prepare_update, register_default_schemas, ConfigUpdate};
    use crate::config::{ConfigStore, FileConfigStore};
    use serde_json::json;

    #[test]
    fn decimal_sizes_are_exact_and_bounded() {
        for (input, base, expected) in [
            ("1.5 GiB", 2, 1536),
            (" 0.125 m ", 0, 131072),
            ("256", 2, 256),
            ("2tb", 3, 2048),
            ("1024 kb", 2, 1),
        ] {
            assert_eq!(parse(input, base), Ok(expected));
        }
        for bad in [
            "",
            "-1 MB",
            "+1 MB",
            "NaN",
            "1.0.0",
            "1e3 MB",
            "1. MB",
            "1 XB",
            "1 MB trailing",
            "0.1 MB",
            "0.01 B",
            "9999999999999999999999999999999999 TB",
        ] {
            assert!(parse(bad, 2).is_err(), "{bad}");
        }
        for base in [0, 2, 3] {
            for n in [0, 1, 3, 1023, 1024, 1536, 1048577, i64::MAX] {
                assert_eq!(parse(&format_size(n, base), base), Ok(n));
            }
        }
    }

    #[tokio::test]
    async fn relation_bytes_use_size_metadata_and_round_trip_in_bytes() {
        use crate::relation_settings::{RelationSettings, NAMESPACE};
        let temp = tempfile::tempdir().unwrap();
        let store = FileConfigStore::open(temp.path()).unwrap();
        register_default_schemas(&store).await;
        let fields = store.get_schema(NAMESPACE).await.unwrap();
        assert_eq!(fields.len(), 6);
        for field in fields {
            let entry = build_entry(NAMESPACE, &field, &field.default_value, &Default::default());
            assert!(entry.mutable && !entry.requires_restart);
            if field.key == "max_bytes" {
                assert_eq!(serde_json::to_value(entry.size).unwrap(), json!({
                    "unit": "B", "value": "8 MB", "default": "8 MB", "min": "1 KB", "max": "64 MB"
                }));
            } else {
                assert!(entry.size.is_none());
            }
        }
        let update = ConfigUpdate { namespace: NAMESPACE.into(), key: "max_bytes".into(), value: json!("2 MiB") };
        let bytes = prepare_update(&store, &update).await.unwrap();
        assert_eq!(bytes, ConfigValue::Integer(2 << 20));
        store.set(NAMESPACE, &update.key, bytes).await.unwrap();
        let reopened = FileConfigStore::open(temp.path()).unwrap();
        register_default_schemas(&reopened).await;
        assert_eq!(RelationSettings::from_store(&reopened).await.max_bytes, 2 << 20);
    }

    #[tokio::test]
    async fn old_integer_overrides_and_friendly_updates_share_the_same_store() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("config");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join("overrides.json"),
            r#"{"installer":{"manual_mod_task_limit_mb":1536}}"#,
        )
        .unwrap();
        let store = FileConfigStore::open(temp.path()).unwrap();
        register_default_schemas(&store).await;
        let key = "manual_mod_task_limit_mb";
        let field = store
            .get_schema("installer")
            .await
            .unwrap()
            .into_iter()
            .find(|f| f.key == key)
            .unwrap();
        let entry = build_entry(
            "installer",
            &field,
            &store.get("installer", key).await.unwrap(),
            &Default::default(),
        );
        assert_eq!(entry.source, "override");
        assert_eq!(entry.value, Some(json!(1536)));
        assert_eq!(
            serde_json::to_value(entry.size).unwrap(),
            json!({"value":"1.5 GB", "default":"2 GB", "unit":"MB", "min":"1 MB", "max":"16 GB"})
        );
        for value in [json!(3072), json!("3 GB")] {
            let update = ConfigUpdate {
                namespace: "installer".into(),
                key: key.into(),
                value,
            };
            let prepared = prepare_update(&store, &update).await.unwrap();
            assert_eq!(prepared, ConfigValue::Integer(3072));
            store.set("installer", key, prepared).await.unwrap();
        }
        for (key, value) in [
            (key, "17 GB"),
            (key, "512 KB"),
            ("max_archive_file_bytes", "0 B"),
            ("default_memory_mb", "4 GB"),
            ("max_archive_entries", "2 KB"),
        ] {
            let update = ConfigUpdate {
                namespace: "installer".into(),
                key: key.into(),
                value: json!(value),
            };
            assert!(prepare_update(&store, &update).await.is_err());
        }
        let reopened = FileConfigStore::open(temp.path()).unwrap();
        register_default_schemas(&reopened).await;
        let limits = crate::installer::file_limits::FileLimits::from_store(&reopened).await;
        assert_eq!(limits.manual_task, 3 << 30);
        for (namespace, key, unit) in [
            ("installer", "max_archive_file_bytes", 0),
            ("installer", "max_archive_total_bytes", 0),
            ("bridge_artifacts", "max_jar_bytes", 0),
            (crate::relation_settings::NAMESPACE, "max_bytes", 0),
            ("fetcher", "cache_max_size_gb", 3),
            ("installer", "manual_mod_file_limit_mb", 2),
            ("installer", "manual_mod_task_limit_mb", 2),
            ("installer", "import_archive_limit_mb", 2),
            ("installer", "retained_import_limit_mb", 2),
            ("installer", "modrinth_metadata_limit_mb", 2),
        ] {
            let schema = store.get_schema(namespace).await.unwrap();
            let field = schema.iter().find(|f| f.key == key).unwrap();
            assert_eq!(
                view(namespace, field, &field.default_value).unwrap().unit,
                UNITS[unit]
            );
        }
    }
}
