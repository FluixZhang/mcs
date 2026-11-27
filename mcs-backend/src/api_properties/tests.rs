use super::*;
use crate::application::{ApplicationConfig, ApplicationStore, ProcessInspector, SqliteStore};
use crate::installer::types::LaunchSpec;
use crate::instance::InstanceMetadata;

struct NoopInspector;
impl ProcessInspector for NoopInspector {
    fn ensure_stopped(&self, _: &std::path::Path) -> Result<(), AppError> {
        Ok(())
    }
    fn identity(&self, _: u32) -> Option<String> {
        None
    }
}

fn metadata(id: &str, dir: &std::path::Path, java: &std::path::Path, mc_version: &str) -> InstanceMetadata {
    InstanceMetadata {
        id: id.into(),
        name: id.into(),
        mc_version: mc_version.into(),
        loader: None,
        loader_version: None,
        instance_dir: dir.to_path_buf(),
        launch_spec: LaunchSpec {
            working_dir: dir.to_path_buf(),
            java_path: java.to_path_buf(),
            jvm_args: vec!["-jar".into(), "server.jar".into()],
            env: HashMap::new(),
        },
        jvm_options: None,
        state: InstanceState::Stopped,
        pid: None,
        modpack_info: None,
        created_at: "1".into(),
        updated_at: "1".into(),
    }
}

struct Fixture {
    app: Arc<Application>,
    store: Arc<dyn ApplicationStore>,
    dir: std::path::PathBuf,
    _temp: tempfile::TempDir,
}

/// Build an application with a single instance `id` at `mc_version`, seeded
/// with the given `server.properties` (or none). No Java or network needed.
async fn fixture(id: &str, mc_version: &str, properties: Option<&str>) -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let instances_root = root.join("instances");
    let java_root = root.join("java");
    std::fs::create_dir_all(&instances_root).unwrap();
    std::fs::create_dir_all(&java_root).unwrap();
    let java = java_root.join("java");
    std::fs::write(&java, b"#!/bin/sh\nexit 0\n").unwrap();
    let config = ApplicationConfig {
        database_path: root.join("state/db.sqlite"),
        instances_root: instances_root.clone(),
        java_roots: vec![java_root],
    };
    let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());

    let dir = instances_root.join(id);
    std::fs::create_dir_all(&dir).unwrap();
    if let Some(content) = properties {
        std::fs::write(dir.join(PROPERTIES_FILE), content).unwrap();
    }
    store
        .insert_instance(StoredInstance {
            metadata: metadata(id, &dir, &java, mc_version),
            last_error: None,
            recovery_required: false,
        })
        .await
        .unwrap();
    let app = Application::initialize_with_inspector(
        config,
        store.clone() as Arc<dyn ApplicationStore>,
        Arc::new(NoopInspector),
    )
    .await
    .unwrap();
    Fixture {
        app,
        store: store as Arc<dyn ApplicationStore>,
        dir,
        _temp: temp,
    }
}

async fn set_state(store: &Arc<dyn ApplicationStore>, id: &str, state: InstanceState) {
    let mut instance = store.get_instance(id).await.unwrap();
    instance.metadata.state = state;
    store.save_instance(instance).await.unwrap();
}

async fn set_recovery_required(store: &Arc<dyn ApplicationStore>, id: &str, required: bool) {
    let mut instance = store.get_instance(id).await.unwrap();
    instance.recovery_required = required;
    store.save_instance(instance).await.unwrap();
}

fn state(app: Arc<Application>) -> Arc<PropertiesState> {
    Arc::new(PropertiesState { app })
}

fn updates(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
        .collect()
}

fn read_file(dir: &std::path::Path) -> String {
    std::fs::read_to_string(dir.join(PROPERTIES_FILE)).unwrap()
}

// ---- pure parsing / preservation ------------------------------------

#[test]
fn parse_preserves_comments_order_blank_lines_and_duplicates() {
    let content = "# header\n\nserver-port=25565\n# note\nmotd=Hello\nmax-players=20\nmax-players=25\n";
    let parsed = ParsedFile::parse(content);
    assert_eq!(parsed.lines.len(), 7);
    assert_eq!(parsed.values.get("server-port").unwrap(), "25565");
    assert_eq!(parsed.values.get("motd").unwrap(), "Hello");
    // Last occurrence wins (Java Properties semantics).
    assert_eq!(parsed.values.get("max-players").unwrap(), "25");

    let out = apply_updates(&parsed, &[("max-players".into(), "30".into())]);
    assert_eq!(
        out,
        "# header\n\nserver-port=25565\n# note\nmotd=Hello\nmax-players=30\nmax-players=30\n"
    );
}

#[test]
fn apply_updates_appends_absent_key_and_keeps_neighbours_byte_for_byte() {
    let content = "# Minecraft server properties\nmax-players=20\npause-when-empty-seconds=0\nmotd=Hello\n";
    let parsed = ParsedFile::parse(content);
    let out = apply_updates(&parsed, &[("max-players".into(), "30".into())]);
    // The `pause-when-empty-seconds` line and both of its neighbours are
    // byte-for-byte identical.
    assert_eq!(
        out,
        "# Minecraft server properties\nmax-players=30\npause-when-empty-seconds=0\nmotd=Hello\n"
    );

    // A key absent from the file is appended.
    let out = apply_updates(&parsed, &[("view-distance".into(), "8".into())]);
    assert!(out.ends_with("motd=Hello\nview-distance=8\n"), "{out}");

    // A file without a trailing newline still gets a clean append.
    let parsed = ParsedFile::parse("server-port=25565");
    let out = apply_updates(&parsed, &[("max-players".into(), "30".into())]);
    assert_eq!(out, "server-port=25565\nmax-players=30\n");
}

