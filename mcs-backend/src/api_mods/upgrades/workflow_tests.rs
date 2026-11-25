//! Workflow integration: replace only the catalog acquisition boundary. Everything after
//! acquisition (descriptor parsing, analysis, journal, publish/revalidation and history)
//! uses a real Fabric instance, temporary JARs and SQLite. No JVM or remote provider.
use super::*;
use crate::modpack::ModLoaderType;
mod bindings;
mod fabric_bundle;
mod filenames;
use serde_json::Value;
use sha2::{Digest, Sha512};
use std::{
    fs,
    io::Write,
    path::{Path as FsPath, PathBuf},
};

fn jar_fixture(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for &(name, bytes) in entries {
        archive
            .start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        archive.write_all(bytes).unwrap();
    }
    archive.finish().unwrap().into_inner()
}

async fn application_fixture(loader: ModLoaderType) -> (Arc<Application>, tempfile::TempDir) {
    use crate::{
        application::{ApplicationConfig, ApplicationStore, ProcessInspector, SqliteStore},
        installer::types::LaunchSpec,
        instance::{InstanceMetadata, InstanceState},
    };
    struct Stopped;
    impl ProcessInspector for Stopped {
        fn ensure_stopped(&self, _: &FsPath) -> Result<(), AppError> {
            Ok(())
        }
        fn identity(&self, _: u32) -> Option<String> {
            None
        }
    }
    let temp = tempfile::tempdir().unwrap();
    let instances = temp.path().join("instances");
    let dir = instances.join(INSTANCE);
    let jvm = temp.path().join("java");
    fs::create_dir_all(jvm.join("bin")).unwrap();
    fs::write(jvm.join("release"), "JAVA_VERSION=\"21.0.6\"\n").unwrap();
    let java = jvm.join("bin/java");
    fs::write(&java, b"fixture; never execute").unwrap();
    fs::create_dir_all(&dir).unwrap();
    let config = ApplicationConfig {
        database_path: temp.path().join("state/db.sqlite"),
        instances_root: instances,
        java_roots: vec![jvm],
    };
    let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    store
        .insert_instance(StoredInstance {
            metadata: InstanceMetadata {
                id: INSTANCE.into(),
                name: INSTANCE.into(),
                mc_version: "1.20.1".into(),
                loader: Some(loader),
                loader_version: Some("0.15.11".into()),
                instance_dir: dir.clone(),
                launch_spec: LaunchSpec {
                    working_dir: dir,
                    java_path: java,
                    jvm_args: vec![],
                    env: Default::default(),
                },
                jvm_options: None,
                state: InstanceState::Stopped,
                pid: None,
                modpack_info: None,
                created_at: "upgrade-fixture".into(),
                updated_at: "upgrade-fixture".into(),
            },
            last_error: None,
            recovery_required: false,
        })
        .await
        .unwrap();
    (
        Application::initialize_with_inspector(config, store, Arc::new(Stopped))
            .await
            .unwrap(),
        temp,
    )
}

const INSTANCE: &str = "instance";
const ACTOR: &str = "user:upgrade-owner";
const OTHER: &str = "user:another-admin";
const ROOT: &str = "locally-renamed.jar";
const LIB: &str = "support.jar";
const ROOT_NEW: &str = "rootmod-2.jar";
const LIB_NEW: &str = "support-2.jar";

async fn request(
    f: &Fixture,
    actor: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (u16, Vec<u8>) {
    use axum::{
        body::{to_bytes, Body},
        http::Request,
    };
    use tower::ServiceExt;
    let router = routes()
        .with_state(Arc::new(ModsState { app: f.app.clone() }))
        .layer(Extension(Actor {
            sub: actor.into(),
            username: "fixture".into(),
        }));
    let payload = body.map_or_else(Vec::new, |b| serde_json::to_vec(&b).unwrap());
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(payload))
        .unwrap();
    let response = router.oneshot(req).await.unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, bytes.to_vec())
}

