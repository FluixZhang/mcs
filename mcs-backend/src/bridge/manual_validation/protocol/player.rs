//! Real offline-mode client probes. One frame dispatcher for all player stages:
//! e.g. an advancement event can precede the reply to its triggering command.
use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    process::Stdio,
    time::Duration,
};
use tokio::{
    process::{Child, Command},
    time::timeout,
};

#[cfg(not(test))]
fn helper_path() -> &'static std::path::Path {
    std::path::Path::new("/opt/mcs-validation-player/probe")
}
#[cfg(test)]
use tests::helper_path;
const NAME: &str = "McsProbe";
// Java UUID.nameUUIDFromBytes("OfflinePlayer:McsProbe".getBytes(UTF_8)).
const UUID: &str = "2693578b-ef14-3a13-9f63-e15e2dcd0ca2";
const ADV: &str = "minecraft:story/mine_stone";
const ONLINE: &str = "players.list";
const JOIN: &str = "event.player_join";
const CHAT: &str = "event.chat";
const ADVANCE: &str = "event.player_advancement";
const DEATH: &str = "event.player_death";
const LEAVE: &str = "event.player_leave";
const FEATURES: [(&str, &str); 6] = [
    (ONLINE, "players"),
    (JOIN, "event_player_join"),
    (CHAT, "event_chat"),
    (ADVANCE, "event_player_advancement"),
    (DEATH, "event_player_death"),
    (LEAVE, "event_player_leave"),
];

fn actor(v: &Value) -> bool {
    v["name"] == NAME && v["uuid"] == UUID
}

struct Session<'a> {
    wire: &'a mut Wire,
    report: &'a mut ValidationEvidence,
    advertised: BTreeSet<&'static str>,
    armed: BTreeSet<&'static str>,
    message: String,
    // May arrive before the command replies. Never publish without deathCount.
    death_frame: Option<Value>,
    // At most the first online sample and join, even on a noisy socket.
    before_ready: Option<BTreeMap<String, Value>>,
}