#[test]
fn apply_updates_preserves_spacing_around_separator() {
    let parsed = ParsedFile::parse("server-port = 25565\n");
    let out = apply_updates(&parsed, &[("server-port".into(), "25566".into())]);
    assert_eq!(out, "server-port = 25566\n");
}

// ---- escaping / unescaping (file format only) ------------------------

#[test]
fn unescape_matches_java_properties_load() {
    assert_eq!(unescape_property_value("minecraft\\:normal"), "minecraft:normal");
    assert_eq!(unescape_property_value("bclib\\:normal"), "bclib:normal");
    assert_eq!(unescape_property_value("a\\=b"), "a=b");
    assert_eq!(unescape_property_value("a\\\\b"), "a\\b");
    assert_eq!(unescape_property_value("a\\tb"), "a\tb");
    assert_eq!(unescape_property_value("a\\nb"), "a\nb");
    assert_eq!(unescape_property_value("a\\rb"), "a\rb");
    assert_eq!(unescape_property_value("a\\fb"), "a\u{000C}b");
    assert_eq!(unescape_property_value("\\u4e2d\\u6587"), "中文");
    // A leading `\ ` is a literal space; an interior `\ ` too.
    assert_eq!(unescape_property_value("\\ leading"), " leading");
    assert_eq!(unescape_property_value("a\\ b"), "a b");
    // Unknown escapes drop the backslash (java.util.Properties semantics).
    assert_eq!(unescape_property_value("a\\#b"), "a#b");
    // No escapes: returned verbatim, including a plain integer.
    assert_eq!(unescape_property_value("0"), "0");
    assert_eq!(unescape_property_value("A Minecraft Server"), "A Minecraft Server");
}

#[test]
fn escape_writes_separators_backslash_and_leading_space() {
    assert_eq!(escape_property_value("minecraft:normal"), "minecraft\\:normal");
    assert_eq!(escape_property_value("bclib:normal"), "bclib\\:normal");
    assert_eq!(escape_property_value("a\\b"), "a\\\\b");
    assert_eq!(escape_property_value(" leading"), "\\ leading");
    // Interior spaces stay literal (Java escapes only the leading one for
    // value positions); `=` and non-ASCII are written verbatim.
    assert_eq!(escape_property_value("a b"), "a b");
    assert_eq!(escape_property_value("a=b"), "a=b");
    assert_eq!(escape_property_value("中文"), "中文");
    assert_eq!(escape_property_value("0"), "0");
}

#[test]
fn escape_unescape_round_trips_a_logical_value() {
    for logical in ["minecraft:normal", "bclib:normal", "a\\b:c", " leading", "plain"] {
        assert_eq!(unescape_property_value(&escape_property_value(logical)), logical, "{logical}");
    }
}

#[tokio::test]
async fn read_unescapes_sequences_in_the_json_view() {
    let fixture = fixture(
        "srv",
        "1.19.2",
        Some("level-type=minecraft\\:normal\nmotd=a\\=b\nlevel-name=a\\\\b\nlevel-seed=a\\tb\n"),
    )
    .await;
    let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
        .await
        .unwrap();
    let value = |key: &str| {
        view.entries
            .iter()
            .find(|entry| entry.key == key)
            .unwrap()
            .value
            .clone()
    };
    assert_eq!(value("level-type").as_deref(), Some("minecraft:normal"));
    assert_eq!(value("motd").as_deref(), Some("a=b"));
    assert_eq!(value("level-name").as_deref(), Some("a\\b"));
    assert_eq!(value("level-seed").as_deref(), Some("a\tb"));
    // The logical value now matches the enum option the dropdown renders.
    let level_type = view.entries.iter().find(|entry| entry.key == "level-type").unwrap();
    assert!(level_type
        .options
        .as_ref()
        .unwrap()
        .iter()
        .any(|option| option.value == "minecraft:normal"));
}

#[tokio::test]
async fn read_unescapes_unicode_and_leading_space_in_the_json_view() {
    let fixture = fixture("srv", "1.20.1", Some("motd=\\u4e2d\\u6587\nlevel-name=\\ leading\n")).await;
    let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
        .await
        .unwrap();
    let value = |key: &str| {
        view.entries
            .iter()
            .find(|entry| entry.key == key)
            .unwrap()
            .value
            .clone()
    };
    assert_eq!(value("motd").as_deref(), Some("中文"));
    assert_eq!(value("level-name").as_deref(), Some(" leading"));
}

