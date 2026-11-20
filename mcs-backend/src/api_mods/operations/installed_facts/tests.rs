use super::*;
use crate::modpack::ModLoaderType;

fn jar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::{Cursor, Write};
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        writer.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn fixture() -> (tempfile::TempDir, ModsContext, CachedFile, Value, HashMap<String, String>) {
    let temp = tempfile::tempdir().unwrap();
    let child = jar(&[("fabric.mod.json", br#"{"schemaVersion":1,"id":"nested","version":"2.3.4","provides":["nested_alias"],"depends":{"needed":">=2"}}"#)]);
    let bytes = jar(&[("fabric.mod.json", br#"{"schemaVersion":1,"id":"root","version":"1.0","breaks":{"incompatible":">=2"},"jars":[{"file":"nested.jar"}]}"#), ("nested.jar", &child)]);
    let path = temp.path().join("root.jar");
    std::fs::write(&path, bytes).unwrap();
    let ctx = ModsContext { id:"instance".into(), dir:temp.path().into(), mc_version:"1.20.1".into(), loader:Some(ModLoaderType::Fabric),
        loader_version:Some("0.15.11".into()), java_version:Some("21".into()), state:InstanceState::Stopped, recovery_required:false, has_pack_provenance:false };
    let row = CachedFile { file:"root.jar".into(), enabled_name:"root.jar".into(), enabled:true, platform:false,
        size:std::fs::metadata(&path).unwrap().len(), mtime_ns:0, ctime_ns:None, inode:None, hashes:hash_file(&path).unwrap(),
        metadata:modmeta::read_mod_info_for_loader(&path, ctx.loader), provided:vec![], enrichment:Default::default(), is_bridge:false,
        missing_ms:None, first_seen_ms:0, last_seen_ms:0, parser_version:crate::mod_scanner::PARSER_VERSION, last_generation:1 };
    let metadata = modmeta::read_mod_metadata_for_loader(&path, ctx.loader);
    assert!(metadata.server_facts_complete);
    let report = json!({"schema":1,"facts_schema":1,"facts_parser_version":crate::mod_scanner::PARSER_VERSION,
        "operation_id":"diagnose-test","revision":"sync-test","facts_context":context_key(&ctx),
        "instance_generation":mutations::generation(&ctx).unwrap(),"files":[{"file":row.file,"sha512":row.hashes.sha512}],
        "local_facts":[{"file":row.file,"complete":metadata.server_facts_complete,"dependencies":metadata.server_dependencies,
            "provided":metadata.server_provided,"issues":metadata.server_fact_issues,"parse_error":metadata.parse_error,"metadata":metadata}]});
    let physical = HashMap::from([(row.file.clone(), row.hashes.sha512.clone())]);
    (temp, ctx, row, report, physical)
}

fn restored(ctx: &ModsContext, row: &CachedFile, report: &Value, physical: &HashMap<String,String>) -> Result<Vec<CachedFile>,String> {
    restore(ctx, &mutations::generation(ctx).unwrap(), &json!({"schema":1,"instance_id":ctx.id}), &json!({"id":"sync-test"}), report, vec![row.clone()], physical)
}

#[test]
fn restores_actual_nested_versions_dependencies_and_root_breaks_not_info_only_or_display_data() {
    let (_temp, ctx, row, mut report, physical) = fixture();
    assert!(!row.metadata.server_facts_complete);
    assert!(row.metadata.server_provided.is_none());
    report["mods"] = json!([{"file":row.file,"dependency_relations":{"outgoing":[],"truncated":true}}]);
    let result = restored(&ctx, &row, &report, &physical).unwrap().remove(0);
    assert_eq!(json!(result.metadata), report["local_facts"][0]["metadata"]);
    assert!(result.provided.iter().any(|p| p.id == "nested_alias" && p.provider_version.as_deref() == Some("2.3.4")));
    assert!(result.metadata.server_dependencies.unwrap().iter().any(|d| d.mod_id == "needed" && d.version_range.as_deref() == Some(">=2")));
    assert!(result.metadata.breaks.iter().any(|d| d.mod_id == "incompatible"));
    assert!(!row.metadata.server_facts_complete, "the info-only sync cache is not mutated");
}

#[test]
fn rejects_stale_missing_malformed_or_differently_bound_facts() {
    let (_temp, ctx, row, report, physical) = fixture();
    let mutations: Vec<Box<dyn Fn(&mut Value)>> = vec![
        Box::new(|r| r["revision"] = json!("old-sync")),
        Box::new(|r| r["revision"] = Value::Null),
        Box::new(|r| r["instance_generation"]["inode"] = json!(0)),
        Box::new(|r| r["facts_context"]["instance_id"] = json!("other")),
        Box::new(|r| r["facts_context"]["loader"] = json!("neoforge")),
        Box::new(|r| r["facts_context"]["mc_version"] = json!("1.21.1")),
        Box::new(|r| r["facts_context"]["loader_version"] = json!("0.16.0")),
        Box::new(|r| r["facts_parser_version"] = json!(0)),
        Box::new(|r| r.as_object_mut().unwrap().remove("facts_schema").map(|_| ()).unwrap()),
        Box::new(|r| r["files"][0]["sha512"] = json!("a".repeat(128))),
        Box::new(|r| r["files"] = json!([])),
        Box::new(|r| { let file = r["files"][0].clone(); r["files"].as_array_mut().unwrap().push(file); }),
        Box::new(|r| r["local_facts"] = json!([])),
        Box::new(|r| { let fact = r["local_facts"][0].clone(); r["local_facts"].as_array_mut().unwrap().push(fact); }),
        Box::new(|r| r["local_facts"][0]["file"] = json!("other.jar")),
        Box::new(|r| r["local_facts"][0].as_object_mut().unwrap().remove("metadata").map(|_| ()).unwrap()),
        Box::new(|r| r["local_facts"][0]["metadata"].as_object_mut().unwrap().remove("server_provided").map(|_| ()).unwrap()),
        Box::new(|r| r["local_facts"][0]["metadata"].as_object_mut().unwrap().remove("language_requirements").map(|_| ()).unwrap()),
        Box::new(|r| r["local_facts"][0]["metadata"].as_object_mut().unwrap().remove("server_language_requirements").map(|_| ()).unwrap()),
        Box::new(|r| r["local_facts"][0]["metadata"]["server_language_requirements"] = Value::Null),
        Box::new(|r| r["local_facts"][0]["dependencies"] = json!([])),
        Box::new(|r| { r["local_facts"][0]["complete"] = json!(false); r["local_facts"][0]["metadata"]["server_facts_complete"] = json!(false); }),
    ];
    for (index, mutate) in mutations.iter().enumerate() {
        let mut bad = report.clone(); mutate(&mut bad);
        assert!(restored(&ctx, &row, &bad, &physical).is_err(), "accepted invalid binding case {index}");
    }
    let gen = mutations::generation(&ctx).unwrap();
    assert!(restore(&ctx, &gen, &json!({"schema":1,"instance_id":"other"}), &json!({"id":"sync-test"}), &report, vec![row.clone()], &physical).is_err());
    let mut null_revision = report.clone(); null_revision["revision"] = Value::Null;
    assert!(restore(&ctx, &gen, &json!({"schema":1,"instance_id":ctx.id}), &json!({}), &null_revision, vec![row.clone()], &physical).is_err());
    let mut missing_file = physical.clone(); missing_file.insert("external.jar".into(), "b".repeat(128));
    assert!(restored(&ctx, &row, &report, &missing_file).is_err());
    let mut stale = row.clone(); stale.parser_version = 0;
    assert!(restored(&ctx, &stale, &report, &physical).is_err());
    stale = row.clone(); stale.hashes.sha512 = "c".repeat(128);
    assert!(restored(&ctx, &stale, &report, &physical).is_err());
}

#[tokio::test]
async fn pinned_snapshot_requires_published_report_and_reads_original_root_after_path_replacement() {
    let (temp, ctx, row, report, physical) = fixture();
    let native = Native { app:Weak::new(), handles:Mutex::new(HashMap::new()), operation_parents:std::sync::Mutex::new(HashMap::new()), external_operation_parents:std::sync::Mutex::new(HashMap::new()), owned_logs:std::sync::Mutex::new(HashMap::new()), progress_write_gate:std::sync::Mutex::new(None) };
    let root = crate::instance::manager::open_directory_nofollow(temp.path()).unwrap();
    assert!(native.installed_facts(&ctx, &root, vec![row.clone()], &physical).await.is_err());
    let metadata = Directory::instance_with_root(&root,"mod-metadata",true).unwrap().unwrap();
    metadata.write("owner.json", &json!({"schema":1,"instance_id":ctx.id}),4096).unwrap();
    metadata.write("revision.json", &json!({"id":"sync-test"}),4096).unwrap();
    let diagnostics = Directory::instance_with_root(&root,"mod-diagnostics",true).unwrap().unwrap();
    diagnostics.write("latest.json", &report,REPORT_CAP).unwrap();
    let container = tempfile::tempdir().unwrap();
    std::fs::rename(temp.path(),container.path().join("original")).unwrap();
    std::fs::create_dir(temp.path()).unwrap();
    let result = native.installed_facts(&ctx,&root,vec![row],&physical).await.unwrap();
    assert!(result[0].metadata.server_facts_complete);
    assert!(!temp.path().join(".mcs").exists(),"must not use or create replacement metadata");
}
