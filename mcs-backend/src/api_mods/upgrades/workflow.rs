use super::*;
use crate::mod_operations::{self, Kind};
use std::collections::BTreeSet;

fn items(r: &Record) -> Result<Vec<publish::Item>, AppError> {
    if r.view.edits.len() != r.artifacts.len() || r.view.edits.is_empty() {
        return Err(conflict("升级文件记录不完整"));
    }
    r.view
        .edits
        .iter()
        .zip(&r.artifacts)
        .map(|(e, artifact)| {
            validate(&Choice {
                file: e.file.clone(),
                target: e.target.clone(),
            })?;
            if !artifact.starts_with("candidate-")
                || artifact.len() > 96
                || !artifact
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
                || artifact.contains("..")
                || !r.inventory.contains_key(&e.file)
            {
                return Err(conflict("升级文件记录无效"));
            }
            let destination = if !e.destination.is_empty() {
                &e.destination
            } else if matches!(r.view.phase.as_str(), "executing" | "recovery_required") {
                // Legacy workers always exchanged bytes at the source path.
                &e.file
            } else {
                return Err(conflict("旧升级计划没有目标文件名，请重新分析或取消"));
            };
            Ok((
                e.file.clone(),
                artifact.clone(),
                e.sha512.clone(),
                destination.clone(),
            ))
        })
        .collect()
}
fn bind_project(
    old: &crate::mod_scanner::CachedFile,
    new: &ModMetadata,
    target: &Target,
) -> Result<(), AppError> {
    let provider = if target.provider == "mr" {
        "modrinth"
    } else {
        "curseforge"
    };
    let verified: BTreeSet<_> = old
        .enrichment
        .file_metadata
        .iter()
        .filter(|m| {
            m.provider.as_str() == provider
                && crate::mod_platform::verified_file_facts(
                    m,
                    &old.hashes.sha1,
                    &old.hashes.sha512,
                    old.size,
                )
                .is_some()
        })
        .map(|m| m.project_id.as_str())
        .collect();
    if verified.len() == 1 && verified.contains(target.project_id.as_str()) {
        return Ok(());
    }
    let same_id = old
        .metadata
        .mod_id
        .as_ref()
        .is_some_and(|id| !id.is_empty() && new.mod_id.as_ref() == Some(id));
    if verified.is_empty() && target.manual_project && same_id {
        return Ok(());
    }
    Err(conflict(
        "项目未与原文件匹配；手动关联需要明确确认且两个文件的主模组 ID 必须相同",
    ))
}
fn clonefd(f: &File) -> Result<File, AppError> {
    f.try_clone().map_err(|_| AppError::Unavailable)
}
async fn inventory(root: &File) -> Result<BTreeMap<String, String>, AppError> {
    let fd = clonefd(root)?;
    tokio::task::spawn_blocking(move || publish::inventory(&fd))
        .await
        .map_err(|_| AppError::Unavailable)?
        .map_err(conflict)
}
fn environment(i: &StoredInstance, root: &File) -> Result<serde_json::Value, AppError> {
    use std::os::unix::fs::MetadataExt;
    let stat = root.metadata().map_err(|_| AppError::Unavailable)?;
    let value =
        super::super::additions::community::environment_fingerprint(i, root).map_err(conflict)?;
    Ok(json!([stat.dev(), stat.ino(), value]))
}
fn package_pending(root: &File) -> Result<(), AppError> {
    if super::super::additions::storage::pending_commit_with_root(root).map_err(conflict)? {
        return Err(conflict("请先处理未完成的模组安装"));
    }
    Ok(())
}
fn can_accept(want: &[String], got: &[String]) -> bool {
    want.len() == got.len()
        && got.iter().collect::<BTreeSet<_>>() == want.iter().collect::<BTreeSet<_>>()
}
async fn diagnose(app: &Arc<Application>, r: &mut Record) {
    if terminal(&r.view.phase) && !r.view.changed_files.is_empty() {
        match app
            .request_mod_operation(&r.view.instance_id, Kind::Diagnose, "mod_upgrade")
            .await
        {
            Ok(task) => {
                let _=app.record_mod_event(&r.view.instance_id,"mod_upgrade","已提交升级后依赖复查",Some(r.view.id.clone()),json!({"unified_operation_id":r.view.unified_operation_id,"diagnosis_task_id":task.id})).await;
            }
            Err(_) => {
                r.view.message = Some("文件已变更，请手动同步并复查依赖".into());
            }
        }
    }
}
pub(super) async fn create(
    app: &Arc<Application>,
    id: &str,
    actor: &str,
    b: Create,
) -> Result<View, AppError> {
    validate(&b.choice)?;
    if b.sha512.len() != 128 || !b.sha512.bytes().all(|v| v.is_ascii_hexdigit()) {
        return Err(AppError::Invalid("原文件指纹无效".into()));
    }
    let guard = app.try_mod_upgrade(id)?;
    let _lease = app.mutation_lease(id)?;
    let root = app.pin_mod_write_instance(id).await?;
    package_pending(&root)?;
    if let Some(previous) = storage::load(&root, id)? {
        if !terminal(&previous.view.phase) {
            return Err(conflict("已有未完成的升级"));
        }
        storage::cleanup(&root, &previous.view.id)?;
    }
    let current = inventory(&root).await?;
    if current.get(&b.choice.file) != Some(&b.sha512) {
        return Err(conflict("原文件已变化，请刷新后重试"));
    }
    let op = mod_operations::operation_id("modupgrade");
    let mut r = Record {
        view: View {
            id: op.clone(),
            instance_id: id.into(),
            unified_operation_id: String::new(),
            file: b.choice.file.clone(),
            sha512: b.sha512,
            target: b.choice.target.clone(),
            revision: 0,
            phase: "preparing".into(),
            analysis: None,
            edits: vec![],
            changed_files: vec![],
            accepted: vec![],
            message: None,
        },
        actor: actor.into(),
        started: crate::application::now(),
        inventory: current,
        artifacts: vec![],
        environment: serde_json::Value::Null,
    };
    r.view.unified_operation_id = audit::operation(&r).id;
    let instance = app
        .mod_files_write(id, &root, |i| async { Ok::<_, AppError>(i) })
        .await?;
    r.environment = environment(&instance, &root)?;
    app.begin_scan_log(
        id,
        &op,
        &format!(
            "模组升级：{} → {} / {}",
            b.choice.file, b.choice.target.provider, b.choice.target.version_id
        ),
    )
    .await?;
    audit::transition(
        app,
        &root,
        &mut r,
        "preparing",
        "已创建模组升级，正在校验候选文件",
    )
    .await?;
    // Create the private spool only after the journal owns it; a rejected log
    // or initial marker cannot strand an unreferenced directory.
    let preparation = async {
        let spool = storage::spool(&root, &op, true)?;
        prepare(app, &root, &instance, &spool, &mut r, vec![b.choice]).await
    }
    .await;
    if let Err(e) = preparation {
        r.view.message = Some(e.to_string());
        audit::transition(app, &root, &mut r, "failed", "升级准备失败，未修改模组文件").await?;
    } else if !r
        .view
        .analysis
        .as_ref()
        .ok_or(AppError::Unavailable)?
        .requires_review
    {
        execute(app, &root, &mut r).await?;
    }
    if terminal(&r.view.phase) {
        let _ = storage::cleanup(&root, &op);
    }
    drop(guard);
    diagnose(app, &mut r).await;
    Ok(r.view)
}

