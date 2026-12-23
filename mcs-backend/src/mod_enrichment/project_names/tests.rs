use super::*;
use std::sync::{Mutex as StdMutex,atomic::{AtomicUsize,Ordering}};
#[derive(Default)]
struct Transport {
    calls:StdMutex<Vec<(String,Value)>>,
    response:Option<Value>, status:u16, slow_cf_from:usize,
    active:AtomicUsize, peak:AtomicUsize,
}
struct Active<'a>(&'a AtomicUsize);
impl Drop for Active<'_> {fn drop(&mut self){self.0.fetch_sub(1,Ordering::SeqCst);}}
impl Transport {
    async fn answer(&self,url:&str,ids:Value,cf:bool)->Result<HttpResponse,TransportError>{
        self.calls.lock().unwrap().push((url.into(),ids.clone()));
        let active=self.active.fetch_add(1,Ordering::SeqCst)+1;
        self.peak.fetch_max(active,Ordering::SeqCst); let _active=Active(&self.active);
        if cf && self.slow_cf_from != 0 && self.calls.lock().unwrap().len() >= self.slow_cf_from {tokio::time::sleep(Duration::from_secs(60)).await;}
        let rows:Vec<_>=ids.as_array().unwrap().iter().map(|id|json!({"id":id,"title":format!("Title {id}"),"name":format!("Title {id}"),"dependencies":[{"modId":999999}],"icon_url":"https://unrequested.invalid/icon"})).collect();
        let body=self.response.clone().unwrap_or_else(||if cf {json!({"data":rows})} else {json!(rows)});
        Ok(HttpResponse{status:if self.status==0 {200} else {self.status},headers:if self.status==503 {vec![("retry-after".into(),"0".into())]}else{Vec::new()},body:serde_json::to_vec(&body).unwrap()})
    }
}
#[async_trait]
impl HttpTransport for Transport {
    async fn post_json(&self,url:&str,headers:&[(String,String)],body:&Value)->Result<HttpResponse,TransportError>{
        assert!(url.ends_with("/mods"),"unexpected recursive/file request: {url}");
        assert!(headers.iter().any(|(k,v)|k=="x-api-key" && v=="isolated-test-key"));
        self.answer(url,body["modIds"].clone(),true).await
    }
    async fn get(&self,url:&str,_:&[(String,String)],max:u64)->Result<HttpResponse,TransportError>{
        assert_eq!(max,RESPONSE_CAP as u64);
        let parsed=reqwest::Url::parse(url).unwrap(); assert!(parsed.path().ends_with("/projects"));
        let ids=parsed.query_pairs().find(|(k,_)|k=="ids").unwrap().1.into_owned();
        self.answer(url,serde_json::from_str(&ids).unwrap(),false).await
    }
}
struct Keys(bool);
impl ApiKeyProvider for Keys {fn curseforge_api_key(&self)->Option<String>{assert!(self.0,"disabled provider read credentials");Some("isolated-test-key".into())}}
fn service(root:&std::path::Path,transport:Arc<Transport>,enabled:bool,mr:bool,cf:bool)->EnrichmentService {
    let mut config=EnrichmentConfig::new(root);config.enabled=enabled;config.modrinth_enabled=mr;config.curseforge_enabled=cf;config.max_retries=0;config.http_concurrency=Some(1);
    EnrichmentService::new(config).unwrap().with_transport(transport).with_api_keys(Arc::new(Keys(enabled && cf)))
}
fn request(provider:Provider,id:&str)->ProjectName {ProjectName{provider,project_id:id.into(),name:None,checked_ms:0,retry_after_ms:0}}
#[tokio::test]
async fn project_names_batch_budget_dedup_cache_and_progress_without_recursion(){
    let root=tempfile::tempdir().unwrap();let transport=Arc::new(Transport::default());let svc=service(root.path(),transport.clone(),true,true,true);
    let mut requests:Vec<_>=(1..=2101).map(|n|request(Provider::CurseForge,&n.to_string())).collect();
    requests.extend(requests.clone());
    let names=svc.direct_project_names(requests).await;
    assert_eq!(names.len(),2101);assert!(names.iter().all(|n|n.name.is_some()));
    assert_eq!(svc.direct_project_names(names.clone()).await,names);
    let calls=transport.calls.lock().unwrap();assert_eq!(calls.len(),33);
    assert!(calls.iter().all(|(_,ids)|ids.as_array().unwrap().len()<=64));
    assert_eq!(calls.iter().map(|(_,ids)|ids.as_array().unwrap().len()).sum::<usize>(),2101);
}
#[tokio::test]
async fn project_names_provider_switches_and_canonical_ids_precede_secrets_and_http(){
    for (enabled,mr,cf) in [(false,true,true),(true,false,false),(true,true,false),(true,false,true)] {
        let root=tempfile::tempdir().unwrap();let transport=Arc::new(Transport::default());let svc=service(root.path(),transport.clone(),enabled,mr,cf);
        let result=svc.direct_project_names(vec![request(Provider::CurseForge,"1315611"),request(Provider::Modrinth,"AbCd1234"),request(Provider::CurseForge,"01315611"),request(Provider::Modrinth,"../bad")]).await;
        let expected=if !enabled {0}else {usize::from(mr)+usize::from(cf)};
        assert_eq!(transport.calls.lock().unwrap().len(),expected);assert_eq!(result.len(),expected);
    }
}
#[tokio::test]
async fn project_names_wrong_ids_conflicts_failures_and_negative_backoff_keep_known_labels(){
    for (response,status) in [
        (json!({"data":[{"id":938917,"name":"Wrong project"}]}),200),
        (json!({"data":[{"id":1315611,"name":"A"},{"id":1315611,"name":"B"}]}),200),
        (json!({"data":[{"id":"1315611","name":"String id is not canonical CF"}]}),200),
        (json!({"data":[{"id":1315611,"name":"x".repeat(513)}]}),200),
        (json!({"data":[{"id":1315611,"name":"wrong\u{0001}title"}]}),200),
        (json!({"data":[]}),404), (json!({"data":[]}),500),
        (json!({"data":[{"id":1315611,"name":"x".repeat(RESPONSE_CAP)}]}),200),
    ] {
        let root=tempfile::tempdir().unwrap();let transport=Arc::new(Transport{response:Some(response),status,..Default::default()});let svc=service(root.path(),transport.clone(),true,true,true);
        let mut prior=request(Provider::CurseForge,"1315611");prior.name=Some("Previously verified".into());prior.checked_ms=1;
        let names=svc.direct_project_names(vec![prior]).await;assert_eq!(names[0].name.as_deref(),Some("Previously verified"));
        assert_eq!(names[0].retry_after_ms-names[0].checked_ms,FAILURE_BACKOFF_MS);
        assert_eq!(svc.direct_project_names(names.clone()).await,names);assert_eq!(transport.calls.lock().unwrap().len(),1);
    }
}
#[tokio::test]
async fn project_names_deadline_retains_other_provider_success_and_drains_owned_futures(){
    let root=tempfile::tempdir().unwrap();let transport=Arc::new(Transport{slow_cf_from:3,..Default::default()});let svc=service(root.path(),transport.clone(),true,true,true);
    let mut inputs=vec![request(Provider::Modrinth,"AbCd1234")];
    inputs.extend((1..=400).map(|n|request(Provider::CurseForge,&n.to_string())));
    let names=tokio::time::timeout(Duration::from_secs(2),svc.direct_project_names_with_timeout(inputs,Duration::from_millis(50))).await.unwrap();
    assert!(names.iter().find(|n|n.provider==Provider::Modrinth).unwrap().name.is_some());
    assert_eq!(names.iter().filter(|n|n.provider==Provider::CurseForge && n.name.is_some()).count(),64);
    assert_eq!(names.iter().filter(|n|n.checked_ms==0 && n.retry_after_ms>0).count(),400-128);
    assert_eq!(svc.direct_project_names(names.clone()).await,names);
    assert_eq!(transport.calls.lock().unwrap().len(),3);
    assert_eq!(transport.active.load(Ordering::SeqCst),0);assert_eq!(transport.peak.load(Ordering::SeqCst),1);assert_eq!(svc.request_slots.available_permits(),1);
}
#[tokio::test]
async fn project_names_production_post_stream_enforces_cap(){
    use tokio::io::{AsyncReadExt,AsyncWriteExt};
    for chunked in [false,true] {
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();let address=listener.local_addr().unwrap();
        let server=tokio::spawn(async move {
            let(mut stream,_)=listener.accept().await.unwrap();let mut buf=[0u8;4096];let _=stream.read(&mut buf).await.unwrap();
            let response=if chunked {"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n20\r\n01234567890123456789012345678901\r\n0\r\n\r\n"}else{"HTTP/1.1 200 OK\r\nContent-Length: 100000000\r\n\r\n"};
            stream.write_all(response.as_bytes()).await.unwrap();
        });
        let transport=ReqwestTransport::new(Duration::from_secs(2)).unwrap();
        assert!(matches!(transport.post_json_bounded(&format!("http://{address}/mods"),&[],&json!({}),16).await,Err(TransportError::TooLarge)));
        server.await.unwrap();
    }
}