type Catalog = BTreeMap<(String, String, String), (&'static str, Vec<u8>)>;
tokio::task_local! { static CATALOG: Catalog; }
// Explicit exact platform declaration list for offline fixtures. Local-only
// fixtures have a known empty list, not unknown network evidence.
tokio::task_local! {static PLATFORM_DEPS: Vec<crate::mod_platform::PlatformDependency>;}

pub(super) fn fixture_acquire(
    target: &Target,
    path: &FsPath,
) -> Option<
    Result<
        (
            String,
            ModMetadata,
            Option<Vec<crate::mod_platform::PlatformDependency>>,
        ),
        String,
    >,
> {
    CATALOG
        .try_with(|rows| {
            let key = (
                target.provider.clone(),
                target.project_id.clone(),
                target.version_id.clone(),
            );
            let (filename, bytes) = rows
                .get(&key)
                .ok_or_else(|| format!("no fixture for {key:?}"))?;
            let mut f = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(path)
                .map_err(|e| e.to_string())?;
            f.write_all(bytes).map_err(|e| e.to_string())?;
            drop(f);
            let meta =
                crate::modmeta::read_mod_metadata_for_loader(path, Some(ModLoaderType::Fabric));
            assert!(meta.server_facts_complete, "invalid test JAR: {path:?}");
            Ok((
                (*filename).into(),
                meta,
                Some(PLATFORM_DEPS.try_with(Clone::clone).unwrap_or_default()),
            ))
        })
        .ok()
}

fn jar(id: &str, version: &str, depends: Value) -> Vec<u8> {
    let meta = json!({"schemaVersion":1,"id":id,"version":version,"name":id,"depends":depends});
    jar_fixture(&[("fabric.mod.json", &serde_json::to_vec(&meta).unwrap())])
}
fn target(project: &str, version: &str) -> Target {
    Target {
        provider: "mr".into(),
        project_id: project.into(),
        version_id: version.into(),
        manual_project: true,
    }
}
fn choice(file: &str, project: &str, version: &str) -> Choice {
    Choice {
        file: file.into(),
        target: target(project, version),
    }
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha512::digest(bytes))
}
fn catalog(root_bytes: &[u8], lib_bytes: &[u8]) -> Catalog {
    BTreeMap::from([
        (
            ("mr".into(), "Root".into(), "RootV2".into()),
            (ROOT_NEW, root_bytes.to_vec()),
        ),
        (
            ("mr".into(), "Lib".into(), "LibV2".into()),
            (LIB_NEW, lib_bytes.to_vec()),
        ),
    ])
}
struct Fixture {
    _quota: tokio::sync::MutexGuard<'static, ()>,
    app: Arc<Application>,
    mods: PathBuf,
    _temp: tempfile::TempDir,
    root_name: String,
    old: Vec<u8>,
    lib: Vec<u8>,
}
impl Fixture {
    async fn new(root_name: &str) -> Self {
        Self::with_root(root_name, jar("rootmod", "1.0.0", json!({}))).await
    }
    async fn with_root(root_name: &str, old: Vec<u8>) -> Self {
        static FIXTURES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let quota = FIXTURES.lock().await;
        let (app, temp) = application_fixture(ModLoaderType::Fabric).await;
        for key in ["mods_modrinth_enabled", "mods_curseforge_enabled"] {
            app.config_store()
                .set("fetcher", key, crate::config::ConfigValue::Boolean(false))
                .await
                .unwrap();
        }
        let mods = app
            .get(INSTANCE)
            .await
            .unwrap()
            .metadata
            .instance_dir
            .join("mods");
        fs::create_dir_all(&mods).unwrap();
        let lib = jar("support", "1.0.0", json!({}));
        fs::write(mods.join(root_name), &old).unwrap();
        fs::write(mods.join(LIB), &lib).unwrap();
        // A real diagnose includes a prerequisite sync. Do not handcraft the
        // durable scanner report or bypass its incarnation and parser checks.
        use crate::mod_operations::{Kind, Status};
        app.request_mod_operation(INSTANCE, Kind::Diagnose, ACTOR)
            .await
            .unwrap();
        app.mod_operations().tasks.wait_idle().await;
        let task = app
            .mod_operations()
            .tasks
            .current(INSTANCE, Kind::Diagnose)
            .unwrap();
        assert_eq!(task.status, Status::Succeeded, "{:?}", task.error);
        Self {
            _quota: quota,
            app,
            mods,
            _temp: temp,
            root_name: root_name.into(),
            old,
            lib,
        }
    }
    async fn create(&self) -> View {
        let b = Create {
            sha512: digest(&self.old),
            choice: choice(&self.root_name, "Root", "RootV2"),
        };
        workflow::create(&self.app, INSTANCE, ACTOR, b)
            .await
            .unwrap()
    }
    async fn act(&self, v: &View, act: Action) -> Result<View, AppError> {
        workflow::action(&self.app, INSTANCE, &v.id, ACTOR, v.revision, act).await
    }
    fn assert_initial(&self) {
        assert_eq!(fs::read(self.mods.join(&self.root_name)).unwrap(), self.old);
        assert_eq!(fs::read(self.mods.join(LIB)).unwrap(), self.lib);
    }
    async fn history(&self, v: &View, code: &str) -> Value {
        let op = self
            .app
            .operation_for_actor(INSTANCE, &v.unified_operation_id, ACTOR)
            .await
            .unwrap()
            .operation;
        assert_eq!(op.kind, "mod_upgrade");
        assert_eq!(op.source_id, v.id);
        assert!(matches!(
            self.app
                .operation_for_actor(INSTANCE, &v.unified_operation_id, OTHER)
                .await,
            Err(AppError::NotFound)
        ));
        let result = op.result.expect("terminal history");
        assert_eq!(result.code, code);
        result.payload
    }
}