#[tokio::test]
async fn put_escapes_separators_and_backslash() {
    let fixture = fixture("srv", "1.19.2", Some("level-type=minecraft\\:normal\n")).await;
    let _ = put_properties(
        State(state(fixture.app.clone())),
        Path("srv".into()),
        Ok(Json(UpdateRequest {
            updates: updates(&[("level-type", "bclib:normal"), ("motd", "a\\b")]),
        })),
    )
    .await
    .unwrap();
    let file = read_file(&fixture.dir);
    // `:` is escaped; a literal backslash is doubled.
    assert!(file.contains("level-type=bclib\\:normal"), "{file}");
    assert!(file.contains("motd=a\\\\b"), "{file}");
}

/// A logical leading space is written as `\ ` (the String validator trims,
/// so this is exercised through the byte-preserving rewrite directly).
#[test]
fn write_escapes_a_leading_space() {
    let parsed = ParsedFile::parse("level-name=old\n");
    let out = apply_updates(&parsed, &[("level-name".into(), " leading".into())]);
    assert_eq!(out, "level-name=\\ leading\n");
}

/// Read a logical value and PUT exactly that back: the file must be
/// byte-for-byte identical (no double escaping, no added escapes).
#[tokio::test]
async fn logical_round_trip_is_byte_identical() {
    for original in [
        "# modern\nlevel-type=minecraft\\:normal\nlevel-name=world\nmotd=Hi\n",
        "level-type=bclib\\:normal\n",
        "# modded namespace\nlevel-type=bclib\\:normal\nlevel-seed=42\n",
    ] {
        let fixture = fixture("srv", "1.19.2", Some(original)).await;
        let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
            .await
            .unwrap();
        let logical = view
            .entries
            .iter()
            .find(|entry| entry.key == "level-type")
            .unwrap()
            .value
            .clone()
            .unwrap();
        let _ = put_properties(
            State(state(fixture.app.clone())),
            Path("srv".into()),
            Ok(Json(UpdateRequest {
                updates: updates(&[("level-type", logical.as_str())]),
            })),
        )
        .await
        .unwrap();
        assert_eq!(read_file(&fixture.dir), original, "original: {original:?}");
    }
}

#[tokio::test]
async fn raw_endpoints_return_the_escaped_file_verbatim() {
    let original = "level-type=minecraft\\:normal\nbclib.extra=bclib\\:normal\n";
    let fixture = fixture("srv", "1.19.2", Some(original)).await;
    let Json(raw) = get_raw(State(state(fixture.app.clone())), Path("srv".into()))
        .await
        .unwrap();
    assert_eq!(raw.content, original);
    // A structured PUT that happens to rewrite a line with the same logical
    // value leaves the raw file byte-identical.
    let _ = put_properties(
        State(state(fixture.app.clone())),
        Path("srv".into()),
        Ok(Json(UpdateRequest {
            updates: updates(&[("level-type", "minecraft:normal")]),
        })),
    )
    .await
    .unwrap();
    let Json(raw2) = get_raw(State(state(fixture.app.clone())), Path("srv".into()))
        .await
        .unwrap();
    assert_eq!(raw2.content, original);
    assert_eq!(read_file(&fixture.dir), original);
}

#[tokio::test]
async fn validation_uses_logical_values() {
    // Logical and already-escaped forms both accept and normalize to the
    // canonical option; the file gets the escaped form.
    let modern = fixture("srv", "1.19.2", Some("level-type=minecraft:normal\n")).await;
    for input in ["minecraft:flat", "minecraft\\:flat"] {
        let _ = put_properties(
            State(state(modern.app.clone())),
            Path("srv".into()),
            Ok(Json(UpdateRequest {
                updates: updates(&[("level-type", input)]),
            })),
        )
        .await
        .unwrap();
        assert_eq!(read_file(&modern.dir), "level-type=minecraft\\:flat\n");
    }

    // A value wrong for the version is still rejected with a 400 and the
    // file is untouched.
    let legacy = fixture("legacy", "1.7.10", Some("gamemode=0\n")).await;
    let error = put_properties(
        State(state(legacy.app.clone())),
        Path("legacy".into()),
        Ok(Json(UpdateRequest {
            updates: updates(&[("gamemode", "survival")]),
        })),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, ApiError::Invalid { .. }));
    assert_eq!(read_file(&legacy.dir), "gamemode=0\n");
}

/// A 1.7.10 file with `gamemode=0` still reads as the logical `0` (no
/// spurious unescaping of an ordinary digit).
#[tokio::test]
async fn legacy_gamemode_zero_still_reads_as_zero() {
    let fixture = fixture("srv", "1.7.10", Some("gamemode=0\ndifficulty=1\n")).await;
    let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
        .await
        .unwrap();
    let value = |key: &str| {
        view.entries
            .iter()
            .find(|entry| entry.key == key)
            .unwrap()
            .value
            .clone()
    };
    assert_eq!(value("gamemode").as_deref(), Some("0"));
    assert_eq!(value("difficulty").as_deref(), Some("1"));
}

// ---- GET ------------------------------------------------------------