#[tokio::test]
async fn project_names_batches_are_separate_across_providers_and_mr_ids_are_case_sensitive() {
    let root=tempfile::tempdir().unwrap();let transport=Arc::new(Transport::default());let svc=service(root.path(),transport.clone(),true,true,true);
    let requests:Vec<_>=(1..=40).flat_map(|n|[request(Provider::CurseForge,&n.to_string()),request(Provider::Modrinth,&format!("Test{n}"))]).collect();
    assert_eq!(svc.direct_project_names(requests).await.len(),80);
    {
        let calls=transport.calls.lock().unwrap();assert_eq!(calls.len(),2);assert_eq!(calls.iter().map(|(_,ids)|ids.as_array().unwrap().len()).sum::<usize>(),80);
    }
    let wrong=Arc::new(Transport{response:Some(json!([{"id":"abcd1234","title":"Wrong case"}])),..Default::default()});
    let svc=service(root.path(),wrong,true,true,true);
    let result=svc.direct_project_names(vec![request(Provider::Modrinth,"AbCd1234")]).await;assert!(result[0].name.is_none());
}
#[tokio::test]
async fn project_names_failure_cache_does_not_override_a_known_name_from_another_root() {
    let root=tempfile::tempdir().unwrap();let transport=Arc::new(Transport::default());let svc=service(root.path(),transport.clone(),true,true,true);
    let mut known=request(Provider::CurseForge,"938917");known.name=Some("Known title".into());known.checked_ms=1;
    let mut failed=known.clone();failed.name=None;failed.checked_ms=now_ms();failed.retry_after_ms=failed.checked_ms+FAILURE_BACKOFF_MS;
    let result=svc.direct_project_names(vec![known,failed]).await;assert_eq!(result[0].name.as_deref(),Some("Known title"));assert_eq!(transport.calls.lock().unwrap().len(),0);
    let forbidden=svc.with_api_keys(Arc::new(Keys(false)));assert_eq!(forbidden.direct_project_names(result.clone()).await,result);
}