async fn prepare(
    app: &Arc<Application>,
    root: &File,
    instance: &StoredInstance,
    spool: &storage::Spool,
    r: &mut Record,
    choices: Vec<Choice>,
) -> Result<(), AppError> {
    if choices.len() > 8 {
        return Err(AppError::Invalid("每个升级计划最多包含八个文件".into()));
    }
    let mut seen = BTreeSet::new();
    for c in &choices {
        validate(c)?;
        if !seen.insert(&c.file) || !r.inventory.contains_key(&c.file) {
            return Err(conflict("升级文件重复或不存在"));
        }
    }
    if inventory(root).await? != r.inventory || environment(instance, root)? != r.environment {
        return Err(conflict("实例环境或文件清单已变化，请取消并重新分析"));
    }
    let ctx = context_from_instance(instance.clone());
    let snapshot = super::super::additions::community::verified_snapshot;
    let (_, facts, physical) = match snapshot(app, &r.view.instance_id, root).await {
        Ok(s) => s,
        Err(_) if r.view.phase == "preparing" => {
            let ops = app.mod_operations();
            ops.bind_external_parent(&r.view.id, Some(&r.view.unified_operation_id));
            let scan = app
                .mod_task_admission(&r.view.instance_id, root, |_| async {
                    ops.tasks
                        .prepare_scan(&r.view.instance_id, &r.view.id, true)
                        .map_err(conflict)
                })
                .await;
            let waited = match scan {
                Ok(scan) => scan.wait().await.map_err(conflict),
                Err(e) => Err(e),
            };
            ops.bind_external_parent(&r.view.id, None);
            waited?;
            snapshot(app, &r.view.instance_id, root)
                .await
                .map_err(conflict)?
        }
        Err(e) => return Err(conflict(e)),
    };
    if physical.into_iter().collect::<BTreeMap<_, _>>() != r.inventory {
        return Err(conflict("实例文件在准备期间已变化"));
    }
    // An isolated temporary directory makes failed replans discard only their new
    // downloads. Existing review artifacts stay valid until the replacement journal is durable.
    let pending = tempfile::Builder::new()
        .prefix("prepare-")
        .tempdir_in(&spool.path)
        .map_err(|_| AppError::Unavailable)?;
    let mut edits = vec![];
    let mut names = vec![];
    let mut views = vec![];
    let mut total_bytes = 0u64;
    for (index, c) in choices.into_iter().enumerate() {
        let name = format!("candidate-{}-{}.jar", r.view.revision, index);
        let path = pending.path().join(&name);
        let (filename, metadata, dependencies) =
            acquisition::acquire(app, instance, &c.target, &path)
                .await
                .map_err(conflict)?;
        total_bytes = total_bytes.saturating_add(
            std::fs::symlink_metadata(&path)
                .map_err(|_| AppError::Unavailable)?
                .len(),
        );
        if total_bytes > super::super::additions::MAX_PLAN_TOTAL_BYTES {
            return Err(conflict("升级计划文件合计超过 512 MiB"));
        }
        let sha512 = tokio::task::spawn_blocking(move || storage::digest(&path))
            .await
            .map_err(|_| AppError::Unavailable)??;
        let (old_base, _) = split_state(&c.file).ok_or_else(|| conflict("来源文件名无效"))?;
        let destination = format!("{}{}", filename, &c.file[old_base.len()..]);
        if c.file == destination && r.inventory.get(&c.file) == Some(&sha512) {
            return Err(conflict(format!("{} 已是此版本", c.file)));
        }
        let old = facts
            .iter()
            .find(|f| f.file == c.file)
            .ok_or_else(|| conflict("找不到原文件的完整诊断"))?;
        bind_project(old, &metadata, &c.target)?;
        edits.push(analysis::Edit {
            source: Some(c.file.clone()),
            file: destination.clone(),
            sha512: sha512.clone(),
            enabled: old.enabled,
            releases: vec![analysis::Release::candidate(
                &c.target.provider,
                &c.target.project_id,
                &c.target.version_id,
                dependencies,
            )
            .map_err(conflict)?],
            metadata,
        });
        views.push(EditView {
            destination,
            file: c.file.clone(),
            target: c.target,
            sha512,
        });
        names.push(name);
        app.append_scan_log(
            &r.view.instance_id,
            &r.view.id,
            &[format!("已暂存并校验：{}", c.file)],
        )
        .await?;
    }
    let planned: Vec<publish::Item> = views
        .iter()
        .zip(&names)
        .map(|(edit, spool)| {
            (
                edit.file.clone(),
                spool.clone(),
                edit.sha512.clone(),
                edit.destination.clone(),
            )
        })
        .collect();
    publish::validate(&r.inventory, &planned).map_err(conflict)?;
    let analysis = analysis::analyze(&facts, &edits, &runtime(&ctx)).map_err(conflict)?;
    for name in &names {
        std::fs::rename(pending.path().join(name), spool.path.join(name))
            .map_err(|_| AppError::Unavailable)?;
    }
    std::fs::File::open(&spool.path)
        .and_then(|d| d.sync_all())
        .map_err(|_| AppError::Unavailable)?;
    let old_names = std::mem::replace(&mut r.artifacts, names);
    r.view.target = views.first().ok_or(AppError::Unavailable)?.target.clone();
    r.view.edits = views;
    r.view
        .accepted
        .retain(|id| analysis.required_acceptances.contains(id));
    r.view.analysis = Some(analysis);
    r.view.message = None;
    audit::transition(app, root, r, "review", "已更新升级计划和依赖影响").await?;
    for old in old_names {
        if old.starts_with("candidate-") && !old.contains(['/', '\\']) {
            let _ = std::fs::remove_file(spool.path.join(old));
        }
    }
    Ok(())
}

