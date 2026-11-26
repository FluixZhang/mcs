//! An on-demand invalidation stream, not another mod executor. Share a sampler
//! between all sockets for the same subject/instance. Never read JAR contents,
//! build dependency graphs, reconcile processes or poll operation history.
use super::*;
use crate::{
    application::StoredInstance,
    instance::{manager::open_directory_nofollow, paths::*},
    mod_operations::{storage::Directory, Kind},
};
use axum::{
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    Extension,
};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    os::unix::fs::MetadataExt,
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex, Weak,
    },
    time::{Duration, Instant},
};

pub(crate) fn mutation(kind: &str) -> bool {
    matches!(
        kind,
        "mod_enable"
            | "mod_disable"
            | "mod_delete"
            | "mod_disable_clients"
            | "mod_impact_disable"
            | "mod_impact_delete"
            | "mod_metadata_clear"
    )
}

type Key = (String, String); // instance, authenticated subject
#[derive(Default)]
pub(crate) struct Hub(Mutex<HashMap<Key, Weak<View>>>);
#[derive(Default)]
struct View {
    inventory: AtomicU64,
    cache: tokio::sync::Mutex<Option<Cached>>,
}
impl Hub {
    fn view(&self, key: Key) -> Arc<View> {
        let mut map = self.0.lock().unwrap();
        if let Some(view) = map.get(&key).and_then(Weak::upgrade) {
            return view;
        }
        map.retain(|_, v| v.strong_count() != 0);
        let view = Arc::new(View::default());
        map.insert(key, Arc::downgrade(&view));
        view
    }
    pub(crate) fn inventory(&self, id: &str) {
        self.0.lock().unwrap().retain(|(instance, _), v| {
            let Some(view) = v.upgrade() else {
                return false;
            };
            if instance == id {
                view.inventory.fetch_add(1, Ordering::Release);
            }
            true
        });
    }
}

