use super::*;
use crate::{mod_scanner::{ModHashes,Enrichment},mod_enrichment::{Provider,ProviderMatch},mod_platform::{ExactFileMetadata,PlatformDependency}};
fn row(id: &str) -> CachedFile {
    CachedFile {file:format!("{id}.jar"),enabled_name:format!("{id}.jar"),enabled:true,platform:false,
        size:100,mtime_ns:0,ctime_ns:None,inode:None,hashes:ModHashes {sha1:"a".repeat(40),..Default::default()},
        metadata:modmeta::ModMetadata {mod_id:Some(id.into()),version:Some("1.0".into()),..Default::default()},
        provided:vec![modmeta::ProvidedId {id:id.into(),provider_mod_id:id.into(),provider_version:Some("1.0".into()),depth:0}],
        enrichment:Enrichment::default(),is_bridge:false,missing_ms:None,first_seen_ms:0,last_seen_ms:0,parser_version:0,last_generation:0}
}
fn matched(provider: Provider,project: &str,version: &str,dep: Option<&str>) -> ProviderMatch {
    ProviderMatch {provider,project_id:project.into(),version_id:Some(version.into()),file_id:Some(version.into()),
        exact_file:Some(ExactFileMetadata {sha1:Some("a".repeat(40)),size:Some(100),
            dependencies:Some(dep.map(|id|vec![PlatformDependency {project_id:Some(id.into()),version_id:None,kind:DependencyKind::Required}]).unwrap_or_default()),..Default::default()}),..Default::default()}
}
fn views(rows: &[CachedFile]) -> Vec<Value> {
    let mut mods:Vec<_>=rows.iter().map(|r|json!({"file":r.file,"diagnosis":{"dependencies":[],"metadata_assessment":{"dependency_source":"jar_fallback"}}})).collect();
    attach(&mut mods,rows,Some(&json!({"disable_graph":[]}))); mods
}
#[test]
fn atm10_chipped_athena_direct_platform_facts_survive_jar_fallback_both_directions() {
    let mut chipped=row("chipped-neoforge-1.21.1-4.0.2"); let mut athena=row("athena-neoforge-1.21.1-4.0.6");
    chipped.metadata.depends.push(modmeta::ModDependencyRef {mod_id:"resourcefullib".into(),version_range:Some("[3.0.0,)".into())});
    chipped.enrichment.file_metadata=vec![matched(Provider::Modrinth,"BAscRYKm","eqVowbGc",Some("b1ZV3DIJ")),matched(Provider::CurseForge,"456956","5813117",Some("841890"))];
    athena.enrichment.file_metadata=vec![matched(Provider::Modrinth,"b1ZV3DIJ","dJgL278E",None),matched(Provider::CurseForge,"841890","8061947",None)];
    let mods=views(&[chipped.clone(),athena.clone()]);
    let outgoing=mods[0]["dependency_relations"]["outgoing"].as_array().unwrap();
    let incoming=mods[1]["dependency_relations"]["incoming"].as_array().unwrap();
    assert_eq!(incoming.len(),1,"one target row, not one row per platform");
    let edge=outgoing.iter().find(|e|e["target_file"]==athena.file).unwrap();
    assert_eq!(edge["source_file"],chipped.file); assert_eq!(edge["kind"],"required"); assert!(incoming.contains(edge));
    assert_eq!(edge["evidence"].as_array().unwrap().len(),2);
    for source in ["modrinth","curseforge"] {
        assert!(edge["evidence"].as_array().unwrap().iter().any(|e|e["source"]==source));
    }
    assert!(outgoing.iter().any(|e|e["source"]=="file"&&e["dependency_id"]=="resourcefullib"));
    assert!(chipped.metadata.depends.iter().all(|d|d.mod_id!="athena"),"do not invent a local loader declaration");
}
#[test]
fn unverified_hash_and_provider_namespaces_never_make_reverse_edges() {
    let mut a=row("a"); let mut b=row("b");
    a.enrichment.file_metadata=vec![matched(Provider::Modrinth,"root","root-v",Some("123"))];
    b.enrichment.file_metadata=vec![matched(Provider::CurseForge,"123","target-v",None)];
    assert_eq!(views(&[a.clone(),b.clone()])[1]["dependency_relations"]["incoming_total"],0);
    b.enrichment.file_metadata[0]=matched(Provider::Modrinth,"123","target-v",None);
    b.enrichment.file_metadata[0].exact_file.as_mut().unwrap().sha1=Some("b".repeat(40));
    assert_eq!(views(&[a.clone(),b.clone()])[1]["dependency_relations"]["incoming_total"],0);
    a.enrichment.file_metadata[0].exact_file.as_mut().unwrap().sha1=Some("c".repeat(40));
    assert_eq!(views(&[a,b])[0]["dependency_relations"]["outgoing_total"],0);
}
#[test]
fn kinds_versions_disabled_and_alternative_local_providers_stay_explicit() {
    let mut a=row("a"); let mut b=row("b"); let mut c=row("c");
    a.metadata.depends.push(modmeta::ModDependencyRef {mod_id:"b".into(),version_range:Some(">=2.0".into())});
    a.metadata.recommends.push(modmeta::ModDependencyRef {mod_id:"optional".into(),version_range:None});
    a.metadata.breaks.push(modmeta::ModDependencyRef {mod_id:"c".into(),version_range:None});
    b.enabled=false; c.provided.push(modmeta::ProvidedId {id:"b".into(),provider_mod_id:"nested-b".into(),provider_version:Some("2.0".into()),depth:2});
    let mods=views(&[a,b,c]); let out=mods[0]["dependency_relations"]["outgoing"].as_array().unwrap();
    assert!(out.iter().any(|e|e["target_file"]=="b.jar"&&e["status"]=="version_mismatch"));
    assert!(out.iter().any(|e|e["target_file"]=="c.jar"&&e["dependency_id"]=="b"&&e["status"]=="satisfied"));
    assert!(out.iter().any(|e|e["kind"]=="optional"&&e["target_file"].is_null()));
    assert!(out.iter().any(|e|e["kind"]=="incompatible"&&e["status"]=="conflict"));
    assert_eq!(mods[2]["dependency_relations"]["incoming_total"],2);
}
#[test]
fn exact_platform_version_mismatch_is_not_satisfied() {
    let mut a=row("a"); let mut b=row("b"); b.enabled=false;
    let mut m=matched(Provider::Modrinth,"root","r1",Some("lib"));
    m.exact_file.as_mut().unwrap().dependencies.as_mut().unwrap()[0].version_id=Some("v1".into());
    a.enrichment.file_metadata=vec![m]; b.enrichment.file_metadata=vec![matched(Provider::Modrinth,"lib","v2",None)];
    let mods=views(&[a.clone(),b.clone()]); assert_eq!(mods[0]["dependency_relations"]["outgoing"][0]["status"],"version_mismatch");
    b.enrichment.file_metadata[0].version_id=Some("v1".into());
    assert_eq!(views(&[a,b])[0]["dependency_relations"]["outgoing"][0]["status"],"disabled");
}
#[test]
fn no_report_is_unknown_and_display_caps_are_explicit() {
    let rows=vec![row("a")]; let mut mods=vec![json!({"file":"a.jar"})];
    attach(&mut mods,&rows,None); assert_eq!(mods[0]["dependency_relations"]["available"],false);
    let mut rows=vec![row("library")];
    for n in 0..101 { let mut r=row(&format!("r{n}")); r.metadata.depends.push(modmeta::ModDependencyRef {mod_id:"library".into(),version_range:None}); rows.push(r); }
    let mods=views(&rows); let rel=&mods[0]["dependency_relations"];
    assert_eq!(rel["incoming_total"],101); assert_eq!(rel["incoming"].as_array().unwrap().len(),100); assert_eq!(rel["partial"],true);
    let mut graph=Edges::default();
    for n in 0..MAX_EDGES+1 { graph.add(relation("a",None,&format!("d{n}"),"file","required",None,modmeta::RangeMatch::Unknown)); }
    assert!(graph.partial); assert!(graph.rows.len()<=MAX_EDGES); assert!(graph.bytes<=MAX_BYTES);
}
#[test]
fn nested_mandatory_graph_keeps_unknown_targets_and_marks_scope_partial() {
    let mut a=row("a"); let b=row("b"); a.metadata.nested_jars=vec!["nested.jar".into()];
    let mut mods=vec![json!({"file":a.file}),json!({"file":b.file})];
    attach(&mut mods,&[a,b],Some(&json!({"disable_graph":[{"file":"a.jar","dependencies":[
        {"dependency":"nested-lib","providers":["b.jar"]},{"dependency":"not-installed","providers":[],"uncertain_providers":[]}]}]})));
    let out=mods[0]["dependency_relations"]["outgoing"].as_array().unwrap();
    assert_eq!(out.len(),2); assert_eq!(mods[0]["dependency_relations"]["partial"],true);
    assert!(out.iter().any(|e|e["dependency_id"]=="not-installed"&&e["target_file"].is_null()&&e["status"]=="unknown"));
    assert_eq!(mods[1]["dependency_relations"]["incoming_total"],1);
}
#[test]
fn version_only_relations_are_indexed_and_nonoverlapping_conflicts_are_not_failures() {
    let mut a=row("a"); let mut b=row("b");
    let mut m=matched(Provider::Modrinth,"root","r",None);
    m.exact_file.as_mut().unwrap().dependencies=Some(vec![PlatformDependency {project_id:None,version_id:Some("v1".into()),kind:DependencyKind::Optional}]);
    a.enrichment.file_metadata=vec![m]; b.enrichment.file_metadata=vec![matched(Provider::Modrinth,"lib","v1",None)];
    let mods=views(&[a,b]); assert_eq!(mods[0]["dependency_relations"]["outgoing"][0]["target_file"],"b.jar");
    assert_eq!(mods[1]["dependency_relations"]["incoming"][0]["kind"],"optional");
    let target=Target {file:"b.jar".into(),version:Some("2".into()),enabled:true};
    let edge=relation("a.jar",Some(&target),"b","file","incompatible",Some("<2"),modmeta::RangeMatch::NoMatch);
    assert_eq!(edge["status"],"no_problem");
    let mut graph=Edges::default(); for _ in 0..MAX_WORK { assert!(graph.step()); }
    assert!(!graph.step()); assert!(graph.partial);
}
#[test]
fn explicit_diagnostic_completeness_overrides_intentionally_empty_sync_facts() {
    let mut a=row("a"); a.metadata.nested_jars=vec!["large-library.jar".into()];
    let b=row("b"); let mut mods=vec![json!({"file":a.file}),json!({"file":b.file})];
    let complete=json!({"local_facts":[{"file":"a.jar","complete":true,"dependencies":[{"mod_id":"b","version_range":null}],"provided":[]},{"file":"b.jar","complete":true,"dependencies":[],"provided":[]}],"disable_graph":[]});
    attach(&mut mods,&[a.clone(),b.clone()],Some(&complete));
    assert_eq!(mods[0]["dependency_relations"]["outgoing_partial"],false);
    assert_eq!(mods[1]["dependency_relations"]["incoming_partial"],false);
    assert_eq!(mods[0]["dependency_relations"]["outgoing_total"],1);
    assert_eq!(mods[1]["dependency_relations"]["incoming_total"],1);
    let mut incomplete=complete.clone(); incomplete["local_facts"][0]["complete"]=json!(false);
    incomplete["local_facts"][0]["issues"]=json!(["actual nested read failure"]);
    attach(&mut mods,&[a,b],Some(&incomplete));
    assert_eq!(mods[0]["dependency_relations"]["outgoing_partial"],true);
    assert_eq!(mods[0]["dependency_relations"]["outgoing_issues"][0],"actual nested read failure");
    assert_eq!(mods[1]["dependency_relations"]["outgoing_partial"],false,"unrelated forward view is not incomplete");
    assert_eq!(mods[1]["dependency_relations"]["incoming_partial"],true,"unknown source edges still affect reverse completeness");
}
#[test]
fn grouping_keeps_conflicting_evidence_and_distinct_kinds_and_unmatched_ids() {
    let t=Target {file:"lib.jar".into(),version:Some("2".into()),enabled:true};
    let rows=vec![
        relation("a.jar",Some(&t),"lib","file","required",Some(">=1"),modmeta::RangeMatch::Match),
        relation("a.jar",Some(&t),"modrinth:lib@v1","modrinth","required",None,modmeta::RangeMatch::NoMatch),
        relation("a.jar",Some(&t),"lib","file","optional",None,modmeta::RangeMatch::Match),
        relation("a.jar",None,"modrinth:x","modrinth","required",None,modmeta::RangeMatch::Unknown),
        relation("a.jar",None,"curseforge:x","curseforge","required",None,modmeta::RangeMatch::Unknown),
    ];
    let mut truncated=false; let grouped=grouping::group(&rows,&mut truncated);
    assert!(!truncated); assert_eq!(grouped.len(),4);
    assert_eq!(grouped[0]["status"],"mixed"); assert!(grouped[0]["version_range"].is_null());
    assert_eq!(grouped[0]["evidence"].as_array().unwrap().len(),2);
    assert_eq!(grouped[0]["evidence"][0]["version_range"],">=1");
    assert_eq!(grouped[0]["evidence"][1]["status"],"version_mismatch");
}
#[test]
fn verified_diagnostic_library_role_clears_only_stale_sync_display_errors() {
    let mut library=row("kotlinforforge");
    library.metadata.parse_error=Some("no ordinary mod descriptor".into());
    let old=views(&[library.clone()]);
    assert_eq!(old[0]["dependency_relations"]["outgoing_partial"],true);
    let mut mods=vec![json!({"file":library.file,"parse_error":library.metadata.parse_error})];
    let report=json!({"local_facts":[{"file":library.file,"complete":true,"parse_error":null,
        "archive_kind":"loader_library","dependencies":[],"provided":[],"issues":[]}],"disable_graph":[]});
    attach(&mut mods,&[library.clone()],Some(&report));
    assert_eq!(mods[0]["dependency_relations"]["outgoing_partial"],false);
    assert_eq!(mods[0]["dependency_relations"]["incoming_partial"],false);
    assert_eq!(mods[0]["archive_kind"],"loader_library"); assert!(mods[0]["parse_error"].is_null());
    assert!(library.metadata.parse_error.is_some(),"projection must not mutate the sync cache");
    let mut failed=report.clone(); failed["local_facts"][0]["parse_error"]=json!("invalid library nested manifest");
    failed["local_facts"][0]["complete"]=json!(false);
    attach(&mut mods,&[library],Some(&failed));
    assert_eq!(mods[0]["dependency_relations"]["outgoing_partial"],true);
    assert_eq!(mods[0]["parse_error"],"invalid library nested manifest");
}