#[tokio::test]
async fn get_returns_schema_entries_and_absent_key_is_null() {
    let fixture = fixture(
        "srv",
        "1.20.4",
        Some("# c\nmax-players=20\nonline-mode=true\nrcon.password=secret\n"),
    )
    .await;
    let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
        .await
        .unwrap();

    assert_eq!(view.instance_id, "srv");
    assert_eq!(view.mc_version, "1.20.4");
    assert!(view.widget_support.supported);
    assert!(view.file.exists);
    assert!(view.file.size > 0);

    let max_players = view.entries.iter().find(|entry| entry.key == "max-players").unwrap();
    assert_eq!(max_players.value.as_deref(), Some("20"));
    assert!(max_players.present);
    assert!(max_players.important);
    assert_eq!(max_players.bounds.as_ref().unwrap().min, 0);
    assert!(max_players.options.is_none());

    // Absent key: present=false, value=null.
    let level_seed = view.entries.iter().find(|entry| entry.key == "level-seed").unwrap();
    assert!(!level_seed.present);
    assert!(level_seed.value.is_none());

    // Sensitive key: value masked, has_value reported.
    let rcon = view.entries.iter().find(|entry| entry.key == "rcon.password").unwrap();
    assert!(rcon.sensitive);
    assert!(rcon.value.is_none());
    assert!(rcon.has_value);
    assert!(rcon.present);

    // Enum entries carry options.
    let difficulty = view.entries.iter().find(|entry| entry.key == "difficulty").unwrap();
    assert!(difficulty.options.as_ref().unwrap().iter().any(|option| option.value == "peaceful"));

    // Serialized shape matches the frontend contract.
    let value = serde_json::to_value(&max_players).unwrap();
    assert_eq!(value["type"], "int");
    assert_eq!(value["group"], "gameplay");
    assert_eq!(value["has_value"], false);
    assert!(value["bounds"]["min"].is_number());
}

#[tokio::test]
async fn sensitive_with_empty_value_reports_has_value_false() {
    let fixture = fixture("srv", "1.20.4", Some("rcon.password=\n")).await;
    let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
        .await
        .unwrap();
    let rcon = view.entries.iter().find(|entry| entry.key == "rcon.password").unwrap();
    assert!(rcon.present);
    assert!(!rcon.has_value);
}

#[tokio::test]
async fn unknown_keys_are_listed_in_first_seen_order() {
    let fixture = fixture(
        "srv",
        "1.20.4",
        Some("some.custom.key=1\nmax-players=20\nanother.custom=2\nsome.custom.key=3\n"),
    )
    .await;
    let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
        .await
        .unwrap();
    assert_eq!(view.unknown_keys, vec!["some.custom.key", "another.custom"]);
}

#[tokio::test]
async fn missing_file_is_reported_as_absent() {
    let fixture = fixture("srv", "1.20.4", None).await;
    let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
        .await
        .unwrap();
    assert!(!view.file.exists);
    assert!(view.entries.iter().all(|entry| !entry.present));
}

