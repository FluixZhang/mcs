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
    for n in 1..=2050 {
        let mut m=matched(Provider::CurseForge,&n.to_string(),&(n+3000).to_string(),None);
        m.title=Some(format!("Title {n}")); labels.verified_match(&m,&mut graph);
    }
    assert!(graph.partial,"bounded display index must mark partial scope");
    let dep=|id:&str|PlatformDependency {project_id:Some(id.into()),version_id:None,kind:DependencyKind::Optional};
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
    consumer.enrichment.file_metadata[0].dependency_graph.as_mut().unwrap().nodes.extend(std::iter::repeat_n(node,100));
    let result=views(&[consumer]); assert_eq!(result[0]["dependency_relations"]["partial"],true);
    assert!(serde_json::to_vec(&result).unwrap().len() < MAX_BYTES);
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