impl Session<'_> {
    fn observe(&mut self, v: Value) {
        if sample(&v) {
            if !self.report.checks.contains_key("dimensions.list") {
                record_dimensions(self.report, &v);
            }
            if let Some(p) = v["players"]
                .as_array()
                .filter(|ps| {
                    ps.len() == 1
                        && v["online_players"].as_u64() == Some(1)
                        && v["players_truncated"] != true
                })
                .and_then(|ps| {
                    ps.iter().find(|p| {
                        actor(p)
                            && p["dimension"] == "minecraft:overworld"
                            && p["ping"].as_u64().is_some()
                            && ["x", "y", "z"]
                                .iter()
                                .all(|k| p[k].as_f64().is_some_and(f64::is_finite))
                    })
                })
            {
                self.capture(ONLINE,json!({"timestamp":v["timestamp"],"online_players":v["online_players"],"player":p}));
            }
        } else if v["type"] == "event"
            && actor(&v["player"])
            && v.get("source").is_none()
            && super::fresh(&v)
        {
            let id = match v["event"].as_str() {
                Some("player_join") => JOIN,
                Some("player_leave") => LEAVE,
                Some("chat") if v["message"] == self.message => CHAT,
                Some("player_advancement") if v["advancement_id"] == ADV => ADVANCE,
                Some("player_death")
                    if v["message"].as_str().is_some_and(|s| !s.trim().is_empty()) =>
                {
                    DEATH
                }
                _ => return,
            };
            self.capture(id, v);
        }
    }
    fn capture(&mut self, id: &str, v: Value) {
        if self.advertised.contains(id)
            && self.armed.contains(id)
            && !self.report.checks.contains_key(id)
        {
            if id == DEATH {
                self.death_frame.get_or_insert(v);
            } else if let Some(buffer) = self.before_ready.as_mut() {
                buffer.entry(id.to_owned()).or_insert(v);
            } else {
                record(self.report, id, Ok(v));
            }
        }
    }
    fn pending(&self, id: &str) -> bool {
        self.advertised.contains(id) && !self.report.checks.contains_key(id)
    }
    async fn wait(&mut self, ids: &[&str], dimensions: bool) -> Result<()> {
        bounded(6, async {
            while ids.iter().any(|id| self.pending(id))
                || (dimensions && !self.report.checks.contains_key("dimensions.list"))
            {
                let frame = self.wire.recv().await?;
                self.observe(frame);
            }
            Ok(())
        })
        .await
    }
    async fn command(&mut self, id: u32, command: &str) -> Result<Value> {
        bounded(6, async {
            self.wire
                .send(json!({"type":"command","id":id,"command":command}))
                .await?;
            loop {
                let f = self.wire.recv().await?;
                if f["type"] == "command_result" && f["id"] == id {
                    return Ok(f);
                }
                self.observe(f);
            }
        })
        .await
    }
    async fn trigger(&mut self, feature: &'static str, id: u32, command: String) {
        if !self.pending(feature) {
            return;
        }
        self.armed.insert(feature);
        let reply = self.command(id, &command).await;
        // Failure to trigger the action cannot establish a broken event hook.
        if !reply.as_ref().is_ok_and(|f| f["success"] == true) && self.pending(feature) {
            let reason = reply
                .map(|f| diagnostic(&f))
                .unwrap_or_else(|e| e.to_string());
            self.report.skipped_checks.insert(
                feature.into(),
                format!("Cannot confirm `{command}`: {reason}"),
            );
        } else {
            let _ = self.wait(&[feature], false).await;
        }
    }
    // KillCommand returns the number of targets, not whether hurtServer
    // actually killed one. In particular, 26.x protects a loading player.
    // A new objective in the disposable world counts only subsequent deaths.
    async fn confirm_death(&mut self) -> Result<(u32, u64)> {
        let add = self
            .command(5, "scoreboard objectives add mcsDeaths deathCount")
            .await?;
        if add["success"] != true || add["callback_received"] != true {
            return Err(format!("Cannot create deathCount objective: {}", diagnostic(&add)).into());
        }
        self.armed.insert(DEATH);
        for attempt in 1..=3 {
            let kill = self
                .command(2 * attempt + 4, &format!("kill {NAME}"))
                .await?;
            let score = self
                .command(
                    2 * attempt + 5,
                    &format!("scoreboard players get {NAME} mcsDeaths"),
                )
                .await?;
            if score["success"] == true && score["callback_received"] == true {
                if let Some(n) = score["result"].as_u64().filter(|n| *n > 0) {
                    if kill["success"] != true || kill["callback_received"] != true {
                        return Err(format!(
                            "deathCount={n}, but kill not acknowledged: {}",
                            diagnostic(&kill)
                        )
                        .into());
                    }
                    return Ok((attempt, n));
                }
            }
            if attempt == 3 || self.death_frame.is_some() {
                return Err(format!(
                    "No positive deathCount after {attempt} kill attempt(s); kill={}, score={}",
                    diagnostic(&kill),
                    diagnostic(&score)
                )
                .into());
            }
            // Allow the 60-tick load grace period to expire before retrying.
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        unreachable!()
    }
    async fn death(&mut self) {
        if !self.pending(DEATH) {
            return;
        }
        match bounded(20, self.confirm_death()).await {
            Ok((attempt, score)) => {
                let result = bounded(6, async {
                    while self.death_frame.is_none() {
                        let frame = self.wire.recv().await?;
                        self.observe(frame);
                    }
                    let mut frame = self.death_frame.take().unwrap();
                    frame["validation_trigger"] = json!({"attempt":attempt,"deathCount":score});
                    Ok(frame)
                })
                .await
                .map_err(|e| {
                    format!(
                        "Confirmed {NAME} deathCount={score}, but no qualifying {DEATH} frame: {e}"
                    )
                    .into()
                });
                record(self.report, DEATH, result);
            }
            Err(e) => {
                self.report
                    .skipped_checks
                    .insert(DEATH.into(), format!("Cannot confirm in-game death: {e}"));
            }
        }
        self.armed.remove(DEATH);
    }
    async fn exercise(&mut self, child: &mut Child, progress: &Progress) -> Result<()> {
        progress.log("Waiting for offline player login readiness");
        let mut input = child.stdin.take().ok_or("missing helper stdin")?;
        let output = child.stdout.take().ok_or("missing helper stdout")?;
        let mut lines = BufReader::new(output.take(4096)).lines();
        // Join often precedes READY. Keep reading the socket during login,
        // staging observations until readiness is confirmed.
        let mut ready = Box::pin(async {
            while let Some(line) = lines.next_line().await? {
                if line == "MCS_PLAYER_READY" {
                    return Ok(());
                }
            }
            Err::<(), Box<dyn std::error::Error + Send + Sync>>(
                "helper exited or exceeded stdout limit before READY".into(),
            )
        });
        bounded(25, async {
            loop {
                tokio::select! {
                    r=&mut ready=>return r,
                    f=self.wire.recv()=>self.observe(f?),
                }
            }
        })
        .await?;
        progress.log("Offline player ready; checking join and online player observations");
        for (id, v) in self.before_ready.take().unwrap_or_default() {
            record(self.report, &id, Ok(v));
        }
        let _ = self.wait(&[ONLINE, JOIN], true).await;
        if self.pending(CHAT) {
            progress.log("Requesting player chat");
            input.write_all(b"chat\n").await?;
            self.armed.insert(CHAT);
            let _ = self.wait(&[CHAT], false).await;
        }
        if self.pending(ADVANCE) || self.pending(DEATH) {
            progress.log("Testing advertised advancement/death hooks in the disposable world");
        }
        self.trigger(ADVANCE, 4, format!("advancement grant {NAME} only {ADV}"))
            .await;
        self.death().await;
        if let Some(status) = child.try_wait()? {
            return Err(format!("helper exited before quit: {status}").into());
        }
        progress.log("Requesting player disconnect; checking leave observation");
        input.write_all(b"quit\n").await?;
        self.armed.insert(LEAVE);
        drop(input);
        let _ = self.wait(&[LEAVE], false).await;
        let status = timeout(Duration::from_secs(3), child.wait()).await??;
        if !status.success() {
            return Err(format!("helper exited: {status}").into());
        }
        Ok(())
    }
}