#[tokio::test]
async fn serialized_entry_matches_the_frontend_contract() {
    let fixture = fixture(
        "srv",
        "1.20.4",
        Some("max-players=20\nonline-mode=false\nrcon.password=secret\nsome.custom=1\n"),
    )
    .await;
    let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
        .await
        .unwrap();
    let json = serde_json::to_value(&view).unwrap();

    // Top-level shape.
    assert_eq!(
        json.as_object().unwrap().keys().cloned().collect::<Vec<_>>(),
        vec![
            "entries",
            "file",
            "instance_id",
            "mc_version",
            "unknown_keys",
            "widget_support"
        ]
    );
    assert_eq!(json["widget_support"], json!({"supported": true, "reason": null}));
    assert!(json["file"]["exists"].as_bool().unwrap());
    assert!(json["file"]["size"].is_number());
    assert!(json["file"]["modified_ms"].is_number());
    assert_eq!(json["unknown_keys"], json!(["some.custom"]));

    // Int entry.
    let max_players = json["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["key"] == "max-players")
        .unwrap();
    assert_eq!(max_players["type"], "int");
    assert_eq!(max_players["group"], "gameplay");
    assert_eq!(max_players["value"], "20");
    assert_eq!(max_players["default"], "20");
    assert_eq!(max_players["present"], true);
    assert_eq!(max_players["sensitive"], false);
    assert_eq!(max_players["has_value"], false);
    assert_eq!(max_players["requires_restart"], true);
    assert_eq!(max_players["bounds"], json!({"min": 0, "max": 2147483647}));
    assert_eq!(max_players["options"], serde_json::Value::Null);

    // Sensitive entry: plaintext withheld, has_value set.
    let rcon = json["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["key"] == "rcon.password")
        .unwrap();
    assert_eq!(rcon["value"], serde_json::Value::Null);
    assert_eq!(rcon["has_value"], true);
    assert_eq!(rcon["sensitive"], true);

    // Enum entry carries labelled options.
    let difficulty = json["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["key"] == "difficulty")
        .unwrap();
    assert_eq!(difficulty["type"], "enum");
    assert_eq!(difficulty["bounds"], serde_json::Value::Null);
    assert_eq!(difficulty["options"][0], json!({"value": "peaceful", "label": "和平"}));

    // Evidence for the report.
    println!("MAX_PLAYERS={}", serde_json::to_string(max_players).unwrap());
    println!("RCON={}", serde_json::to_string(rcon).unwrap());
    println!("WIDGET={}", serde_json::to_string(&json["widget_support"]).unwrap());
    println!("FILE={}", serde_json::to_string(&json["file"]).unwrap());
}

// ---- widget_support -------------------------------------------------

#[tokio::test]
async fn widget_support_is_false_for_old_and_unparseable_versions() {
    for (id, version) in [("old", "1.6.4"), ("weird", "not-a-version")] {
        let fixture = fixture(id, version, Some("max-players=20\n")).await;
        let Json(view) = get_properties(State(state(fixture.app.clone())), Path(id.into()))
            .await
            .unwrap();
        assert!(!view.widget_support.supported, "{version} must not be supported");
        assert!(view.widget_support.reason.is_some());
        // Entries are still returned (so raw editing can be offered).
        assert!(!view.entries.is_empty());
        assert!(view.entries.iter().all(|entry| !entry.supported));
        assert!(view.entries.iter().all(|entry| entry.unsupported_reason.is_some()));
    }
}

#[tokio::test]
async fn per_entry_support_tracks_the_version() {
    let fixture = fixture("srv", "1.7.10", Some("max-players=20\n")).await;
    let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into()))
        .await
        .unwrap();
    assert!(view.widget_support.supported);
    let simulation = view.entries.iter().find(|entry| entry.key == "simulation-distance").unwrap();
    assert!(!simulation.supported);
    assert!(simulation.unsupported_reason.is_some());
    let max_players = view.entries.iter().find(|entry| entry.key == "max-players").unwrap();
    assert!(max_players.supported);
}

// ---- PUT ------------------------------------------------------------

#[tokio::test]
async fn put_updates_a_key_and_preserves_the_rest_of_the_file() {
    let original = "# header\nmax-players=20\npause-when-empty-seconds=0\nmotd=Hello\n";
    let fixture = fixture("srv", "1.20.4", Some(original)).await;
    let Json(view) = put_properties(
        State(state(fixture.app.clone())),
        Path("srv".into()),
        Ok(Json(UpdateRequest {
            updates: updates(&[("max-players", "30")]),
        })),
    )
    .await
    .unwrap();

    assert_eq!(
        read_file(&fixture.dir),
        "# header\nmax-players=30\npause-when-empty-seconds=0\nmotd=Hello\n"
    );
    let max_players = view.entries.iter().find(|entry| entry.key == "max-players").unwrap();
    assert_eq!(max_players.value.as_deref(), Some("30"));
}

#[tokio::test]
async fn put_appends_a_new_key() {
    let fixture = fixture("srv", "1.20.4", Some("server-port=25565\n")).await;
    let _ = put_properties(
        State(state(fixture.app.clone())),
        Path("srv".into()),
        Ok(Json(UpdateRequest {
            updates: updates(&[("view-distance", "8")]),
        })),
    )
    .await
    .unwrap();
    assert_eq!(read_file(&fixture.dir), "server-port=25565\nview-distance=8\n");
}

#[tokio::test]
async fn put_rejects_int_range_enum_and_unknown_keys_together() {
    let fixture = fixture("srv", "1.20.4", Some("max-players=20\n")).await;
    let error = put_properties(
        State(state(fixture.app.clone())),
        Path("srv".into()),
        Ok(Json(UpdateRequest {
            updates: updates(&[
                ("max-players", "-5"),
                ("difficulty", "impossible"),
                ("totally.unknown", "1"),
            ]),
        })),
    )
    .await
    .unwrap_err();
    let errors = match error {
        ApiError::Invalid { errors, .. } => errors,
        other => panic!("expected validation error, got {other:?}"),
    };
    let keys: Vec<&str> = errors.iter().map(|entry| entry.key.as_str()).collect();
    assert!(keys.contains(&"max-players"));
    assert!(keys.contains(&"difficulty"));
    assert!(keys.contains(&"totally.unknown"));
    // The file is untouched on a rejected write.
    assert_eq!(read_file(&fixture.dir), "max-players=20\n");
}

#[tokio::test]
async fn put_rejects_a_key_unsupported_by_the_version() {
    let fixture = fixture("srv", "1.7.10", Some("max-players=20\n")).await;
    let error = put_properties(
        State(state(fixture.app.clone())),
        Path("srv".into()),
        Ok(Json(UpdateRequest {
            updates: updates(&[("simulation-distance", "8")]),
        })),
    )
    .await
    .unwrap_err();
    match error {
        ApiError::Invalid { errors, .. } => {
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].key, "simulation-distance");
            assert!(errors[0].reason.contains("1.18"));
        }
        other => panic!("expected validation error, got {other:?}"),
    }
}

#[tokio::test]
async fn put_accepts_a_valid_enum_and_normalizes_case() {
    let fixture = fixture("srv", "1.20.4", Some("difficulty=easy\n")).await;
    let _ = put_properties(
        State(state(fixture.app.clone())),
        Path("srv".into()),
        Ok(Json(UpdateRequest {
            updates: updates(&[("difficulty", "HARD")]),
        })),
    )
    .await
    .unwrap();
    assert_eq!(read_file(&fixture.dir), "difficulty=hard\n");
}

fn option_values(view: &PropertiesView, key: &str) -> Vec<&'static str> {
    view.entries
        .iter()
        .find(|entry| entry.key == key)
        .unwrap()
        .options
        .as_ref()
        .unwrap()
        .iter()
        .map(|option| option.value)
        .collect()
}

