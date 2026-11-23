use super::*;
#[path = "nested_tests.rs"]
mod nested_tests;
#[path = "provider_projection_tests.rs"]
mod provider_projection_tests;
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
fn attach(mods: &mut [Value], records: &[CachedFile], report: Option<&Value>) {
    super::attach(mods, records, report, RelationSettings::default());
}
fn views(rows: &[CachedFile]) -> Vec<Value> {
    views_with(rows, RelationSettings::default())
}
fn views_with(rows: &[CachedFile], settings: RelationSettings) -> Vec<Value> {
    let mut mods:Vec<_>=rows.iter().map(|r|json!({"file":r.file,"diagnosis":{"dependencies":[],"metadata_assessment":{"dependency_source":"jar_fallback"}}})).collect();
    super::attach(&mut mods,rows,Some(&json!({"disable_graph":[]})),settings); mods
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
fn nested_alternatives_can_be_ambiguous_without_duplicate_archives() {
    let mut consumer = row("consumer");
    consumer.metadata.depends.push(modmeta::ModDependencyRef { mod_id: "lib".into(), version_range: None });
    let mut a = row("a");
    let mut b = row("b");
    for file in [&mut a, &mut b] {
        file.provided.push(modmeta::ProvidedId { id: "lib".into(), provider_mod_id: "lib".into(), provider_version: Some("1".into()), depth: 2 });
    }
    let mods = views(&[consumer, a, b]);
    let outgoing = mods[0]["dependency_relations"]["outgoing"].as_array().unwrap();
    assert_eq!(outgoing.len(), 2);
    assert!(outgoing.iter().all(|edge| edge["status"] == "ambiguous_provider"));
}
#[test]
fn homestead_shared_fabric_alias_is_display_only_and_not_a_reverse_edge_to_the_carrier() {
    let mut consumer = row("consumer");
    let mut api = row("fabric-api");
    api.provided.push(modmeta::ProvidedId { id:"fabric".into(), provider_mod_id:"fabric-api".into(), provider_version:Some("1.0".into()), depth:1 });
    let mut carrier = row("coroutil");
    carrier.provided.push(modmeta::ProvidedId { id:"fabric".into(), provider_mod_id:"fabric-api".into(), provider_version:Some("0.83".into()), depth:2 });
    consumer.enrichment.file_metadata.push(matched(Provider::Modrinth,"consumer","v1",Some("fabric-api-project")));
    api.enrichment.file_metadata.push(matched(Provider::Modrinth,"fabric-api-project","v2",None));
    let mut records = vec![consumer, api, carrier, row("hidden")];
    for r in &mut records { r.hashes.sha512 = "a".repeat(128); }
    let mut run = |mode: &str| {
        let mut facts:Vec<_> = records.iter().map(|r| json!({"file":r.file,"complete":true,"provided":r.provided,"issues":[],"parse_error":null,
            "metadata":{"mod_id":r.metadata.mod_id,"version":r.metadata.version,"descriptor":"fabric.mod.json"}})).collect();
        let range = if mode == "mixed versions" { ">=1" } else { "*" };
        let optional = mode == "optional";
        let declaration = modmeta::ModDependencyRef { mod_id:"fabric".into(), version_range:Some(range.into()) };
        records[0].metadata.depends = (!optional).then_some(declaration.clone()).into_iter().collect();
        records[0].metadata.recommends = optional.then_some(declaration).into_iter().collect();
        match mode {
            "another root" => { facts[3]["provided"] = facts[1]["provided"].clone(); facts[3]["metadata"] = facts[1]["metadata"].clone(); }
            "incomplete" => facts[3]["complete"] = json!(false),
            "absent" => { facts.pop(); }
            "unknown version" => facts[2]["provided"][1]["provider_version"] = Value::Null,
            "different owner" => facts[2]["provided"][1]["provider_mod_id"] = json!("unrelated"),
            _ => (),
        }
        let loader = if mode == "wrong loader" { "neoforge" } else { "fabric" };
        let report = json!({"facts_context":{"loader":loader},"files":records.iter().map(|r|json!({"file":r.file,"sha512":r.hashes.sha512})).collect::<Vec<_>>(),"local_facts":facts});
        let mut mods: Vec<_> = records.iter().take(3).map(|r| json!({"file":r.file,"diagnosis":{"dependencies":[]}})).collect();
        mods[0]["diagnosis"]["dependencies"] = json!([{"kind":if optional { "recommends" } else { "depends" },"mod_id":"fabric","status":"ambiguous_provider","satisfied":false,"version_range":range}]);
        let settings = if mode == "budget" { RelationSettings { max_work:3, ..Default::default() } } else { RelationSettings::default() };
        super::attach(&mut mods, &records, Some(&report), settings);
        mods
    };
    let mods = run("shared");
    let dep = &mods[0]["diagnosis"]["dependencies"][0];
    assert_eq!(dep["status"], "ambiguous_provider");
    assert_eq!(dep["satisfied"], false);
    assert_eq!(dep["display_status"], "shared_provider");
    let out = mods[0]["dependency_relations"]["outgoing"].as_array().unwrap();
    assert_eq!(out.len(), 1, "no target-null or carrier duplicate");
    assert_eq!(out[0]["target_file"], "fabric-api.jar");
    assert_eq!(out[0]["status"], "shared_provider");
    assert_eq!(out[0]["evidence"].as_array().unwrap().len(), 2);
    assert_eq!(out[0]["evidence"][0]["shared_provider"], json!({"provider_mod_id":"fabric-api","file_count":2,"nested_examples":[{"file":"coroutil.jar","version":"0.83"}]}));
    assert_eq!(mods[1]["dependency_relations"]["incoming"][0], out[0]);
    assert_eq!(mods[2]["dependency_relations"]["incoming_total"], 0);
    let optional = run("optional");
    let optional = &optional[0]["dependency_relations"]["outgoing"];
    assert!(optional.as_array().unwrap().iter().any(|e| e["status"] == "shared_provider" && e["kind"] == "optional"));
    for mode in ["another root", "incomplete", "absent", "unknown version", "different owner", "mixed versions", "wrong loader", "budget"] {
        let mods = run(mode);
        assert!(mods[0]["diagnosis"]["dependencies"][0].get("display_status").is_none(), "{mode}");
        assert!(!mods[0]["dependency_relations"]["outgoing"].to_string().contains("shared_provider"), "{mode}");
    }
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
    for n in 0..5 { let mut r=row(&format!("r{n}")); r.metadata.depends.push(modmeta::ModDependencyRef {mod_id:"library".into(),version_range:None}); rows.push(r); }
    let mods=views_with(&rows, RelationSettings { per_direction: 3, ..Default::default() }); let rel=&mods[0]["dependency_relations"];
    assert_eq!(rel["incoming_total"],5); assert_eq!(rel["incoming"].as_array().unwrap().len(),3); assert_eq!(rel["partial"],true);
    let mut graph=Edges::default(); graph.settings.max_edges = 3;
    for n in 0..4 { graph.add(relation("a",None,&format!("d{n}"),"file","required",None,modmeta::RangeMatch::Unknown)); }
    assert!(graph.partial); assert_eq!(graph.rows.len(),3);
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
    let mut graph=Edges::default(); graph.settings.max_work = 7; for _ in 0..7 { assert!(graph.step()); }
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
    let mut truncated=false; let grouped=grouping::group(&rows,&mut truncated,RelationSettings::default().max_bytes);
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

fn named_graph_consumer() -> CachedFile {
    use crate::platform_dependencies::{Graph,Key,Node};
    let mut consumer = row("consumer");
    let mut source = matched(Provider::CurseForge,"100","200",Some("300"));
    source.title = Some("Consumer title".into());
    source.exact_file.as_mut().unwrap().dependencies.as_mut().unwrap()[0].kind = DependencyKind::Optional;
    source.dependency_graph = Some(Graph {nodes:vec![Node::from_match(&source).unwrap(), Node {
        key:Key {provider:"curseforge".into(),kind:"project".into(),id:"300".into()}, project_id:Some("300".into()),
        version_id:None,file_id:None,title:Some("Optional Library".into()),dependencies:None,status:"project_only".into(),error:None,
    }],complete:false,..Default::default()});
    consumer.enrichment.file_metadata = vec![source];
    consumer
}

#[test]
fn canonical_cached_names_do_not_turn_named_projects_into_installed_targets() {
    let consumer = named_graph_consumer();
    let mut unrelated = row("same_display_name");
    let mut other = matched(Provider::CurseForge,"301","401",None);
    other.title = Some("Optional Library".into());
    unrelated.enrichment.file_metadata = vec![other];
    let result = views(&[consumer,unrelated]);
    let edge = &result[0]["dependency_relations"]["outgoing"][0];
    assert_eq!(edge["dependency_name"],"Optional Library");
    assert_eq!(edge["dependency_url"],"https://www.curseforge.com/projects/300");
    assert!(edge["target_file"].is_null());
    assert_eq!(edge["kind"],"optional"); assert_eq!(edge["status"],"no_problem");
    assert_eq!(edge["status_label"],"暂未找到对应模组，此项为可选依赖");
    assert_eq!(edge["evidence"][0]["dependency_name"],"Optional Library");
    assert_eq!(result[1]["dependency_relations"]["incoming_total"],0,"same display name is not identity evidence");
}

#[test]
fn failed_foreign_misbound_and_conflicting_graph_names_remain_unknown() {
    for case in ["missing_root","wrong_root","wrong_project","wrong_provider","failed","unknown_status","conflict"] {
        let mut consumer = named_graph_consumer();
        let graph = consumer.enrichment.file_metadata[0].dependency_graph.as_mut().unwrap();
        match case {
            "missing_root" => { graph.nodes.remove(0); }
            "wrong_root" => { graph.nodes[0].key.id = "201".into(); graph.nodes[0].file_id = Some("201".into()); graph.nodes[0].version_id = Some("201".into()); }
            "wrong_project" => graph.nodes[1].project_id = Some("301".into()),
            "wrong_provider" => graph.nodes[1].key.provider = "modrinth".into(),
            "failed" => graph.nodes[1].error = Some("failed lookup".into()),
            "unknown_status" => graph.nodes[1].status = "unavailable".into(),
            _ => { let mut conflicting=graph.nodes[1].clone(); conflicting.title=Some("Another title".into()); graph.nodes.push(conflicting); }
        }
        let result = views(&[consumer]); let edge=&result[0]["dependency_relations"]["outgoing"][0];
        assert!(edge["dependency_name"].is_null(),"{case}: {edge}");
        assert!(edge["target_file"].is_null()); assert_eq!(edge["status"],"no_problem");
    }
}

#[test]
fn verified_file_titles_survive_grouping_without_swapping_reverse_direction() {
    let mut consumer = row("consumer"); let mut library = row("library");
    consumer.enrichment.file_metadata = vec![matched(Provider::CurseForge,"100","200",Some("300")),matched(Provider::Modrinth,"Root","RootV",Some("Lib"))];
    library.enrichment.file_metadata = vec![matched(Provider::CurseForge,"300","400",None),matched(Provider::Modrinth,"Lib","LibV",None)];
    for m in &mut consumer.enrichment.file_metadata { m.title = Some("Consumer title".into()); }
    for m in &mut library.enrichment.file_metadata { m.title = Some("Library title".into()); }
    let result=views(&[consumer.clone(),library.clone()]);
    let outgoing=&result[0]["dependency_relations"]["outgoing"][0];
    let incoming=&result[1]["dependency_relations"]["incoming"][0];
    assert_eq!(outgoing,incoming,"both views keep the same directed edge");
    assert_eq!(incoming["source_file"],"consumer.jar"); assert_eq!(incoming["target_file"],"library.jar");
    assert_eq!(incoming["dependency_name"],"Library title","this is the target name, never a reverse source heading");
    assert!(incoming["dependency_url"].is_null(),"mixed platforms must not arbitrarily choose one project URL");
    let evidence=incoming["evidence"].as_array().unwrap();
    assert_eq!(evidence.len(),2);
    assert!(evidence.iter().all(|e| e["dependency_name"] == "Library title"));
    assert!(evidence.iter().any(|e| e["dependency_url"] == "https://www.curseforge.com/projects/300"));
    assert!(evidence.iter().any(|e| e["dependency_url"] == "https://modrinth.com/mod/Lib"));
    library.enrichment.file_metadata[0].exact_file.as_mut().unwrap().sha1=Some("b".repeat(40));
    library.enrichment.file_metadata[1].provider=Provider::CurseForge;
    let result=views(&[consumer,library]);
    assert!(result[0]["dependency_relations"]["outgoing"].as_array().unwrap().iter().all(|e|e["dependency_name"].is_null() && e["target_file"].is_null()));
}

#[test]
fn version_only_display_requires_unique_canonical_parent_without_installing_it() {
    let mut consumer = named_graph_consumer();
    let source=&mut consumer.enrichment.file_metadata[0];
    source.exact_file.as_mut().unwrap().dependencies = Some(vec![PlatformDependency {project_id:None,version_id:Some("400".into()),kind:DependencyKind::Required}]);
    let node=&mut source.dependency_graph.as_mut().unwrap().nodes[1];
    node.key.kind="file".into(); node.key.id="400".into(); node.file_id=Some("400".into()); node.status="resolved".into();
    let result=views(&[consumer.clone()]); let edge=&result[0]["dependency_relations"]["outgoing"][0];
    assert_eq!(edge["dependency_name"],"Optional Library");
    assert!(edge["target_file"].is_null()); assert_eq!(edge["status"],"unknown");
    let graph=consumer.enrichment.file_metadata[0].dependency_graph.as_mut().unwrap();
    let mut conflicting=graph.nodes[1].clone(); conflicting.project_id=Some("301".into()); graph.nodes.push(conflicting);
    let result=views(&[consumer]); let edge=&result[0]["dependency_relations"]["outgoing"][0];
    assert!(edge["dependency_name"].is_null() && edge["dependency_url"].is_null());
    assert!(edge["target_file"].is_null()); assert_eq!(edge["status"],"unknown");
}

#[test]
fn angel_ring_optional_ids_without_cached_titles_stay_unknown_names_not_missing_requirements() {
    let mut consumer=row("angelring");
    let mut source=matched(Provider::CurseForge,"333396","6891800",None);
    source.exact_file.as_mut().unwrap().dependencies=Some(["1315611","938917"].into_iter().map(|id|PlatformDependency {project_id:Some(id.into()),version_id:None,kind:DependencyKind::Optional}).collect());
    consumer.enrichment.file_metadata=vec![source];
    let result=views(&[consumer]); let outgoing=result[0]["dependency_relations"]["outgoing"].as_array().unwrap();
    assert_eq!(outgoing.len(),2);
    for edge in outgoing {
        assert!(edge["dependency_name"].is_null() && edge["target_file"].is_null());
        assert_eq!(edge["status"],"no_problem"); assert_eq!(edge["kind"],"optional");
        assert_eq!(edge["status_label"],"暂未找到对应模组，此项为可选依赖");
        assert!(edge["dependency_url"].as_str().unwrap().starts_with("https://www.curseforge.com/projects/"));
    }
    for (kind,label) in [("incompatible","暂未匹配到声明的冲突对象"),("embedded","未匹配到独立文件，是否随包提供尚未确认"),
        ("include","未匹配到独立文件，是否随包提供尚未确认"),("tool","暂未匹配到对应工具文件")] {
        let edge=relation("a.jar",None,"anything","curseforge",kind,None,modmeta::RangeMatch::Unknown);
        assert_eq!(edge["status"],"no_problem"); assert_eq!(edge["status_label"],label);
    }
    for kind in ["required","unknown"] { assert_eq!(relation("a",None,"x","file",kind,None,modmeta::RangeMatch::Unknown)["status"],"unknown"); }
}

#[test]
fn display_name_and_url_budgets_do_not_admit_unsafe_or_unbounded_metadata() {
    let mut labels=names::Names::default(); let mut graph=Edges::default();
    graph.settings.max_label_keys = 2;
    for n in 1..=3 {
        let mut m=matched(Provider::CurseForge,&n.to_string(),&(n+3000).to_string(),None);
        m.title=Some(format!("Title {n}")); labels.verified_match(&m,&mut graph);
    }
    assert!(graph.partial,"bounded display index must mark partial scope");
    let dep=|id:&str|PlatformDependency {project_id:Some(id.into()),version_id:None,kind:DependencyKind::Optional};
    assert_eq!(labels.annotate(json!({}),"curseforge",&dep("2"))["dependency_name"], "Title 2");
    assert!(labels.annotate(json!({}),"curseforge",&dep("3"))["dependency_name"].is_null());
    for id in ["../evil","1?query=secret","https://evil.invalid","001","0"] {
        let edge=labels.annotate(json!({}),"curseforge",&dep(id));
        assert!(edge["dependency_name"].is_null() && edge["dependency_url"].is_null());
    }
    for title in ["x".repeat(513),"unsafe\nlabel".into(),"   ".into()] {
        let mut m=matched(Provider::CurseForge,"3000","7000",None); m.title=Some(title);
        let mut labels=names::Names::default(); labels.verified_match(&m,&mut Edges::default());
        assert!(labels.annotate(json!({}),"curseforge",&dep("3000"))["dependency_name"].is_null());
    }
    let mut consumer=named_graph_consumer();
    let node=consumer.enrichment.file_metadata[0].dependency_graph.as_ref().unwrap().nodes[1].clone();
    consumer.enrichment.file_metadata[0].dependency_graph.as_mut().unwrap().nodes.push(node);
    let rows = [consumer];
    let result=views_with(&rows, RelationSettings { max_graph_nodes: 2, ..Default::default() });
    assert_eq!(result[0]["dependency_relations"]["partial"], true);
    assert!(result[0]["dependency_relations"]["outgoing"][0]["dependency_name"].is_null());
    let accepted=views_with(&rows, RelationSettings { max_graph_nodes: 3, ..Default::default() });
    assert_eq!(accepted[0]["dependency_relations"]["outgoing"][0]["dependency_name"], "Optional Library");
    assert!(serde_json::to_vec(&result).unwrap().len() < RelationSettings::default().max_bytes);
}

#[test]
fn sync_project_labels_remain_display_only_for_optional_unmatched_dependencies() {
    use crate::mod_enrichment::ProjectName;
    let mut root=row("angelring");
    let mut m=matched(Provider::CurseForge,"333396","6891800",Some("1315611"));
    m.exact_file.as_mut().unwrap().dependencies.as_mut().unwrap()[0].kind=DependencyKind::Optional;
    m.dependency_names=vec![ProjectName {provider:Provider::CurseForge,project_id:"1315611".into(),name:Some("display_only_id".into()),checked_ms:1,retry_after_ms:2}];
    root.enrichment.file_metadata=vec![m];
    // A coincidentally equal local loader ID/name is not platform identity.
    let unrelated=row("display_only_id");
    let result=views(&[root.clone(),unrelated.clone()]);
    let edge=&result[0]["dependency_relations"]["outgoing"][0];
    assert_eq!(edge["dependency_name"],"display_only_id");
    assert_eq!(edge["dependency_url"],"https://www.curseforge.com/projects/1315611");
    assert_eq!(edge["status"],"no_problem");assert!(edge["target_file"].is_null());
    assert_eq!(result[1]["dependency_relations"]["incoming_total"],0);
    let mut no_names=root.clone();no_names.enrichment.file_metadata[0].dependency_names.clear();
    let old=views(&[no_names,unrelated]);
    for field in ["status","status_label","kind","dependency_id","target_file","source_file"] {assert_eq!(edge[field],old[0]["dependency_relations"]["outgoing"][0][field]);}
    assert!(root.enrichment.file_metadata[0].dependency_graph.is_none());
    for variant in 0..5 {
        let mut changed=root.clone();let m=&mut changed.enrichment.file_metadata[0];
        match variant {
            0=>m.dependency_names[0].provider=Provider::Modrinth,
            1=>m.dependency_names[0].project_id="938917".into(),
            2=>m.version_id=Some("6891801".into()),
            3=>{let dep=&mut m.exact_file.as_mut().unwrap().dependencies.as_mut().unwrap()[0];dep.project_id=None;dep.version_id=Some("1315611".into());},
            _=>m.dependency_names.push(ProjectName {name:Some("conflicting".into()),..m.dependency_names[0].clone()}),
        }
        let result=views(&[changed]);
        assert!(result[0]["dependency_relations"]["outgoing"][0]["dependency_name"].is_null(),"variant {variant}");
    }
    let mut changed=root;changed.enrichment.file_metadata[0].exact_file.as_mut().unwrap().sha1=Some("b".repeat(40));
    assert_eq!(views(&[changed])[0]["dependency_relations"]["outgoing_total"],0);
}

#[test]
fn jei_without_mezz_jars_groups_only_declared_evidence_by_publisher_identity() {
    let mut jei = row("jei-26.3-neoforge-31.18.0.126");
    // The server scanner omits CLIENT-only mezz_config_gui; do not fabricate a local vote.
    jei.metadata.depends.push(modmeta::ModDependencyRef {mod_id:"mezz_config".into(), version_range:Some("[0.6.10,1.0.0)".into())});
    for (provider, project, version, config, gui) in [
        (Provider::Modrinth, "Root", "RootV", "7tEfOcA7", "BOHUKqOz"),
        (Provider::CurseForge, "100", "200", "1689768", "1700987"),
    ] {
        let mut m = matched(provider, project, version, Some(config));
        m.exact_file.as_mut().unwrap().dependencies.as_mut().unwrap().push(PlatformDependency {
            project_id:Some(gui.into()), version_id:None, kind:DependencyKind::Optional,
        });
        jei.enrichment.file_metadata.push(m);
    }
    let mods = views(&[jei.clone()]); let view = &mods[0]["dependency_relations"];
    assert_eq!(view["outgoing_total"], 2); assert_eq!(view["incoming_total"], 0);
    for (kind, title, expected_ids) in [
        ("required", "MezzConfig", vec!["mezz_config", "modrinth:7tEfOcA7", "curseforge:1689768"]),
        ("optional", "MezzConfig GUI", vec!["modrinth:BOHUKqOz", "curseforge:1700987"]),
    ] {
        let edge = view["outgoing"].as_array().unwrap().iter().find(|r|r["kind"] == kind).unwrap();
        assert!(edge["target_file"].is_null()); assert!(edge["dependency_url"].is_null());
        assert_eq!(edge["dependency_name"], title);
        let evidence = edge["evidence"].as_array().unwrap();
        assert_eq!(evidence.iter().map(|e|e["dependency_id"].as_str().unwrap()).collect::<Vec<_>>(), expected_ids);
        assert!(evidence.iter().all(|e| e.get("declared_sides").is_none()));
        if kind == "required" { assert_eq!(evidence[0]["version_range"], "[0.6.10,1.0.0)"); }
    }
    // Fresh diagnosis (or newly parsed cached metadata with an old report) supplies the sides.
    let scoped = json!([
        {"mod_id":"mezz_config","kind":"required","version_range":"[0.6.10,1.0.0)","side":"both"},
        {"mod_id":"mezz_config_gui","kind":"optional","version_range":"[0.6.6,0.7)","side":"client"}
    ]);
    for fresh_report in [true, false] {
        let mut cached = jei.clone();
        let mut fact = json!({"file":jei.file, "complete":true, "metadata":{}});
        if fresh_report { fact["metadata"]["display_dependencies"] = scoped.clone(); }
        else { cached.metadata.display_dependencies = serde_json::from_value(scoped.clone()).unwrap(); }
        let diagnosis = json!({"dependencies":[{"mod_id":"mezz_config","kind":"depends","version_range":"[0.6.10,1.0.0)","status":"missing","status_label":"缺少该模组"}]});
        let mut mods = vec![json!({"file":jei.file,"diagnosis":diagnosis})];
        attach(&mut mods, &[cached], Some(&json!({"local_facts":[fact]})));
        assert_eq!(mods[0]["diagnosis"], diagnosis, "display declarations do not alter server diagnosis");
        let view = &mods[0]["dependency_relations"];
        assert_eq!(view["outgoing_total"], 2); assert_eq!(view["incoming_total"], 0);
        for edge in view["outgoing"].as_array().unwrap() {
            let evidence = edge["evidence"].as_array().unwrap(); assert_eq!(evidence.len(), 3);
            assert!(edge["target_file"].is_null());
            let local = evidence.iter().find(|e| e["source"] == "file").unwrap();
            assert!(evidence.iter().filter(|e| e["source"] != "file").all(|e|e.get("declared_sides").is_none()));
            if edge["kind"] == "required" {
                assert_eq!(local["declared_sides"], json!(["both"]));
                assert_eq!(local["status"], "missing"); assert_eq!(edge["status"], "mixed");
            } else {
                assert_eq!(local["declared_sides"], json!(["client"]));
                assert_eq!(local["version_range"], "[0.6.6,0.7)"); assert_eq!(edge["status"], "no_problem");
            }
        }
    }
}

#[test]
fn unresolved_grouping_never_uses_equal_titles_or_crosses_provider_namespaces() {
    let mut edges = Vec::new();
    for (provider, id, project) in [("modrinth", "modrinth:1689768", "1689768"),
        ("curseforge", "curseforge:1689768@7", "1689768"), ("curseforge", "curseforge:1689768", "1689768"),
        ("modrinth", "modrinth:version@7tEfOcA7", ""), ("file", "MezzConfig", "")] {
        let mut e = relation("jei.jar", None, id, provider, "required", None, modmeta::RangeMatch::Unknown);
        if !project.is_empty() { e["_project_id"] = json!(project); }
        e["dependency_name"] = json!("MezzConfig"); edges.push(e);
    }
    let groups = grouping::group(&edges, &mut false, RelationSettings::default().max_bytes);
    assert_eq!(groups.len(), 4);
    assert_eq!(groups.iter().map(|g|g["evidence"].as_array().unwrap().len()).collect::<Vec<_>>(), [1,2,1,1]);
}

#[test]
fn squaremap_package_providers_stay_separate_outgoing_only_and_external_edges_survive() {
    let mut square = row("squaremap"); let external = row("external"); let mut consumer = row("consumer");
    let ids = [("adventure_platform_neoforge", "7.2.0"), ("cloud", "2.1.0")];
    let mut measured = Vec::new(); let mut scopes = Vec::new();
    for (id, version) in ids {
        square.provided.push(modmeta::ProvidedId { id:id.into(), provider_mod_id:id.into(), provider_version:Some(version.into()), depth:2 });
        square.metadata.depends.push(modmeta::ModDependencyRef { mod_id:id.into(), version_range:Some("*".into()) });
        measured.push(json!({"mod_id":id,"kind":"depends","provider_file":square.file,"provider_version":version,"version_range":"*","status":"satisfied","status_label":"正常"}));
        scopes.push(json!({"mod_id":id,"kind":"required","side":"both","version_range":"*"}));
    }
    // The actual diagnostic also contains a satisfied runtime and an unmatched optional mod.
    let mut live_measured = measured.clone();
    live_measured.push(json!({"mod_id":"neoforge","kind":"depends","status":"satisfied","version_range":"[21.0,)","provider_version":"26.3.0.113"}));
    live_measured.push(json!({"mod_id":"moonrise","kind":"recommends","status":"no_problem","version_range":"*"}));
    let mut isolated = vec![json!({"file":square.file,"diagnosis":{"dependencies":live_measured}})];
    attach(&mut isolated,std::slice::from_ref(&square),Some(&json!({})));
    let view = &isolated[0]["dependency_relations"];
    assert_eq!(view["outgoing_total"],4); assert_eq!(view["incoming_total"],0);
    assert_eq!(view["outgoing"].as_array().unwrap().len(),4); assert_eq!(view["incoming"],json!([]));
    // The publisher maps both IDs to Moonrise: same row, distinct evidence.
    let mut enriched = square.clone();
    let mut mr = matched(Provider::Modrinth,"PFb7ZqK6","hAl8UrIV",Some("KOHu7RCS"));
    mr.exact_file.as_mut().unwrap().dependencies.as_mut().unwrap()[0].kind = DependencyKind::Optional;
    enriched.enrichment.file_metadata.push(mr);
    attach(&mut isolated,&[enriched],Some(&json!({})));
    assert_eq!(isolated[0]["dependency_relations"]["outgoing_total"],4);
    let moon = isolated[0]["dependency_relations"]["outgoing"].as_array().unwrap().iter().find(|r| r["dependency_name"] == "Moonrise").unwrap();
    assert_eq!(moon["kind"], "optional"); assert!(moon["target_file"].is_null());
    let evidence = moon["evidence"].as_array().unwrap(); assert_eq!(evidence.len(),2);
    assert!(evidence.iter().any(|e| e["dependency_id"] == "moonrise"));
    assert!(evidence.iter().any(|e| e["dependency_id"] == "modrinth:KOHu7RCS"));
    assert_eq!(isolated[0]["dependency_relations"]["incoming_total"],0);
    // Another JAR really does need squaremap's cloud, and squaremap depends on an external mod.
    consumer.metadata.depends.push(modmeta::ModDependencyRef {mod_id:"cloud".into(),version_range:None});
    square.metadata.depends.push(modmeta::ModDependencyRef {mod_id:"external".into(),version_range:None});
    let rows = [square, external, consumer];
    for fresh in [false, true] {
        let mut mods: Vec<_> = rows.iter().map(|r|json!({"file":r.file})).collect();
        mods[0]["diagnosis"] = json!({"dependencies":measured});
        let mut fact = json!({"file":rows[0].file,"provided":rows[0].provided,"complete":true,"metadata":{}});
        if fresh { fact["metadata"]["display_dependencies"] = json!(scopes); }
        attach(&mut mods,&rows,Some(&json!({"local_facts":[fact]})));
        let view = &mods[0]["dependency_relations"];
        assert_eq!(view["outgoing_total"], 3); assert_eq!(view["incoming_total"], 1);
        assert_eq!(view["incoming"][0]["source_file"], "consumer.jar");
        assert_eq!(mods[1]["dependency_relations"]["incoming_total"], 1);
        assert_eq!(mods[2]["dependency_relations"]["outgoing_total"], 1);
        let out = view["outgoing"].as_array().unwrap();
        for (id, version) in ids {
            let edge = out.iter().find(|r|r["dependency_id"] == id).unwrap();
            assert_eq!(edge["provided_in_source"], true); assert_eq!(edge["target_file"], "squaremap.jar");
            assert_eq!(edge["status"], "satisfied"); assert_eq!(edge["target_version"], version);
            let ev = edge["evidence"].as_array().unwrap(); assert_eq!(ev.len(), 1);
            assert_eq!(ev[0]["declared_sides"], if fresh { json!(["both"]) } else { Value::Null });
        }
        let ext = &mods[1]["dependency_relations"]["incoming"][0];
        assert_eq!(ext["source_file"], "squaremap.jar"); assert!(ext.get("provided_in_source").is_none());
    }
}

#[test]
fn unchanged_cached_rows_can_exceed_old_two_mib_budget_on_next_projection() {
    let mut consumer = row("consumer");
    // Each admitted range is present on both the group and its evidence.
    for i in 0..80 {
        consumer.metadata.depends.push(modmeta::ModDependencyRef {
            mod_id: format!("unresolved{i}"), version_range: Some("x".repeat(16 * 1024)),
        });
    }
    let rows = [consumer];
    let old = views_with(&rows, RelationSettings { max_bytes: 2 * 1024 * 1024, ..Default::default() });
    let old = &old[0]["dependency_relations"];
    assert_eq!(old["partial"], true);
    assert!(old["outgoing"].as_array().unwrap().len() < 80);
    let raised = views(&rows);
    let raised = &raised[0]["dependency_relations"];
    assert_eq!(raised["partial"], false);
    assert_eq!(raised["outgoing"].as_array().unwrap().len(), 80);
    assert!(serde_json::to_vec(&raised["outgoing"]).unwrap().len() > 2 * 1024 * 1024);
}

#[test]
fn byte_limit_is_inclusive_and_rechecked_after_adding_group_evidence() {
    let edge = relation("a", None, "b", "file", "required", None, modmeta::RangeMatch::Unknown);
    let raw_bytes = edge.to_string().len() * 2;
    let mut graph = Edges::default();
    graph.settings.max_bytes = raw_bytes - 1;
    graph.add(edge.clone());
    assert!(graph.partial && graph.rows.is_empty());
    graph.partial = false;
    graph.settings.max_bytes = raw_bytes;
    graph.add(edge);
    assert!(!graph.partial && graph.rows.len() == 1);
    assert!(grouping::group(&graph.rows, &mut graph.partial, raw_bytes).is_empty());
    assert!(graph.partial);
}

#[tokio::test]
async fn next_information_request_reads_updated_limits_without_a_new_scan() {
    use crate::{api_mods::{operations::tests::install_test_transport, tests::http_fixture}, config::ConfigValue, mod_operations::Kind};
    use std::io::Write;
    let (base, app, _, temp) = http_fixture().await;
    install_test_transport(&app).await;
    let file = std::fs::File::create(temp.path().join("instances/inst/mods/consumer.jar")).unwrap();
    let mut archive = zip::ZipWriter::new(file);
    archive.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
    let dependencies: BTreeMap<_, _> = (0..30).map(|n| (format!("dep{n}"), "*")).collect();
    let metadata = json!({"schemaVersion":1,"id":"consumer","version":"1","depends":dependencies});
    archive.write_all(metadata.to_string().as_bytes()).unwrap();
    archive.finish().unwrap();
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), app.mod_operations().tasks.wait_idle()).await.unwrap();

    let client = reqwest::Client::new();
    for limit in [10, 20] {
        app.config_store().set(crate::relation_settings::NAMESPACE, "per_direction", ConfigValue::Integer(limit)).await.unwrap();
        let body: Value = client.get(format!("{base}/api/instances/inst/mods/information"))
            .header("Cookie", "mcs_session=test").send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
        let consumer = body["mods"].as_array().unwrap().iter().find(|m| m["file"] == "consumer.jar").unwrap();
        let rel = &consumer["dependency_relations"];
        assert_eq!(rel["outgoing_total"], 30);
        assert_eq!(rel["outgoing"].as_array().unwrap().len(), limit as usize);
        assert_eq!(rel["outgoing_partial"], true);
        assert!(rel["outgoing_issues"].as_array().unwrap().iter().any(|v|
            v.as_str().unwrap().contains(&format!("前 {limit} 项"))));
    }
}