type Signatures = [u64; 6];
#[derive(Default)]
struct Revisions([u64; 6]);
impl Revisions {
    fn update(&mut self, previous: &Signatures, next: &Signatures) {
        for (i, v) in next.iter().enumerate() {
            if previous[i] != *v {
                self.0[i] += 1;
            }
        }
    }
    fn frame(&self) -> String {
        let [sync, tasks, batch, mutations, upgrade, inventory] = self.0;
        json!({"type":"mods_status","revisions":{ "sync":sync,"tasks":tasks,"batch":batch,"mutations":mutations,"upgrade":upgrade,"inventory":inventory}}).to_string()
    }
}
#[derive(Clone)]
struct Durable {
    db_revision: u64,
    instance: Arc<StoredInstance>,
    context: u64,
    mutations: u64,
}
struct Cached {
    durable: Durable,
    at: Instant,
    signatures: Signatures,
    revisions: Revisions,
    frame: Arc<String>,
}
fn hash(value: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}
fn json_hash(v: impl Serialize) -> u64 {
    let mut v = serde_json::to_value(v).expect("serializable status");
    v.sort_all_objects();
    hash(v.to_string())
}
// All intermediate paths are pinned directory descriptors; inspect the fixed
// final component with lstat (including an unexpected link, never its target).
fn stamp(path: &FsPath) -> u64 {
    std::fs::symlink_metadata(path)
        .map(|m| hash((m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec())))
        .unwrap_or(0)
}
fn file_stamp(dir: Option<&Directory>, name: &str) -> u64 {
    dir.map_or(0, |d| stamp(&d.path().join(name)))
}
fn sample(
    app: &Arc<Application>,
    durable: &Durable,
    actor: &str,
    view: &View,
    settings: u64,
    previous_batch: u64,
) -> Signatures {
    let instance = &durable.instance;
    let mutations = durable.mutations;
    let m = &instance.metadata;
    let ops = app.mod_operations();
    let root = open_directory_nofollow(&m.instance_dir).ok();
    let directory = |name| {
        root.as_ref()
            .and_then(|r| Directory::instance_with_root(r, name, false).ok().flatten())
    };
    let operation = |category| {
        root.as_ref()
            .and_then(|r| Directory::operation_with_root(r, category, false).ok().flatten())
    };
    let sync_dir = operation(operation_dir::SYNC);
    let diagnose_dir = operation(operation_dir::DIAGNOSE);
    let native = [Kind::Sync, Kind::Diagnose].map(|kind| ops.tasks.current(&m.id, kind));
    let sync = hash((
        json_hash(&native),
        file_stamp(sync_dir.as_ref(), OPERATION_LATEST),
        file_stamp(diagnose_dir.as_ref(), OPERATION_LATEST),
    ));
    let instance_state = durable.context;
    // All durable additions records (including plan-token selection, receipts,
    // journal and individual task detail) publish by rename in this directory.
    // One directory ctime replaces N JSON reads; it is only a coarse signal.
    let additions = root
        .as_ref()
        .and_then(|r| open_additions(r, false).ok().flatten());
    let additions_stamp = additions
        .as_ref()
        .and_then(|d| d.metadata().ok())
        .map(|m| (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()));
    let (active, leases) = ops.additions.status_inputs(&m.id, actor);
    let staging = additions.as_ref().and_then(|d| {
        open_or_create_child_dir(d, ADDITIONS_STAGING, false)
            .ok()
            .flatten()
    });
    use std::os::fd::AsRawFd;
    let lease_stats = leases
        .iter()
        .map(|(task, _)| {
            staging.as_ref().map(|dir| {
                stamp(&PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())).join(task))
            })
        })
        .collect::<Vec<_>>();
    let tasks = hash((additions_stamp, active, leases, lease_stats));
    let batch = ops
        .additions
        .batch_status_stamp(instance, actor)
        .map(|(rows, stage_ids)| {
            let stage_stats = stage_ids
                .into_iter()
                .map(|id| {
                    staging.as_ref().map(|dir| {
                        stamp(&PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())).join(id))
                    })
                })
                .collect::<Vec<_>>();
            hash((
                json_hash(rows),
                stage_stats,
                tasks,
                instance_state,
                ops.additions.busy(&m.id),
            ))
        })
        .unwrap_or(previous_batch);
    let upgrade_dir = operation(operation_dir::UPGRADE);
    let upgrade_file = file_stamp(upgrade_dir.as_ref(), OPERATION_LATEST);
    let upgrade = hash((
        upgrade_file,
        upgrade_file != 0
            && (app.mod_guard_active(&m.id) || ops.tasks.busy(&m.id) || ops.additions.busy(&m.id)),
    ));
    let cache = directory(MOD_METADATA);
    let inventory = hash((
        view.inventory.load(Ordering::Acquire),
        instance_state,
        settings,
        root.as_ref().map(|r| {
            stamp(&PathBuf::from(format!(
                "/proc/self/fd/{}/mods",
                r.as_raw_fd()
            )))
        }),
        file_stamp(cache.as_ref(), "revision.json"),
        file_stamp(diagnose_dir.as_ref(), DIAGNOSTIC_REPORT),
        native
            .each_ref()
            .map(|v| v.as_ref().map(|v| (&v.id, v.active()))),
    ));
    [sync, tasks, batch, mutations, upgrade, inventory]
}
async fn frame(
    app: &Arc<Application>,
    view: &Arc<View>,
    id: &str,
    actor: &str,
) -> Result<Arc<String>, AppError> {
    let mut cache = view.cache.lock().await;
    if let Some(row) = cache
        .as_ref()
        .filter(|r| r.at.elapsed() < Duration::from_millis(900))
    {
        return Ok(row.frame.clone());
    }
    let db_revision = app.workspace_revision();
    let durable = if let Some(c) = cache
        .as_ref()
        .filter(|c| c.durable.db_revision == db_revision)
    {
        c.durable.clone()
    } else {
        let (mut instance, mutations) = app.mod_status_instance(id, actor).await?;
        // The modpack manifest can contain thousands of hashes. Keep no copy
        // in the view cache, and never re-read it on idle in-memory probes.
        instance.metadata.modpack_info = None;
        let m = &instance.metadata;
        let context = json_hash((
            &m.created_at,
            &m.mc_version,
            m.loader,
            &m.loader_version,
            m.state,
            m.pid,
            &m.launch_spec,
            instance.recovery_required,
            &instance.last_error,
        ));
        Durable {
            instance: Arc::new(instance),
            db_revision,
            context,
            mutations,
        }
    };
    let settings =
        crate::relation_settings::RelationSettings::from_store(app.config_store().as_ref()).await;
    let settings = hash((
        settings.max_bytes,
        settings.max_work,
        settings.max_edges,
        settings.per_direction,
        settings.max_label_keys,
        settings.max_graph_nodes,
    ));
    let actor = actor.to_owned();
    let app = app.clone();
    let v = view.clone();
    let d = durable.clone();
    let previous_batch = cache.as_ref().map_or(0, |c| c.signatures[2]);
    let signatures =
        tokio::task::spawn_blocking(move || sample(&app, &d, &actor, &v, settings, previous_batch))
            .await
            .map_err(|_| AppError::Unavailable)?;
    if let Some(row) = cache.as_mut() {
        row.durable = durable;
        row.at = Instant::now();
        if signatures != row.signatures {
            row.revisions.update(&row.signatures, &signatures);
            row.signatures = signatures;
            row.frame = Arc::new(row.revisions.frame());
        }
        return Ok(row.frame.clone());
    }
    let revisions = Revisions::default();
    let frame = Arc::new(revisions.frame());
    *cache = Some(Cached {
        durable,
        at: Instant::now(),
        signatures,
        revisions,
        frame: frame.clone(),
    });
    Ok(frame)
}