async fn execute(app: &Arc<Application>, root: &File, r: &mut Record) -> Result<(), AppError> {
    audit::verify_review(app, r).await?;
    let id = r.view.instance_id.clone();
    let spool = storage::spool(root, &r.view.id, false)?;
    app.mod_files_write(&id, root, |instance| async move {
        package_pending(root)?;
        if r.environment != environment(&instance, root)? || inventory(root).await? != r.inventory {
            return Err(conflict("实例环境或文件清单已变化，请取消并重新分析"));
        }
        let list = items(r)?;
        publish::validate(&r.inventory, &list).map_err(conflict)?;
        for (_, name, sha, _) in &list {
            let path = spool.path.join(name);
            if tokio::task::spawn_blocking(move || storage::digest(&path))
                .await
                .map_err(|_| AppError::Unavailable)??
                != *sha
            {
                return Err(conflict("候选文件校验失败"));
            }
        }
        audit::transition(app, root, r, "executing", "已确认计划与风险，开始替换文件").await?;
        let fd = clonefd(root)?;
        let initial = r.inventory.clone();
        let mut journal = r.clone();
        let result = tokio::task::spawn_blocking(move || {
            publish::apply(&fd, &spool.path, &initial, &list, |published_path| {
                journal.view.changed_files.push(published_path.into());
                storage::save(&fd, &journal).map_err(|e| e.to_string())
            })
        })
        .await
        .map_err(|_| AppError::Unavailable)?;
        *r = storage::load(root, &r.view.instance_id)?.ok_or(AppError::Unavailable)?;
        for file in &r.view.changed_files {
            app.append_scan_log(
                &r.view.instance_id,
                &r.view.id,
                &[format!("已替换：{file}")],
            )
            .await?;
        }
        if let Err(e) = result {
            r.view.message = Some(e);
            audit::transition(
                app,
                root,
                r,
                "recovery_required",
                "写入未完成，需核对实际文件",
            )
            .await?;
        } else {
            audit::transition(
                app,
                root,
                r,
                "completed",
                "升级文件已替换，依赖复查单独进行",
            )
            .await?;
        }
        Ok(())
    })
    .await
}
pub(super) async fn action(
    app: &Arc<Application>,
    id: &str,
    op: &str,
    actor: &str,
    revision: u64,
    act: Action,
) -> Result<View, AppError> {
    let guard = app.try_mod_upgrade(id)?;
    let _lease = app.mutation_lease(id)?;
    let root = app.pin_mod_write_instance(id).await?;
    let mut r = storage::load(&root, id)?.ok_or(AppError::NotFound)?;
    authorize(&r, actor, op, Some(revision))?;
    match act {
        Action::Confirm(acks) if r.view.phase == "review" => {
            let report = r.view.analysis.as_ref().ok_or(AppError::Unavailable)?;
            if !can_accept(&report.required_acceptances, &acks) {
                return Err(conflict("请逐项确认当前计划中的风险"));
            }
            r.view.accepted = acks;
            execute(app, &root, &mut r).await?;
        }
        Action::Decide(acks) if r.view.phase == "review" => {
            audit::verify_review(app, &r).await?;
            let needed = &r
                .view
                .analysis
                .as_ref()
                .ok_or(AppError::Unavailable)?
                .required_acceptances;
            if acks.iter().any(|id| !needed.contains(id))
                || acks.iter().collect::<BTreeSet<_>>().len() != acks.len()
            {
                return Err(conflict("风险项不属于当前计划"));
            }
            r.view.accepted = acks;
            audit::transition(app, &root, &mut r, "review", "已调整本次计划的风险确认").await?;
        }
        Action::Plan(mut edits) if r.view.phase == "review" => {
            audit::verify_review(app, &r).await?;
            let root_choice = edits
                .iter()
                .position(|c| c.file == r.view.file)
                .map(|i| edits.remove(i))
                .unwrap_or_else(|| Choice {
                    file: r.view.file.clone(),
                    target: r.view.target.clone(),
                });
            edits.insert(0, root_choice);
            let instance = app.get(id).await?;
            let spool = storage::spool(&root, op, false)?;
            prepare(app, &root, &instance, &spool, &mut r, edits).await?;
        }
        Action::Cancel if matches!(r.view.phase.as_str(), "preparing" | "review") => {
            audit::transition(
                app,
                &root,
                &mut r,
                "cancelled",
                "已取消升级，未修改模组文件",
            )
            .await?
        }
        Action::Recover if r.view.phase == "preparing" => {
            audit::transition(app, &root, &mut r, "failed", "升级准备中断，未修改模组文件").await?;
        }
        Action::Recover if matches!(r.view.phase.as_str(), "executing" | "recovery_required") => {
            let list = items(&r)?;
            let destinations: Vec<_> = list.iter().map(|item| item.3.clone()).collect();
            let total = destinations.len();
            let fd = clonefd(&root)?;
            let baseline = r.inventory.clone();
            let changed =
                tokio::task::spawn_blocking(move || publish::reconcile(&fd, &baseline, &list))
                    .await
                    .map_err(|_| AppError::Unavailable)?
                    .map_err(conflict)?;
            r.view.changed_files = changed;
            // A crash can leave the new bytes at the old path. Record that
            // physical change, but do not count it as a completed rename.
            let published = r
                .view
                .changed_files
                .iter()
                .filter(|f| destinations.contains(*f))
                .count();
            let all = r.view.changed_files == destinations;
            r.view.message = Some(format!(
                "核对结果：{total} 个计划文件中已按目标文件名发布 {published} 个；实际变更 {} 个",
                r.view.changed_files.len()
            ));
            audit::transition(
                app,
                &root,
                &mut r,
                if all { "completed" } else { "failed" },
                "已核对实际文件，未自动重放或回滚",
            )
            .await?;
        }
        _ => return Err(conflict("升级阶段不允许此操作")),
    }
    if terminal(&r.view.phase) {
        let _ = storage::cleanup(&root, op);
    }
    drop(guard);
    if terminal(&r.view.phase) {
        diagnose(app, &mut r).await;
    }
    Ok(r.view)
}
