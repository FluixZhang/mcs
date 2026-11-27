use super::bridge::bridge_failure;
use super::{is_console_stop, ModpackInstanceManager, CONSOLE_UNAVAILABLE};
use crate::instance::types::*;
use tracing::info;

impl ModpackInstanceManager {
    pub async fn send_say(&self, id: &str, message: &str) -> Result<(), InstanceError> {
        use tokio::io::AsyncWriteExt;
        let instances = self.instances.read().await;
        let inst = instances
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if inst.state != InstanceState::Running {
            return Err(InstanceError::LaunchFailed(CONSOLE_UNAVAILABLE.into()));
        }
        if !self
            .bridge_runtimes
            .read()
            .await
            .get(id)
            .is_some_and(|r| r.supports_server_chat())
        {
            return Err(InstanceError::ServerChatUnavailable);
        }
        let mut handles = self.stdin_handles.write().await;
        let stdin = handles
            .get_mut(id)
            .ok_or_else(|| InstanceError::LaunchFailed(CONSOLE_UNAVAILABLE.into()))?;
        stdin
            .write_all(format!("say {message}\n").as_bytes())
            .await?;
        stdin.flush().await?;
        Ok(())
    }

    /// 向正在运行的实例控制台发送指令。
    ///
    /// Routing rule: the child's **stdin** is always preferred. Writing the
    /// command line to stdin makes the dedicated server execute it itself and
    /// echo the feedback to its stdout, which the manager captures into the run
    /// log the console streams. The bridge's `command` IPC instead returns the
    /// captured output over the socket, and the console API has no channel to
    /// display it, so every command that produces output but no self-logged side
    /// effect (e.g. `list`, `help`, `time query daytime`) would silently vanish.
    /// The bridge path is therefore only a fallback for a bridge-only deployment
    /// that has no usable stdin handle. The bridge IPC command capability itself
    /// is left intact for other callers.
    ///
    /// The command is forwarded verbatim: the API layer already validates it and
    /// strips a single leading `/`, so this method never re-interprets it.
    pub async fn send_command(&self, id: &str, command: &str) -> Result<(), InstanceError> {
        if is_console_stop(command) {
            let _lease = self.lifecycle_lease(id)?;
            if self
                .get_instance(id)
                .await
                .ok_or_else(|| InstanceError::NotFound(id.into()))?
                .state
                != InstanceState::Running
            {
                return Err(InstanceError::LaunchFailed(CONSOLE_UNAVAILABLE.into()));
            }
            return self.stop_instance_owned(id).await;
        }
        let _lease = self.mutation_lease(id)?;
        self.dispatch_command(id, command, false).await
    }

    pub(crate) async fn dispatch_command(
        &self,
        id: &str,
        command: &str,
        require_stdin: bool,
    ) -> Result<(), InstanceError> {
        use tokio::io::AsyncWriteExt;
        let lock = self.instances.read().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if inst.state != InstanceState::Running {
            return Err(InstanceError::LaunchFailed(CONSOLE_UNAVAILABLE.into()));
        }
        // Prefer the child's stdin so the server executes the command and writes
        // the result to stdout (the run log the console tails).
        {
            let mut stdin_map = self.stdin_handles.write().await;
            if let Some(stdin) = stdin_map.get_mut(id) {
                let cmd_with_newline = if command.ends_with('\n') {
                    command.to_string()
                } else {
                    format!("{}\n", command)
                };

                let written = async {
                    stdin.write_all(cmd_with_newline.as_bytes()).await?;
                    stdin.flush().await
                }
                .await;
                if let Err(error) = written {
                    // A closed stdin pipe means the child has exited: the instance is
                    // no longer running. Report that state conflict honestly instead
                    // of masquerading as a generic server error, and do NOT fall back
                    // to the bridge (a present stdin handle means this is not a
                    // bridge-only deployment).
                    tracing::debug!(%error, instance = id, "Console stdin write failed; child is gone");
                    return Err(InstanceError::LaunchFailed(format!(
                        "{CONSOLE_UNAVAILABLE}: console stdin to '{id}' is closed"
                    )));
                }
                info!("Sent console command to instance '{}'.", id);
                return Ok(());
            }
        }
        if require_stdin {
            return Err(InstanceError::LaunchFailed(CONSOLE_UNAVAILABLE.into()));
        }
        // No usable stdin handle: only now fall back to the bridge. Its captured
        // output is not routed to the console stream, so this is a last resort for
        // a bridge-only deployment, never the default path.
        if let Some(runtime) = self.bridge_runtimes.read().await.get(id).cloned() {
            let result = runtime.command(command).await.map_err(bridge_failure)?;
            return if result.success {
                Ok(())
            } else {
                Err(InstanceError::LaunchFailed("Bridge command failed".into()))
            };
        }
        Err(InstanceError::LaunchFailed(format!(
            "{CONSOLE_UNAVAILABLE}: console stdin for '{id}' is unavailable"
        )))
    }
}