pub(super) async fn stream(
    State(state): State<Arc<ModsState>>,
    Path(id): Path<String>,
    Extension(actor): Extension<auth::Actor>,
    Extension(session): Extension<auth::SocketSession>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let app = state.app.clone();
    let view = app.mod_status.view((id.clone(), actor.sub.clone()));
    frame(&app, &view, &id, &actor.sub).await?;
    Ok(ws
        .max_message_size(4096)
        .max_frame_size(4096)
        .on_upgrade(move |socket| serve(socket, app, view, id, actor.sub, session)))
}
async fn serve(
    mut socket: WebSocket,
    app: Arc<Application>,
    view: Arc<View>,
    id: String,
    actor: String,
    session: auth::SocketSession,
) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last = None;
    let mut heartbeat = Instant::now();
    let mut awaiting = false;
    loop {
        tokio::select! {
            _=tick.tick()=>{},
            incoming=socket.recv()=>match incoming {Some(Ok(Message::Pong(_)))=>{awaiting=false;continue},Some(Ok(Message::Ping(_)))=>continue,_=>break}
        }
        if app.is_closing() {
            break;
        }
        let Ok(data) = frame(&app, &view, &id, &actor).await else {
            break;
        };
        let ping = heartbeat.elapsed() >= Duration::from_secs(20);
        let changed = !last.as_ref().is_some_and(|old| Arc::ptr_eq(old, &data));
        if !changed && !ping {
            continue;
        }
        if !session.valid_for(&actor).await {
            let _ = send(
                &mut socket,
                Message::Close(Some(axum::extract::ws::CloseFrame {
                    code: axum::extract::ws::close_code::POLICY,
                    reason: "session unavailable".into(),
                })),
            )
            .await;
            break;
        }
        if ping {
            if awaiting || !send(&mut socket, Message::Ping(vec![])).await {
                break;
            }
            heartbeat = Instant::now();
            awaiting = true;
        }
        if changed {
            if !send(&mut socket, Message::Text((*data).clone())).await {
                break;
            }
            last = Some(data);
        }
    }
}
async fn send(socket: &mut WebSocket, msg: Message) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_secs(5), socket.send(msg)).await,
        Ok(Ok(()))
    )
}

#[cfg(test)]
#[path = "status_stream_tests.rs"]
mod tests;
