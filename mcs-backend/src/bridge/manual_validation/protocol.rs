mod player;

use super::{Progress, Result, ValidationEvidence, ValidationInput};
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};

// Retain partially read frames when an individual probe times out.
struct Wire(BufReader<UnixStream>, Vec<u8>);
impl Wire {
    async fn recv(&mut self) -> Result<Value> {
        let bytes = &mut self.1;
        let n = (&mut self.0)
            .take((128 * 1024 - bytes.len()) as u64)
            .read_until(b'\n', bytes)
            .await?;
        if n == 0 || !bytes.ends_with(b"\n") {
            return Err("bridge closed or frame exceeded probe limit".into());
        }
        let parsed = serde_json::from_slice(bytes);
        bytes.clear();
        Ok(parsed?)
    }
    async fn send(&mut self, v: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&v)?;
        bytes.push(b'\n');
        self.0.get_mut().write_all(&bytes).await?;
        Ok(())
    }
    async fn until(&mut self, mut predicate: impl FnMut(&Value) -> bool) -> Result<Value> {
        loop {
            let v = self.recv().await?;
            if predicate(&v) {
                return Ok(v);
            }
        }
    }
}

// An advertised telemetry field is not a sample. Require two distinct tick
// windows and verify freshness against the host clock (both ends are local).
fn sample(v: &Value) -> bool {
    v["type"] == "telemetry" && fresh(v)
}

fn fresh(v: &Value) -> bool {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    v["timestamp"]
        .as_u64()
        .is_some_and(|t| now.abs_diff(t) < 5000)
}

pub(super) async fn exercise(
    socket: UnixStream,
    i: &ValidationInput,
    run: &str,
    r: &mut ValidationEvidence,
    jvm_pid: Option<u32>,
    progress: &Progress,
) -> Result<()> {
    let mut wire = Wire(BufReader::new(socket), Vec::new());
    progress.log("Connected to owned JVM; verifying exact bridge hello identity");
    let hello = bounded(8, wire.recv()).await?;
    let identity = json!({"type":"hello","protocol":1,"loader":i.loader,"loader_version":i.loader_version,"mc_version":i.mc_version,"bridge_version":i.bridge_version,"run_id":run});
    if !identity
        .as_object()
        .unwrap()
        .iter()
        .all(|(key, value)| hello.get(key) == Some(value))
    {
        return Err("IPC hello did not match the exact validation tuple".into());
    }
    let caps = hello["capabilities"]
        .as_array()
        .ok_or("missing capabilities")?;
    if caps.len() > 128
        || !caps
            .iter()
            .all(|v| v.as_str().is_some_and(|s| s.len() <= 128))
    {
        return Err("invalid hello capability list".into());
    }
    let server_chat = ["event_chat", "event_server_chat"]
        .iter()
        .all(|cap| caps.iter().any(|v| v == *cap));
    bounded(
        8,
        wire.send(
            json!({"type":"hello_ack","protocol":1,"run_id":run,"telemetry_interval_ms":1000}),
        ),
    )
    .await?;
    r.checks.insert(
        "ipc.handshake".into(),
        json!({"identity":identity,"advertised":caps}),
    );
    // Require two freshly timestamped observations. If tick telemetry is
    // missing, the independently sampled JVM and dimensions can still pass.
    progress.log("Handshake verified; waiting for distinct live telemetry samples");
    let samples = bounded(35, async {
        let first = wire.until(sample).await?;
        let later = wire
            .until(|v| {
                sample(v)
                    && v["timestamp"]
                        .as_u64()
                        .zip(first["timestamp"].as_u64())
                        .is_some_and(|(new, old)| new.saturating_sub(old) >= 1200)
            })
            .await?;
        Ok((first, later))
    })
    .await;
    match samples {
        Ok((first, s)) => telemetry_checks(&first, &s, r),
        Err(e) => {
            for id in [
                "telemetry.tps",
                "telemetry.mspt",
                "telemetry.jvm",
                "dimensions.list",
            ] {
                r.failed_checks.insert(id.into(), e.to_string());
            }
        }
    }
    progress.log("Probing list command feedback");
    let command = bounded(8, async {
        wire.send(json!({"type":"command","id":1,"command":"list"}))
            .await?;
        let result = wire
            .until(|v| v["type"] == "command_result" && v["id"] == 1)
            .await?;
        if result["success"] != true
            || !result["output"].as_array().is_some_and(|v| {
                v.iter()
                    .any(|s| s.as_str().is_some_and(|s| !s.trim().is_empty()))
            })
        {
            return Err(format!(
                "list: expected successful feedback, got {}",
                diagnostic(&result)
            )
            .into());
        }
        Ok(json!({"command":"list","reply":result}))
    })
    .await;
    record(r, "command.execute", command);
    progress.log("Probing command completion for ti");
    let complete = bounded(8, async {
        wire.send(json!({"type":"complete","id":2,"buffer":"ti","cursor":2}))
            .await?;
        let result = wire
            .until(|v| v["type"] == "complete_result" && v["id"] == 2)
            .await?;
        let suggestion = result["suggestions"].as_array().and_then(|items| {
            items
                .iter()
                .find(|s| s["text"] == "time" && s["start"] == 0 && s["end"] == 2)
        });
        if result["success"] != true || suggestion.is_none() {
            return Err(format!(
                "complete ti: expected time at range 0..2, got {}",
                diagnostic(&result)
            )
            .into());
        }
        Ok(json!({"buffer":"ti","suggestion":suggestion}))
    })
    .await;
    record(r, "command.complete", complete);
    if server_chat {
        progress.log("Probing server chat event");
        let chat = bounded(8, async {
            let message = format!("probe-{run}");
            wire.send(json!({"type":"command","id":3,"command":format!("say {message}")}))
                .await?;
            wire.until(|v| {
                v["type"] == "event"
                    && v["event"] == "chat"
                    && v["source"] == "server"
                    && v["message"] == message
                    && v.get("player").is_none()
                    && fresh(v)
            })
            .await
        })
        .await;
        record(r, "event.server_chat", chat);
    } else {
        r.skipped_checks.insert(
            "event.server_chat".into(),
            "Bridge did not advertise event_chat and event_server_chat".into(),
        );
    }
    // Fabric can connect its bridge before binding the game socket. Discover
    // the owned loopback listener only after the real command/telemetry probes.
    progress.log("Discovering owned loopback game port for offline player probes");
    let port = match jvm_pid {
        Some(pid) => tokio::task::spawn_blocking(move || super::owned_game_port(pid))
            .await?
            .unwrap_or(0),
        None => 0,
    };
    progress.log(if port == 0 {
        "No owned game port available for player probes"
    } else {
        "Owned game port discovered"
    });
    player::probe(&mut wire, port, &i.mc_version, run, caps, r, progress).await;
    for (status, ids) in [
        ("passed", r.checks.keys().collect::<Vec<_>>()),
        ("failed", r.failed_checks.keys().collect()),
        ("skipped", r.skipped_checks.keys().collect()),
    ] {
        if !ids.is_empty() {
            let checks = ids
                .into_iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            progress.log(format!("Checks {status}: {checks}"));
        }
    }
    Ok(())
}