#[tokio::test]
async fn safe_upgrade_publishes_exact_bytes_preserving_disabled_filename_and_history() {
    let f = Fixture::new("locally-renamed.jar.disabled").await;
    let bytes = jar("rootmod", "2.0.0", json!({}));
    CATALOG
        .scope(catalog(&bytes, &[]), async {
            let v = f.create().await;
            assert_eq!(v.phase, "completed", "{:?}", v.message);
            let destination = format!("{ROOT_NEW}.disabled");
            assert_eq!(v.changed_files, [destination.as_str()]);
            assert_eq!(v.edits[0].file, f.root_name);
            assert_eq!(v.edits[0].destination, destination);
            let change = &v.analysis.as_ref().unwrap().changes[0];
            assert_eq!(change.source.as_deref(), Some(f.root_name.as_str()));
            assert_eq!(change.file, destination);
            assert!(!change.enabled);
            assert_eq!(fs::read(f.mods.join(&destination)).unwrap(), bytes);
            assert_eq!(fs::read(f.mods.join(LIB)).unwrap(), f.lib);
            let mut names = fs::read_dir(&f.mods)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect::<Vec<_>>();
            names.sort();
            assert_eq!(names, vec![destination.clone(), LIB.into()]);
            assert_eq!(
                f.history(&v, "succeeded").await["changed_files"],
                json!([destination])
            );
        })
        .await;
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn conflict_requires_decision_linked_plan_replaces_only_chosen_files_and_invalidates_old_review(
) {
    let f = Fixture::new(ROOT).await;
    let bytes = jar("rootmod", "2.0.0", json!({"support":">=2.0.0"}));
    let lib2 = jar("support", "2.0.0", json!({}));
    CATALOG
        .scope(catalog(&bytes, &lib2), async {
            let v = f.create().await;
            assert_eq!(v.phase, "review");
            let issues = &v.analysis.as_ref().unwrap().issues;
            assert!(issues
                .iter()
                .any(|i| i.file == LIB && i.code == "platform_declarations_unknown"));
            assert!(matches!(
                f.act(&v, Action::Confirm(vec![])).await,
                Err(AppError::Conflict(_))
            ));
            assert!(matches!(
                workflow::action(&f.app, INSTANCE, &v.id, OTHER, v.revision, Action::Cancel).await,
                Err(AppError::NotFound)
            ));
            f.assert_initial();
            let risks = v.analysis.as_ref().unwrap().required_acceptances.clone();
            let decided = f.act(&v, Action::Decide(risks.clone())).await.unwrap();
            let saved = read_view(&f.app, ACTOR, INSTANCE, Some(&v.id))
                .await
                .ok()
                .flatten()
                .unwrap();
            assert_eq!(saved.accepted, risks);
            assert_eq!(saved.revision, decided.revision);
            f.assert_initial();
            let revised = f
                .act(&decided, Action::Plan(vec![choice(LIB, "Lib", "LibV2")]))
                .await
                .unwrap();
            assert!(revised.revision > decided.revision);
            assert!(
                revised.accepted.is_empty(),
                "resolved risks cannot retain an override"
            );
            assert!(revised.analysis.as_ref().unwrap().issues.is_empty());
            f.assert_initial();
            assert!(matches!(
                f.act(
                    &v,
                    Action::Confirm(v.analysis.as_ref().unwrap().required_acceptances.clone())
                )
                .await,
                Err(AppError::Conflict(_))
            ));
            let done = f.act(&revised, Action::Confirm(vec![])).await.unwrap();
            assert_eq!(done.phase, "completed");
            let mut changed = done.changed_files.clone();
            changed.sort();
            assert_eq!(changed, vec![ROOT_NEW, LIB_NEW]);
            assert_eq!(fs::read(f.mods.join(ROOT_NEW)).unwrap(), bytes);
            assert_eq!(fs::read(f.mods.join(LIB_NEW)).unwrap(), lib2);
            f.history(&done, "succeeded").await;
        })
        .await;
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancelling_review_survives_readback_without_installing_artifacts() {
    let f = Fixture::new(ROOT).await;
    let bytes = jar("rootmod", "2.0.0", json!({"unavailable":"*"}));
    CATALOG
        .scope(catalog(&bytes, &[]), async {
            let v = f.create().await;
            assert_eq!(v.phase, "review");
            let base = format!("/api/instances/{INSTANCE}/mods/upgrades");
            let op = format!("{base}/{}", v.id);
            let (status, redacted) = request(&f, OTHER, "GET", &base, None).await;
            assert_eq!(status, 409);
            assert!(!String::from_utf8_lossy(&redacted).contains(&v.id));
            assert_eq!(request(&f, OTHER, "GET", &op, None).await.0, 404);
            let cancel = format!("{op}/cancel");
            let body = json!({"revision": v.revision});
            assert_eq!(
                request(&f, OTHER, "POST", &cancel, Some(body.clone()))
                    .await
                    .0,
                404
            );
            let (status, bytes) = request(&f, ACTOR, "POST", &cancel, Some(body)).await;
            assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
            let cancelled: View = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(cancelled.phase, "cancelled");
            assert!(cancelled.changed_files.is_empty());
            let loaded = read_view(&f.app, ACTOR, INSTANCE, Some(&v.id))
                .await
                .ok()
                .flatten()
                .unwrap();
            assert_eq!(loaded.phase, "cancelled");
            assert_eq!(loaded.revision, cancelled.revision);
            assert!(read_view(&f.app, OTHER, INSTANCE, None)
                .await
                .ok()
                .unwrap()
                .is_none());
            assert!(f.act(&cancelled, Action::Confirm(vec![])).await.is_err());
            f.assert_initial();
            assert_eq!(
                f.history(&cancelled, "cancelled").await["changed_files"],
                json!([])
            );
        })
        .await;
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn review_acceptance_does_not_authorize_install_against_a_changed_inventory() {
    let f = Fixture::new(ROOT).await;
    let bytes = jar("rootmod", "2.0.0", json!({"support":">=2.0.0"}));
    CATALOG
        .scope(catalog(&bytes, &[]), async {
            let v = f.create().await;
            assert_eq!(v.phase, "review");
            let accepted = v.analysis.as_ref().unwrap().required_acceptances.clone();
            assert!(!accepted.is_empty());
            // A change to an unselected file must not be silently papered over by
            // checking only the old digest of the root or only mods directory mtimes.
            let external = jar("support", "9.0.0", json!({}));
            fs::write(f.mods.join(LIB), &external).unwrap();
            let result = f.act(&v, Action::Confirm(accepted)).await;
            assert!(matches!(result, Err(AppError::Conflict(_))));
            assert_eq!(fs::read(f.mods.join(ROOT)).unwrap(), f.old);
            assert_eq!(fs::read(f.mods.join(LIB)).unwrap(), external);
        })
        .await;
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn platform_only_requirement_stops_upgrade_before_any_file_is_written() {
    use crate::mod_platform::{DependencyKind, PlatformDependency};
    let f = Fixture::new(ROOT).await;
    let bytes = jar("rootmod", "2.0.0", json!({}));
    CATALOG
        .scope(
            catalog(&bytes, &[]),
            PLATFORM_DEPS.scope(
                vec![PlatformDependency {
                    project_id: Some("SupportProject".into()),
                    version_id: Some("ExactFile".into()),
                    kind: DependencyKind::Required,
                }],
                async {
                    let v = f.create().await;
                    assert_eq!(v.phase, "review", "{:?}", v.message);
                    let i = v.analysis.as_ref().unwrap().issues.iter().find(|i| i.dependency == "modrinth:SupportProject").unwrap();
                    assert_eq!(i.dependency, "modrinth:SupportProject");
                    assert_eq!(i.range, "ExactFile");
                    assert!(f.act(&v, Action::Confirm(vec![])).await.is_err());
                    f.assert_initial();
                    f.act(&v, Action::Cancel).await.unwrap();
                },
            ),
        )
        .await;
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn review_accepts_only_the_exact_current_risks_and_audits_the_override() {
    let f = Fixture::new(ROOT).await;
    let bytes = jar("rootmod", "2.0.0", json!({"support":">=2.0.0"}));
    CATALOG
        .scope(catalog(&bytes, &[]), async {
            let v = f.create().await;
            assert_eq!(v.phase, "review", "{:?}", v.message);
            let accepted = v.analysis.as_ref().unwrap().required_acceptances.clone();
            assert!(!accepted.is_empty());
            let mut extra = accepted.clone();
            extra.push("not-in-this-analysis".into());
            assert!(matches!(
                f.act(&v, Action::Confirm(extra)).await,
                Err(AppError::Conflict(_))
            ));
            f.assert_initial();
            let done = f.act(&v, Action::Confirm(accepted.clone())).await.unwrap();
            assert_eq!(done.changed_files, [ROOT_NEW]);
            assert_eq!(fs::read(f.mods.join(ROOT_NEW)).unwrap(), bytes);
            assert_eq!(fs::read(f.mods.join(LIB)).unwrap(), f.lib);
            assert_eq!(
                f.history(&done, "succeeded").await["accepted"],
                json!(accepted)
            );
        })
        .await;
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn interrupted_linked_upgrade_reconciles_partial_bytes_without_replay() {
    let f = Fixture::new(ROOT).await;
    let bytes = jar("rootmod", "2.0.0", json!({"support":">=2.0.0"}));
    let lib2 = jar("support", "2.0.0", json!({}));
    CATALOG
        .scope(catalog(&bytes, &lib2), async {
            let v = f.create().await;
            let planned = f
                .act(&v, Action::Plan(vec![choice(LIB, "Lib", "LibV2")]))
                .await
                .unwrap();
            // Model a worker death after the first physical exchange, before its
            // progress callback persisted changed_files. Build from the real review
            // journal rather than constructing an ad hoc view with missing pins.
            let root = File::open(f.mods.parent().unwrap()).unwrap();
            let mut r = storage::load(&root, INSTANCE).unwrap().unwrap();
            audit::transition(
                &f.app,
                &root,
                &mut r,
                "executing",
                "fixture worker entered publish",
            )
            .await
            .unwrap();
            fs::remove_file(f.mods.join(ROOT)).unwrap();
            fs::write(f.mods.join(ROOT_NEW), &bytes).unwrap();
            let interrupted = read_view(&f.app, ACTOR, INSTANCE, Some(&planned.id))
                .await
                .ok()
                .flatten()
                .unwrap();
            assert_eq!(interrupted.phase, "recovery_required");
            let recovered = f.act(&interrupted, Action::Recover).await.unwrap();
            assert_eq!(recovered.phase, "failed");
            assert_eq!(recovered.changed_files, [ROOT_NEW]);
            assert_eq!(fs::read(f.mods.join(ROOT_NEW)).unwrap(), bytes);
            assert_eq!(fs::read(f.mods.join(LIB)).unwrap(), f.lib);
            assert_eq!(
                f.history(&recovered, "failed").await["changed_files"],
                json!([ROOT_NEW])
            );
        })
        .await;
    f.app.shutdown().await.unwrap();
}