#[tokio::test]
async fn project_names_retry_budget_bounds_even_immediately_ready_failures() {
    let root=tempfile::tempdir().unwrap();let transport=Arc::new(Transport{status:503,..Default::default()});let mut svc=service(root.path(),transport.clone(),true,true,true);
    svc.config.max_retries=10_000;
    let result=svc.direct_project_names(vec![request(Provider::Modrinth,"AbCd1234"),request(Provider::CurseForge,"938917")]).await;
    assert_eq!(transport.calls.lock().unwrap().len(),6);assert!(result.iter().all(|n|n.name.is_none()));
}
#[test]
fn project_names_require_coherent_canonical_exact_root_identity() {
    let mut mr=ProviderMatch{provider:Provider::Modrinth,project_id:"Root1234".into(),version_id:Some("Vers1234".into()),..Default::default()};
    assert!(ProjectName::valid_root(&mr));mr.file_id=Some("123".into());assert!(!ProjectName::valid_root(&mr));
    let mut cf=ProviderMatch{provider:Provider::CurseForge,project_id:"333396".into(),file_id:Some("6891800".into()),version_id:Some("6891800".into()),..Default::default()};
    assert!(ProjectName::valid_root(&cf));cf.version_id=Some("6891801".into());assert!(!ProjectName::valid_root(&cf));
    cf.version_id=None;assert!(ProjectName::valid_root(&cf));cf.project_id="0333396".into();assert!(!ProjectName::valid_root(&cf));
}

#[tokio::test]
async fn project_names_cached_installed_projects_do_not_crowd_out_missing_optional_names() {
    let root=tempfile::tempdir().unwrap();let transport=Arc::new(Transport::default());let svc=service(root.path(),transport.clone(),true,true,true);let now=now_ms();
    let mut requests:Vec<_>=(1..=300).map(|n|ProjectName {provider:Provider::CurseForge,project_id:n.to_string(),name:Some(format!("Cached {n}")),checked_ms:now,retry_after_ms:now+SUCCESS_TTL_MS}).collect();
    requests.extend([request(Provider::CurseForge,"1315611"),request(Provider::CurseForge,"938917")]);
    let names=svc.direct_project_names(requests).await;assert_eq!(names.len(),302);
    let calls=transport.calls.lock().unwrap();assert_eq!(calls.len(),1);assert_eq!(calls[0].1.as_array().unwrap().len(),2);
    assert!(names.iter().filter(|n|n.project_id=="1315611" || n.project_id=="938917").all(|n|n.name.is_some()));
}