pub(super) async fn probe(
    wire: &mut Wire,
    port: u16,
    version: &str,
    run: &str,
    caps: &[Value],
    r: &mut ValidationEvidence,
    progress: &Progress,
) {
    probe_with_helper(wire, port, version, run, caps, r, None, progress).await;
}

async fn probe_with_helper(
    wire: &mut Wire,
    port: u16,
    version: &str,
    run: &str,
    caps: &[Value],
    r: &mut ValidationEvidence,
    helper: Option<&std::path::Path>,
    progress: &Progress,
) {
    let mut advertised = BTreeSet::new();
    for (id, cap) in FEATURES {
        if caps.iter().any(|v| v == cap) {
            advertised.insert(id);
        } else {
            r.skipped_checks
                .insert(id.into(), format!("Bridge did not advertise {cap}"));
        }
    }
    if advertised.is_empty() && r.checks.contains_key("dimensions.list") {
        return;
    }
    let message = format!("mcs-player-{run}");
    // The standalone helper needs no inherited environment (including PATH).
    let result: Result<()> = async {
        if port == 0 {
            return Err("no validation player port".into());
        }
        let helper = helper.unwrap_or_else(|| helper_path());
        let mut child = Command::new(helper)
            .args([&port.to_string(), version, NAME, &message])
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("Cannot start {}: {e}", helper.display()))?;
        let mut s = Session {
            wire,
            report: r,
            advertised: advertised.clone(),
            armed: BTreeSet::from([JOIN, ONLINE]),
            message,
            death_frame: None,
            before_ready: Some(BTreeMap::new()),
        };
        let stderr = child.stderr.take().ok_or("missing helper stderr")?;
        let mut diagnostic_bytes = Vec::new();
        let mut stderr = stderr.take(1024);
        let drive = async {
            let outcome = bounded(75, s.exercise(&mut child, progress)).await;
            if child.try_wait()?.is_none() {
                progress.log("Stopping and reaping offline player helper");
                child.start_kill()?;
                timeout(Duration::from_secs(3), child.wait()).await??;
            }
            outcome
        };
        // The trusted helper writes a bounded error on failure. Retain only
        // the first KiB, not raw process logs or an unbounded read_to_end.
        let (outcome, _) = tokio::join!(
            drive,
            timeout(
                Duration::from_secs(79),
                stderr.read_to_end(&mut diagnostic_bytes)
            )
        );
        outcome.map_err(|e| {
            let text = String::from_utf8_lossy(&diagnostic_bytes);
            format!(
                "{e}{}{}",
                if text.trim().is_empty() { "" } else { ": " },
                text.trim()
            )
            .into()
        })
    }
    .await;
    for id in advertised {
        if r.checks.contains_key(id)
            || r.skipped_checks.contains_key(id)
            || r.failed_checks.contains_key(id)
        {
            continue;
        }
        match &result {
            Err(e) => {
                r.skipped_checks
                    .insert(id.into(), format!("Player probe unavailable: {e}"));
            }
            Ok(()) => {
                r.failed_checks.insert(
                    id.into(),
                    format!("No qualifying {id} frame for {NAME} during live player probe"),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests;
