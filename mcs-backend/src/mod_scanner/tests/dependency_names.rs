use super::*;
use crate::{mod_enrichment::{ProjectName,Provider,ProviderMatch,EnrichmentService,EnrichmentConfig,HttpTransport,HttpResponse,TransportError,ApiKeyProvider},mod_platform::{ExactFileMetadata,PlatformDependency,DependencyKind}};
use std::sync::atomic::{AtomicUsize,AtomicBool,Ordering};
#[derive(Default)]
struct Transport {calls:AtomicUsize,fail:AtomicBool,requests:Mutex<Vec<serde_json::Value>>,mutate:Option<PathBuf>,block:bool,entered:tokio::sync::Notify,active:AtomicUsize}
struct Active<'a>(&'a AtomicUsize);
impl Drop for Active<'_> {fn drop(&mut self){self.0.fetch_sub(1,Ordering::SeqCst);}}
#[async_trait]
impl HttpTransport for Transport {
    async fn post_json(&self,url:&str,_:&[(String,String)],body:&serde_json::Value)->Result<HttpResponse,TransportError>{
        assert!(url.ends_with("/mods"),"display pass must not recurse: {url}");self.calls.fetch_add(1,Ordering::SeqCst);
        let ids=body["modIds"].as_array().unwrap();assert!(ids.len()<=64);
        self.requests.lock().unwrap().push(body["modIds"].clone());
        self.active.fetch_add(1,Ordering::SeqCst);let _active=Active(&self.active);self.entered.notify_one();
        if self.block {std::future::pending::<()>().await;}
        if let Some(path)=&self.mutate {std::fs::OpenOptions::new().append(true).open(path).unwrap().write_all(b"changed").unwrap();}
        let rows:Vec<_>=ids.iter().map(|id|serde_json::json!({"id":id,"name":format!("Fixture project {id}"),"dependencies":[{"modId":12345678}]})).collect();
        Ok(HttpResponse{status:if self.fail.load(Ordering::SeqCst){500}else{200},headers:Vec::new(),body:serde_json::to_vec(&serde_json::json!({"data":rows})).unwrap()})
    }
    async fn get(&self,url:&str,_:&[(String,String)],_:u64)->Result<HttpResponse,TransportError>{panic!("unexpected display fetch: {url}")}
}
struct Keys;
impl ApiKeyProvider for Keys {fn curseforge_api_key(&self)->Option<String>{Some("isolated-test-key".into())}}
struct Adapter {native:EnrichmentService,file_calls:AtomicUsize, invalid:bool,mods:PathBuf,extra_deps:usize}
#[async_trait]
impl ModEnrichment for Adapter {
    fn provider_policy(&self)->Option<u8>{Some(2)}
    async fn enrich_file(&self,input:EnrichmentInput)->Result<EnrichmentOutput,String>{
        self.file_calls.fetch_add(1,Ordering::SeqCst);
        let mut deps=vec![
            PlatformDependency{project_id:Some("1315611".into()),version_id:None,kind:DependencyKind::Optional},
            PlatformDependency{project_id:Some("938917".into()),version_id:None,kind:DependencyKind::Optional},
            PlatformDependency{project_id:None,version_id:Some("777777".into()),kind:DependencyKind::Required},
            PlatformDependency{project_id:Some("01315611".into()),version_id:None,kind:DependencyKind::Unknown},
        ];
        let start=1000+input.file.trim_end_matches(".jar").parse::<usize>().unwrap_or(0)*self.extra_deps;
        deps.extend((start..start+self.extra_deps).map(|id|PlatformDependency{project_id:Some(id.to_string()),version_id:None,kind:DependencyKind::Optional}));
        let matched=ProviderMatch{provider:Provider::CurseForge,project_id:"333396".into(),version_id:Some("6891800".into()),file_id:Some("6891800".into()),title:Some("Root fixture".into()),
            exact_file:Some(ExactFileMetadata{sha1:Some(if self.invalid {"0".repeat(40)}else{input.sha1}),size:Some(std::fs::metadata(self.mods.join(&input.file)).unwrap().len()),dependencies:Some(deps),..Default::default()}),..Default::default()};
        Ok(EnrichmentOutput{enrichment:Enrichment{file_metadata:vec![matched],checked_ms:Some(now_ms()),provider_policy:Some(2),..Default::default()},icon:None})
    }
    async fn enrich_dependency_names(&self,projects:Vec<ProjectName>)->Result<Vec<ProjectName>,String>{Ok(self.native.direct_project_names(projects).await)}
}
fn adapter(root:&Path,transport:Arc<Transport>,invalid:bool)->Arc<Adapter>{
    let mut config=EnrichmentConfig::new(root);config.modrinth_enabled=false;config.max_retries=0;
    Arc::new(Adapter{native:EnrichmentService::new(config).unwrap().with_transport(transport).with_api_keys(Arc::new(Keys)),file_calls:AtomicUsize::new(0),invalid,mods:root.join("instance/mods"),extra_deps:0})
}
#[tokio::test]
async fn sync_dependency_names_migrates_unchanged_rows_persists_and_reuses_without_changing_facts(){
    let mut h=Harness::new();let transport=Arc::new(Transport::default());let provider=adapter(&h.root,transport.clone(),false);h.scanner=h.scanner.with_enrichment(provider.clone());
    for name in ["first","second"] {write_jar(&h.mods,&format!("{name}.jar"),&[("fabric.mod.json",&fabric(name,"1"))]);}
    h.scanner.scan_now(h.request(ScanMode::Full)).await.unwrap();
    h.scanner.scan_now(h.request(ScanMode::Incremental)).await.unwrap();
    let before=h.scanner.list_files("inst").await.unwrap();let calls=provider.file_calls.load(Ordering::SeqCst);
    assert_eq!(transport.calls.load(Ordering::SeqCst),0,"only explicit Sync may do this display work");
    assert!(before.iter().all(|r|r.enrichment.file_metadata[0].dependency_names.is_empty()));
    assert!(serde_json::to_value(&before[0].enrichment.file_metadata[0]).unwrap().get("dependency_names").is_none(),"old serde representation remains valid");
    h.scanner.scan_now(h.request(ScanMode::Sync)).await.unwrap();
    assert_eq!(provider.file_calls.load(Ordering::SeqCst),calls,"normal per-file enrichment was correctly skipped for unchanged rows");
    assert_eq!(transport.calls.load(Ordering::SeqCst),1);
    assert_eq!(transport.requests.lock().unwrap()[0].as_array().unwrap().len(),2,"one deduplicated batch across physical files");
    let after=h.scanner.list_files("inst").await.unwrap();
    for (before,after) in before.iter().zip(&after) {
        let names=&after.enrichment.file_metadata[0].dependency_names;
        assert_eq!(names.len(),2);assert!(names.iter().all(|n|n.name.as_deref().unwrap().starts_with("Fixture project")));
        assert!(after.enrichment.file_metadata[0].dependency_graph.is_none());
        let mut stripped=after.enrichment.clone();for m in &mut stripped.file_metadata {m.dependency_names.clear();}
        assert_eq!(stripped,before.enrichment,"labels are the only changed metadata");
        assert_eq!(after.hashes,before.hashes);assert_eq!(after.provided,before.provided);
        let decide=|r:&CachedFile| crate::mod_platform::decide(&r.enrichment.file_metadata.iter().collect::<Vec<_>>(),&r.hashes.sha1,&r.hashes.sha512,r.size,"1.21.1",Some("neoforge"));
        assert_eq!(decide(before),decide(after),"no changed diagnosis, dependency completeness or policy");
    }
    let new_transport=Arc::new(Transport::default());let provider=adapter(&h.root,new_transport.clone(),false);
    h.scanner=h.scanner.with_enrichment(provider.clone());h.scanner.scan_now(h.request(ScanMode::Sync)).await.unwrap();
    assert_eq!(provider.file_calls.load(Ordering::SeqCst),0);assert_eq!(new_transport.calls.load(Ordering::SeqCst),0,"cache must survive a new enrichment service");
    assert_eq!(h.scanner.list_files("inst").await.unwrap()[0].enrichment,after[0].enrichment);
}
#[tokio::test]
async fn sync_dependency_names_unverified_roots_do_not_request_names(){
    let mut h=Harness::new();let transport=Arc::new(Transport::default());h.scanner=h.scanner.with_enrichment(adapter(&h.root,transport.clone(),true));
    write_jar(&h.mods,"test.jar",&[("fabric.mod.json",&fabric("test","1"))]);h.scanner.scan_now(h.request(ScanMode::Sync)).await.unwrap();
    assert_eq!(transport.calls.load(Ordering::SeqCst),0);assert!(h.scanner.list_files("inst").await.unwrap()[0].enrichment.file_metadata[0].dependency_names.is_empty());
}
#[tokio::test]
async fn sync_dependency_names_http_failure_keeps_exact_facts_and_is_cached_as_unknown(){
    let mut h=Harness::new();let transport=Arc::new(Transport::default());transport.fail.store(true,Ordering::SeqCst);h.scanner=h.scanner.with_enrichment(adapter(&h.root,transport.clone(),false));
    write_jar(&h.mods,"test.jar",&[("fabric.mod.json",&fabric("test","1"))]);h.scanner.scan_now(h.request(ScanMode::Sync)).await.unwrap();
    let rows=h.scanner.list_files("inst").await.unwrap();let matched=&rows[0].enrichment.file_metadata[0];assert_eq!(matched.exact_file.as_ref().unwrap().dependencies.as_ref().unwrap().len(),4);
    assert!(matched.dependency_names.iter().all(|n|n.name.is_none() && n.retry_after_ms>n.checked_ms));assert_eq!(matched.dependency_names.len(),2);
    assert!(rows[0].enrichment.fetch_error.is_none());assert!(matched.dependency_graph.is_none());
    h.scanner.scan_now(h.request(ScanMode::Sync)).await.unwrap();assert_eq!(transport.calls.load(Ordering::SeqCst),1);
}