/// The GET view offers version-appropriate options for the three
/// format-changing keys (the frontend renders these unchanged).
#[tokio::test]
async fn get_offers_version_appropriate_enum_options() {
    let legacy = fixture("srv", "1.7.10", Some("gamemode=0\ndifficulty=1\nlevel-type=DEFAULT\n")).await;
    let Json(view) = get_properties(State(state(legacy.app.clone())), Path("srv".into()))
        .await
        .unwrap();
    assert_eq!(option_values(&view, "gamemode"), vec!["0", "1", "2"]);
    assert_eq!(option_values(&view, "difficulty"), vec!["0", "1", "2", "3"]);
    assert_eq!(
        option_values(&view, "level-type"),
        vec!["DEFAULT", "FLAT", "LARGEBIOMES", "AMPLIFIED", "CUSTOMIZED", "BUFFET", "DEFAULT_1_1"]
    );

    // 1.13–1.15.2: the dropdown shows every value the API accepts,
    // including the CUSTOMIZED/BUFFET/DEFAULT_1_1 only removed in 1.16.
    for version in ["1.13.2", "1.14.4", "1.15.2"] {
        let mid = fixture("srv-mid", version, Some("level-type=DEFAULT\n")).await;
        let Json(view) = get_properties(State(state(mid.app.clone())), Path("srv-mid".into()))
            .await
            .unwrap();
        assert_eq!(
            option_values(&view, "level-type"),
            vec!["DEFAULT", "FLAT", "LARGEBIOMES", "AMPLIFIED", "CUSTOMIZED", "BUFFET", "DEFAULT_1_1"],
            "1.13–1.15.2 displayed set"
        );
    }

    // 1.16–1.18.2: CUSTOMIZED is gone; only the four remain.
    for version in ["1.16.5", "1.17.1", "1.18.2"] {
        let late = fixture("srv-late", version, Some("level-type=DEFAULT\n")).await;
        let Json(view) = get_properties(State(state(late.app.clone())), Path("srv-late".into()))
            .await
            .unwrap();
        assert_eq!(
            option_values(&view, "level-type"),
            vec!["DEFAULT", "FLAT", "LARGEBIOMES", "AMPLIFIED"],
            "1.16–1.18.2 displayed set"
        );
    }

    let modern = fixture("srv2", "1.20.1", Some("gamemode=survival\n")).await;
    let Json(view) = get_properties(State(state(modern.app.clone())), Path("srv2".into()))
        .await
        .unwrap();
    assert_eq!(
        option_values(&view, "gamemode"),
        vec!["survival", "creative", "adventure", "spectator"]
    );
    assert_eq!(
        option_values(&view, "level-type"),
        vec!["minecraft:normal", "minecraft:flat", "minecraft:large_biomes", "minecraft:amplified", "minecraft:single_biome_surface"]
    );
}

/// A modern string value on a legacy instance is a `400` with a Chinese
/// reason naming the version.
#[tokio::test]
async fn put_rejects_modern_gamemode_on_legacy_version() {
    let fixture = fixture("srv", "1.7.10", Some("gamemode=0\n")).await;
    let error = put_properties(
        State(state(fixture.app.clone())),
        Path("srv".into()),
        Ok(Json(UpdateRequest {
            updates: updates(&[("gamemode", "survival")]),
        })),
    )
    .await
    .unwrap_err();
    match error {
        ApiError::Invalid { errors, .. } => {
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].key, "gamemode");
            assert!(errors[0].reason.contains("1.7.10"), "{}", errors[0].reason);
            assert!(
                errors[0].reason.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
                "{}",
                errors[0].reason
            );
        }
        other => panic!("expected validation error, got {other:?}"),
    }
    // The file is untouched on a rejected write.
    assert_eq!(read_file(&fixture.dir), "gamemode=0\n");
}

/// The legacy numeric form is documented as still accepted from 1.14.
#[tokio::test]
async fn put_accepts_legacy_numeric_gamemode_on_modern_version() {
    let fixture = fixture("srv", "1.20.1", Some("gamemode=survival\n")).await;
    let _ = put_properties(
        State(state(fixture.app.clone())),
        Path("srv".into()),
        Ok(Json(UpdateRequest {
            updates: updates(&[("gamemode", "0")]),
        })),
    )
    .await
    .unwrap();
    assert_eq!(read_file(&fixture.dir), "gamemode=0\n");
}

/// 1.19+ accepts a modded `namespace:path` world preset id.
#[tokio::test]
async fn put_accepts_custom_preset_id_on_1_19() {
    let fixture = fixture("srv", "1.19.2", Some("level-type=minecraft:normal\n")).await;
    let _ = put_properties(
        State(state(fixture.app.clone())),
        Path("srv".into()),
        Ok(Json(UpdateRequest {
            updates: updates(&[("level-type", "bclib:normal")]),
        })),
    )
    .await
    .unwrap();
    assert_eq!(read_file(&fixture.dir), "level-type=bclib\\:normal\n");
}

