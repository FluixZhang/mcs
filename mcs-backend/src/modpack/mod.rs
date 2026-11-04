pub mod types;

pub use types::*;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn test_modpack_models_serialization() {
        let mut hashes = HashMap::new();
        hashes.insert("sha1".to_string(), "7849fc32ce8499...".to_string());

        let summary = ModpackSummary {
            id: "modrinth:create_plus".to_string(),
            provider: ModpackProvider::Modrinth,
            raw_id: "t1tOiUHZ".to_string(),
            slug: "create_plus".to_string(),
            name: "Create+".to_string(),
            summary: "A technology modpack focused on Create and automation.".to_string(),
            icon_url: Some("https://cdn.modrinth.com/icon.png".to_string()),
            banner_url: None,
            authors: vec![ModpackAuthor {
                name: "AuthorA".to_string(),
                url: Some("https://modrinth.com/user/AuthorA".to_string()),
            }],
            download_count: 52000,
            follows_count: Some(1200),
            categories: vec!["technology".to_string(), "automation".to_string()],
            game_versions: vec!["1.21.1".to_string(), "1.20.1".to_string()],
            loaders: vec![ModLoaderType::NeoForge],
            updated_at: "2026-11-04T12:00:00Z".to_string(),
        };

        let file = ModpackFile {
            file_id: "BSg2ZS8u".to_string(),
            filename: "CreatePlus-6.0.0.mrpack".to_string(),
            size_bytes: 3540285,
            download_url: Some("https://cdn.modrinth.com/...".to_string()),
            is_download_restricted: false,
            hashes,
            server_pack_kind: ServerPackKind::ClientManifestOnly {
                mod_count: 148,
                has_loader_installer: false,
            },
        };

        let json = serde_json::to_string_pretty(&summary).expect("Serialize failed");
        assert!(json.contains("create_plus"));

        let file_json = serde_json::to_string(&file).expect("Serialize file failed");
        assert!(file_json.contains("client_manifest_only"));
    }
}