#[tokio::test]
async fn sync_dependency_names_fetches_all_batches_in_one_sync() {
    let mut h=Harness::new();let transport=Arc::new(Transport::default());let mut provider=adapter(&h.root,transport.clone(),false);Arc::get_mut(&mut provider).unwrap().extra_deps=128;
    h.scanner=h.scanner.with_enrichment(provider);
    for i in 0..17 { write_jar(&h.mods,&format!("{i}.jar"),&[("fabric.mod.json",&fabric(&format!("root{i}"),"1"))]); }
    for _ in 0..2 {
        h.scanner.scan_now(h.request(ScanMode::Sync)).await.unwrap();
        let rows=h.scanner.list_files("inst").await.unwrap();assert_eq!(rows.len(),17);
        assert!(rows.iter().all(|r|r.enrichment.file_metadata[0].dependency_names.len()==130));
    }
    let count: usize=17*128+2;
    assert_eq!(transport.calls.load(Ordering::SeqCst),count.div_ceil(64));
    let requests=transport.requests.lock().unwrap();let ids:Vec<_>=requests.iter().flat_map(|r|r.as_array().unwrap().iter().map(|v|v.as_u64().unwrap())).collect();
    assert_eq!(ids.len(),count);assert_eq!(ids.iter().collect::<std::collections::BTreeSet<_>>().len(),count);
}
#[tokio::test]
async fn sync_dependency_names_remain_inside_final_restat_and_atomic_publication() {
    let mut h=Harness::new();write_jar(&h.mods,"test.jar",&[("fabric.mod.json",&fabric("test","1"))]);
    let transport=Arc::new(Transport{mutate:Some(h.mods.join("test.jar")),..Default::default()});
    h.scanner=h.scanner.with_enrichment(adapter(&h.root,transport.clone(),false));
    h.scanner.scan_now(h.request(ScanMode::Full)).await.unwrap();let before=h.scanner.list_files("inst").await.unwrap();
    let error=h.scanner.scan_now(h.request(ScanMode::Sync)).await.unwrap_err();assert!(error.to_string().contains("变化"));
    assert_eq!(transport.calls.load(Ordering::SeqCst),1);
    let after=h.scanner.list_files("inst").await.unwrap();assert_eq!(after[0].last_generation,before[0].last_generation);assert_eq!(after[0].enrichment,before[0].enrichment);
}
struct CancelJournal(AtomicBool);
#[async_trait]
impl ScanJournal for CancelJournal {
    fn cancelled(&self)->bool{self.0.load(Ordering::SeqCst)}
    fn publication(&self)->Result<Box<dyn Send>,String>{if self.cancelled(){Err("cancelled".into())}else{Ok(Box::new(()))}}
    async fn record(&self,_:ScanEvent)->Result<(),String>{Ok(())}
    async fn begin_log(&self,_:&str,_:&str,_:&str)->Result<(),String>{Ok(())}
    async fn append_log(&self,_:&str,_:&str,_:&[String])->Result<(),String>{Ok(())}
    async fn finish_log(&self,_:&str,_:&str,_:&[String])->Result<(),String>{Ok(())}
}
#[tokio::test]
async fn sync_dependency_names_cancellation_drains_network_and_does_not_publish_labels() {
    let mut h=Harness::new();write_jar(&h.mods,"test.jar",&[("fabric.mod.json",&fabric("test","1"))]);
    let transport=Arc::new(Transport{block:true,..Default::default()});let journal=Arc::new(CancelJournal(AtomicBool::new(false)));
    h.scanner=h.scanner.with_enrichment(adapter(&h.root,transport.clone(),false)).with_journal(journal.clone());
    h.scanner.scan_now(h.request(ScanMode::Full)).await.unwrap();let before=h.scanner.list_files("inst").await.unwrap();
    let scanner=h.scanner.clone();let request=h.request(ScanMode::Sync);let scan=tokio::spawn(async move {scanner.scan_now(request).await});
    tokio::time::timeout(std::time::Duration::from_secs(10),transport.entered.notified()).await.unwrap();
    assert_eq!(transport.active.load(Ordering::SeqCst),1);journal.0.store(true,Ordering::SeqCst);
    assert!(tokio::time::timeout(std::time::Duration::from_secs(2),scan).await.unwrap().unwrap().is_err());
    assert_eq!(transport.active.load(Ordering::SeqCst),0);
    let after=h.scanner.list_files("inst").await.unwrap();assert_eq!(after[0].last_generation,before[0].last_generation);assert_eq!(after[0].enrichment,before[0].enrichment);
}