#[tokio::test]
async fn put_allows_running_and_is_refused_while_transitioning() {
    let fixture = fixture("srv", "1.20.4", Some("max-players=20\n")).await;

    // `Stopped`, a live `Running` instance and a genuinely dead `Crashed`
    // instance are all writable. The server reads `server.properties` only
    // at startup, so a change to a Running instance takes effect on its
    // next restart.
    for (lifecycle, value) in [
        (InstanceState::Stopped, "30"),
        (InstanceState::Running, "31"),
        (InstanceState::Crashed, "32"),
    ] {
        set_state(&fixture.store, "srv", lifecycle).await;
        let _ = put_properties(
            State(state(fixture.app.clone())),
            Path("srv".into()),
            Ok(Json(UpdateRequest {
                updates: updates(&[("max-players", value)]),
            })),
        )
        .await
        .unwrap_or_else(|error| panic!("{lifecycle:?} must be writable, got {error:?}"));
    }
    assert_eq!(read_file(&fixture.dir), "max-players=32\n");

    // Only the two transitional states are a 409 and leave the file alone.
    for blocked in [InstanceState::Starting, InstanceState::Stopping] {
        set_state(&fixture.store, "srv", blocked).await;
        let error = put_properties(
            State(state(fixture.app.clone())),
            Path("srv".into()),
            Ok(Json(UpdateRequest {
                updates: updates(&[("max-players", "99")]),
            })),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, ApiError::App(AppError::Conflict(_))), "{blocked:?}");
    }
    assert_eq!(read_file(&fixture.dir), "max-players=32\n");
}

#[tokio::test]
async fn put_refuses_crashed_with_recovery_required() {
    let fixture = fixture("srv", "1.20.4", Some("max-players=20\n")).await;
    set_state(&fixture.store, "srv", InstanceState::Crashed).await;
    set_recovery_required(&fixture.store, "srv", true).await;
    let error = put_properties(
        State(state(fixture.app.clone())),
        Path("srv".into()),
        Ok(Json(UpdateRequest {
            updates: updates(&[("max-players", "30")]),
        })),
    )
    .await
    .unwrap_err();
    match error {
        ApiError::App(AppError::Conflict(message)) => {
            assert!(message.contains("恢复"), "{message}");
        }
        other => panic!("expected conflict, got {other:?}"),
    }
    assert_eq!(read_file(&fixture.dir), "max-players=20\n");
}

#[tokio::test]
async fn unknown_instance_is_not_found() {
    let fixture = fixture("srv", "1.20.4", Some("max-players=20\n")).await;
    let error = get_properties(State(state(fixture.app.clone())), Path("ghost".into()))
        .await
        .unwrap_err();
    assert!(matches!(error, ApiError::App(AppError::NotFound)));
}

// ---- error shapes ---------------------------------------------------

#[tokio::test]
async fn error_bodies_have_the_documented_shape() {
    use axum::body::to_bytes;

    let response = ApiError::invalid_entries(vec![InvalidEntry {
        key: "max-players".into(),
        reason: "不能小于 0".into(),
    }])
    .into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"], "invalid_request");
    assert_eq!(body["errors"][0]["key"], "max-players");
    assert_eq!(body["errors"][0]["reason"], "不能小于 0");
    println!("VALIDATION_ERROR={}", serde_json::to_string(&body).unwrap());

    let response = ApiError::App(AppError::Conflict("实例正在启动或停止中".into())).into_response();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    println!("CONFLICT_ERROR={}", serde_json::to_string(&body).unwrap());
}

// ---- raw ------------------------------------------------------------

#[tokio::test]
async fn raw_get_and_put_round_trip_with_validated_false() {
    let fixture = fixture("srv", "1.20.4", Some("max-players=20\n")).await;
    let Json(raw) = get_raw(State(state(fixture.app.clone())), Path("srv".into()))
        .await
        .unwrap();
    assert_eq!(raw.content, "max-players=20\n");
    assert_eq!(raw.line_count, 1);

    let Json(saved) = put_raw(
        State(state(fixture.app.clone())),
        Path("srv".into()),
        Ok(Json(RawUpdateRequest {
            content: "# raw edit\nmax-players=99\n".into(),
        })),
    )
    .await
    .unwrap();
    assert!(!saved.validated);
    assert_eq!(saved.content, "# raw edit\nmax-players=99\n");
    assert_eq!(read_file(&fixture.dir), "# raw edit\nmax-players=99\n");
}