async fn bounded<T>(seconds: u64, task: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(std::time::Duration::from_secs(seconds), task)
        .await
        .map_err(|_| format!("No qualifying bridge response within {seconds}s"))?
}

fn record(r: &mut ValidationEvidence, id: &str, result: Result<Value>) {
    match result {
        Ok(value) => {
            r.failed_checks.remove(id);
            r.skipped_checks.remove(id);
            r.checks.insert(id.into(), value);
        }
        Err(e) => {
            r.skipped_checks.remove(id);
            r.failed_checks.insert(id.into(), e.to_string());
        }
    }
}

fn telemetry_checks(first: &Value, s: &Value, r: &mut ValidationEvidence) {
    let window = json!({"sample_ticks":s["sample_ticks"],"sample_seconds":s["sample_seconds"],"timestamp":s["timestamp"],"previous_timestamp":first["timestamp"]});
    let ticks = s["sample_ticks"].as_u64().filter(|n| *n >= 2);
    let measured = ticks
        .zip(s["sample_seconds"].as_f64().filter(|n| *n >= 1.0))
        .map(|(ticks, sec)| ((ticks - 1) as f64 / sec).min(20.0));
    let valid_tps = s["tps"]
        .as_f64()
        .zip(measured)
        .is_some_and(|(t, m)| t > 0.0 && t <= 20.0 && (t - m).abs() <= 0.02 * m);
    record(
        r,
        "telemetry.tps",
        valid_tps
            .then(|| json!({"value":s["tps"],"window":window}))
            .ok_or_else(|| "invalid measured TPS".into()),
    );
    let valid_mspt = ticks.is_some() && s["mspt"].as_f64().is_some_and(|n| n > 0.0);
    record(
        r,
        "telemetry.mspt",
        valid_mspt
            .then(|| json!({"value":s["mspt"],"window":window}))
            .ok_or_else(|| "missing measured MSPT".into()),
    );
    record(r, "telemetry.jvm", jvm(s));
    record_dimensions(r, s);
}

fn diagnostic(v: &Value) -> String {
    v.to_string().chars().take(512).collect()
}

// Some releases unload every spawn chunk on an idle dedicated server. A
// genuine zero counter there is inconclusive, not proof of broken telemetry.
fn record_dimensions(r: &mut ValidationEvidence, s: &Value) {
    let dims = &s["dimensions"];
    let chunks = dims
        .as_array()
        .filter(|ds| ds.len() <= 256)
        .and_then(|ds| ds.iter().find(|d| d["id"] == "minecraft:overworld"))
        .and_then(|d| d["loaded_chunks"].as_u64());
    let id = "dimensions.list";
    match chunks {
        Some(0) if s["online_players"] == 0 => {
            if r.failed_checks.contains_key(id) {
                return; // An idle sample cannot erase an earlier invalid or occupied sample.
            }
            r.skipped_checks.insert(
                id.into(),
                "Idle overworld reported zero loaded_chunks; no occupied-world observation yet"
                    .into(),
            );
        }
        Some(n) if n > 0 => record(
            r,
            id,
            Ok(json!({"dimensions":dims,"timestamp":s["timestamp"]})),
        ),
        _ => record(
            r,
            id,
            Err(format!(
                "Expected minecraft:overworld with positive loaded_chunks; observed {}",
                diagnostic(dims)
            )
            .into()),
        ),
    }
}

fn jvm(s: &Value) -> Result<Value> {
    let mut result = json!({});
    for key in [
        "jvm_heap_used",
        "jvm_heap_committed",
        "jvm_heap_max",
        "jvm_nonheap_used",
        "jvm_threads",
        "jvm_uptime_ms",
    ] {
        if !s[key].as_u64().is_some_and(|n| n > 0) {
            return Err(format!("missing live {key}").into());
        }
        result[key] = s[key].clone();
    }
    if s["jvm_heap_used"].as_u64() > s["jvm_heap_committed"].as_u64()
        || s["jvm_heap_committed"].as_u64() > s["jvm_heap_max"].as_u64()
    {
        return Err("inconsistent heap counters".into());
    }
    Ok(result)
}
