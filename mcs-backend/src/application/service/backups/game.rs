use super::*;
impl Application {
    async fn game_command(&self, id: &str, cmd: &str) -> Result<(), AppError> {
        tokio::time::timeout(
            Duration::from_secs(5),
            self.manager.dispatch_command(id, cmd, true),
        )
        .await
        .map_err(|_| AppError::Unavailable)??;
        Ok(())
    }
    pub(super) async fn archive_work(
        &self,
        op: &mut Operation,
        action: &Action,
        dir: &Path,
        live: bool,
        settings: BackupSettings,
    ) -> Result<Value, AppError> {
        self.writable()?;
        if !live {
            self.archive_step(
                op,
                "archiving",
                if action.creating() {
                    "正在压缩世界存档"
                } else {
                    "校验归档并暂存世界数据"
                },
                0,
                1,
            )
            .await?;
            let result = self
                .run_archive_with_progress(op, dir, action, settings)
                .await?;
            op.context["committed"] = result.clone();
            if let Some(warning) = result["warning"].as_str() {
                return Err(AppError::Conflict(warning.into()));
            }
            self.archive_step(op, "committed", "存档已写入", 1, 1)
                .await?;
            return Ok(result);
        }
        let id = op.instance_id.clone();
        self.archive_step(op, "countdown", "游戏内公告：3 秒后开始备份", 0, 5)
            .await?;
        self.game_command(&id, "say 将在 3 秒后备份世界存档")
            .await?;
        tokio::time::sleep(Duration::from_secs(3)).await;
        self.writable()?;
        let log = self
            .manager
            .active_run_log_id(&id)
            .await
            .ok_or(AppError::Unavailable)?;
        self.archive_step(op, "saving", "暂停自动保存，等待 save-all flush 完成", 1, 5)
            .await?;
        // From the first attempted save-off, restore saving even on timeout,
        // shutdown, archive error, logging error, or blocking-task panic.
        let result = async {
            self.acknowledged_command(
                &id,
                dir,
                &log,
                "save-off",
                &["Automatic saving is now disabled"],
            )
            .await?;
            self.acknowledged_command(&id, dir, &log, "save-all flush", &["Saved the game"])
                .await?;
            self.archive_step(op, "archiving", "保存已确认，正在压缩世界存档", 2, 5)
                .await?;
            self.writable()?;
            self.run_archive_with_progress(op, dir, action, settings)
                .await
        }
        .await;
        if let Ok(summary) = &result {
            op.context["committed"] = summary.clone();
        }
        // Dispatch save-on even if the log is no longer available.
        if self
            .acknowledged_command(
                &id,
                dir,
                &log,
                "save-on",
                &[
                    "Automatic saving is now enabled",
                    "Saving is already turned on",
                ],
            )
            .await
            .is_err()
        {
            // Cursor setup (or the process log) may fail independently of stdin.
            let _ = self.game_command(&id, "save-on").await;
            return Err(AppError::Conflict(
                "无法确认自动保存已恢复，请立即检查实例并执行 save-on".into(),
            ));
        }
        self.append_scan_log(
            &id,
            &op.source_id,
            &["已确认 save-on，自动保存已恢复".into()],
        )
        .await?;
        let summary = result?;
        if let Some(warning) = summary["warning"].as_str() {
            return Err(AppError::Conflict(warning.into()));
        }
        self.archive_step(op, "notifying", "正在发送备份完成公告", 4, 5)
            .await?;
        self.game_command(&id, &format!("say {}", backup_notice(&summary)))
        .await?;
        self.archive_step(op, "notified", "已发送备份完成公告", 5, 5)
            .await?;
        Ok(summary)
    }
    /// A many-GiB archive can take much longer than the other phases. Report
    /// elapsed time without inventing byte percentages. A failed progress-log
    /// write MUST NOT detach the blocking archive job or release its leases.
    async fn run_archive_with_progress(
        &self,
        op: &mut Operation,
        dir: &Path,
        action: &Action,
        settings: BackupSettings,
    ) -> Result<Value, AppError> {
        let started = tokio::time::Instant::now();
        let job = perform_archive(dir, action, settings);
        tokio::pin!(job);
        let mut ticks =
            tokio::time::interval_at(started + Duration::from_secs(5), Duration::from_secs(5));
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_log = 0;
        loop {
            tokio::select! {
                biased;
                result = &mut job => return result,
                _ = ticks.tick() => {
                    let elapsed = started.elapsed().as_secs();
                    op.progress = Some(Progress {completed:elapsed,total:None,unit:"秒".into()});
                    op.updated_at = now();
                    if let Err(e) = self.persist_operation(op.clone()).await { tracing::warn!(%e,"Archive progress update failed"); }
                    if elapsed.saturating_sub(last_log) >= 30 {
                        last_log = elapsed;
                        let line = format!("{}中，已用时 {} 秒", if action.creating(){"压缩"}else{"回滚"}, elapsed);
                        if let Err(e) = self.append_scan_log(&op.instance_id,&op.source_id,&[line]).await { tracing::warn!(%e,"Archive progress log failed"); }
                    }
                }
            }
        }
    }
    async fn acknowledged_command(
        &self,
        id: &str,
        dir: &Path,
        log: &str,
        cmd: &str,
        answers: &[&str],
    ) -> Result<(), AppError> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let file = crate::api_logs::open_run_log(dir, log)
            .map_err(|_| AppError::Unavailable)?
            .ok_or(AppError::Unavailable)?;
        use std::os::unix::fs::MetadataExt;
        let identity = |f: &File| -> Result<(u64, u64), AppError> {
            let m = f.metadata().map_err(|_| AppError::Unavailable)?;
            Ok((m.dev(), m.ino()))
        };
        let mut current = identity(&file)?;
        let mut file = tokio::fs::File::from_std(file);
        file.seek(std::io::SeekFrom::End(0))
            .await
            .map_err(|_| AppError::Unavailable)?;
        self.game_command(id, cmd).await?;
        let mut pending = Vec::new();
        let mut buf = [0u8; 8192];
        let end = tokio::time::Instant::now() + Duration::from_secs(90);
        loop {
            self.writable()?;
            if self.manager.active_run_log_id(id).await.as_deref() != Some(log) {
                return Err(AppError::Conflict("原游戏进程已退出".into()));
            }
            if tokio::time::Instant::now() >= end {
                return Err(AppError::Conflict(format!("未能确认游戏命令 {cmd} 已完成")));
            }
            let n = file
                .read(&mut buf)
                .await
                .map_err(|_| AppError::Unavailable)?;
            if n == 0 {
                // The supervisor rotates at 4 MiB; a command reply may land in
                // the new file after the saved end cursor. Follow only this run.
                if let Some(next) =
                    crate::api_logs::open_run_log(dir, log).map_err(|_| AppError::Unavailable)?
                {
                    let next_identity = identity(&next)?;
                    if next_identity != current {
                        current = next_identity;
                        file = tokio::fs::File::from_std(next);
                        continue;
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            pending.extend_from_slice(&buf[..n]);
            while let Some(i) = pending.iter().position(|b| *b == b'\n') {
                if command_answer(&pending[..i], answers) {
                    return Ok(());
                }
                pending.drain(..=i);
            }
            if pending.len() > 65536 {
                return Err(AppError::Conflict("游戏日志行过长，无法确认保存".into()));
            }
        }
    }
}
pub(super) fn command_answer(bytes: &[u8], answers: &[&str]) -> bool {
    let line = String::from_utf8_lossy(bytes);
    // Vanilla and NeoForge use different logger prefixes; reject chat or
    // quoted command text rather than matching an arbitrary substring.
    let Some((prefix, suffix)) = line.split_once("[Server thread/INFO]") else {
        return false;
    };
    // Only timestamp decoration may precede the thread, not another logger/chat.
    let prefix = prefix.trim();
    if !prefix.is_empty()
        && !prefix
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .is_some_and(|stamp| !stamp.contains(['[', ']']))
    {
        return false;
    }
    let Some((logger, msg)) = suffix.split_once(": ") else {
        return false;
    };
    // Fabric 26.3 logs command feedback as system chat. Strip this envelope
    // once at the message boundary, never from inside player/chat text.
    let msg = msg.strip_prefix("System chat: ").unwrap_or(msg);
    (logger.is_empty()
        || (logger.starts_with(" [")
            && logger.ends_with(']')
            && !logger[2..logger.len() - 1].contains(['[', ']'])))
        && answers.contains(&msg.trim_end())
}