#[tokio::test]
async fn world_name_is_locked_in_widgets_and_raw_writes_cannot_bypass_it() {
    let fixture = fixture("srv", "1.20.4", Some("level-name=world\nmotd=before\n")).await;
    let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into())).await.unwrap();
    let entry = view.entries.iter().find(|entry| entry.key == "level-name").unwrap();
    assert!(entry.read_only);
    for value in ["world", "other"] {
        assert!(put_properties(State(state(fixture.app.clone())), Path("srv".into()), Ok(Json(UpdateRequest {
            updates: updates(&[("level-name", value)]),
        }))).await.is_err());
    }
    for content in ["level-name=DO_NOT_LEAK\n", "level-name=world \n", "level\\u002dname=DO_NOT_LEAK\n", "level-name=world\nlevel\\u002dname=DO_NOT_LEAK\n", "level-name=\n"] {
        let error = put_raw(State(state(fixture.app.clone())), Path("srv".into()), Ok(Json(RawUpdateRequest { content: content.into() }))).await.unwrap_err();
        assert!(!format!("{error:?}").contains("DO_NOT_LEAK"));
        assert_eq!(read_file(&fixture.dir), "level-name=world\nmotd=before\n");
    }
    // Explicitly restoring world (including a legacy non-default file) is possible in the raw editor.
    std::fs::write(fixture.dir.join(PROPERTIES_FILE), "level-name=old-world\n").unwrap();
    let content = "level-name=world\nmod.custom=anything\nserver-port=invalid\n";
    let _ = put_raw(State(state(fixture.app.clone())), Path("srv".into()), Ok(Json(RawUpdateRequest { content: content.into() }))).await.unwrap();
    assert_eq!(read_file(&fixture.dir), content);
    assert!(crate::properties_validation::validate(content, "1.20.4").is_err());
}

#[tokio::test]
async fn effective_escaped_values_are_displayed_and_unsafe_widget_rewrites_are_rejected() {
    let original = "max-players=20\nmax\\u002dplayers=30\nlevel\\u002dname=world\n";
    let fixture = fixture("srv", "1.20.4", Some(original)).await;
    let Json(view) = get_properties(State(state(fixture.app.clone())), Path("srv".into())).await.unwrap();
    assert_eq!(view.entries.iter().find(|entry| entry.key == "max-players").unwrap().value.as_deref(), Some("30"));
    assert_eq!(view.entries.iter().find(|entry| entry.key == "level-name").unwrap().value.as_deref(), Some("world"));
    assert!(put_properties(State(state(fixture.app.clone())), Path("srv".into()), Ok(Json(UpdateRequest {
        updates: updates(&[("max-players", "40")]),
    }))).await.is_err());
    assert_eq!(read_file(&fixture.dir), original);
}

#[test]
fn raw_validation_rejects_empty_nul_bad_line_and_oversize() {
    assert!(validate_raw_content("").is_err());
    assert!(validate_raw_content("max-players=20\0\n").is_err());
    assert!(validate_raw_content("this is not a kv line\n").is_err());
    assert!(validate_raw_content("=missing-key\n").is_err());
    // Comments and blank lines are fine; key=value with empty value is fine.
    assert!(validate_raw_content("# c\n\nkey=\n").is_ok());

    let oversize = format!("motd={}\n", "a".repeat(MAX_PROPERTIES_BYTES));
    assert!(validate_raw_content(&oversize).is_err());
}

#[tokio::test]
async fn raw_put_allows_running_and_is_refused_while_transitioning() {
    let fixture = fixture("srv", "1.20.4", Some("max-players=20\n")).await;

    // Only the two transitional states are a 409 and leave the file alone.
    for blocked in [InstanceState::Starting, InstanceState::Stopping] {
        set_state(&fixture.store, "srv", blocked).await;
        let error = put_raw(
            State(state(fixture.app.clone())),
            Path("srv".into()),
            Ok(Json(RawUpdateRequest {
                content: "max-players=99\n".into(),
            })),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, ApiError::App(AppError::Conflict(_))), "{blocked:?}");
    }
    assert_eq!(read_file(&fixture.dir), "max-players=20\n");

    // The default `Stopped`, a live `Running` instance and a Crashed
    // instance with a known-dead process are all writable.
    for (lifecycle, content) in [
        (InstanceState::Stopped, "max-players=21\n"),
        (InstanceState::Running, "max-players=22\n"),
        (InstanceState::Crashed, "max-players=23\n"),
    ] {
        set_state(&fixture.store, "srv", lifecycle).await;
        let _ = put_raw(
            State(state(fixture.app.clone())),
            Path("srv".into()),
            Ok(Json(RawUpdateRequest {
                content: content.into(),
            })),
        )
        .await
        .unwrap_or_else(|error| panic!("{lifecycle:?} must be writable, got {error:?}"));
    }
    assert_eq!(read_file(&fixture.dir), "max-players=23\n");

    // The same `Crashed` state awaiting recovery is refused.
    set_recovery_required(&fixture.store, "srv", true).await;
    let error = put_raw(
        State(state(fixture.app.clone())),
        Path("srv".into()),
        Ok(Json(RawUpdateRequest {
            content: "max-players=99\n".into(),
        })),
    )
    .await
    .unwrap_err();
    match error {
        ApiError::App(AppError::Conflict(message)) => assert!(message.contains("恢复"), "{message}"),
        other => panic!("expected conflict, got {other:?}"),
    }
    assert_eq!(read_file(&fixture.dir), "max-players=23\n");
}

#[tokio::test]
async fn raw_put_writes_atomically_and_preserves_crlf() {
    let fixture = fixture("srv", "1.20.4", Some("max-players=20\r\n")).await;
    let _ = put_raw(
        State(state(fixture.app.clone())),
        Path("srv".into()),
        Ok(Json(RawUpdateRequest {
            content: "# keep\r\nmax-players=21\r\n".into(),
        })),
    )
    .await
    .unwrap();
    assert_eq!(read_file(&fixture.dir), "# keep\r\nmax-players=21\r\n");
}
