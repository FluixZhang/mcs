# Game messages

## Sources and capability truth

Game events come only from mc-bridge protocol-1 `type: "event"` frames, not process-log scraping. Supported event names are `chat`, `player_join`, `player_leave`, `player_death`, and `player_advancement`; each requires its corresponding advertised `event_<name>` hello capability. Server broadcasts use the `chat` event with `source:"server"` and **no** `player` field. They require **both** `event_chat` and `event_server_chat`; player chat retains its original player object and does not require the new capability. Missing hooks remain unavailable even when the bridge is connected. Malformed/unnegotiated event frames and unknown additive frame types are ignored with a saturating `rejected_events` counter; bounded framing and existing command-response validation remain enforced.

API messages normalize these to `type: chat|join|leave|death|advancement`, with `timestamp_ms`, `text`, optional `player_uuid`, `player_name`, `source`, and `details`. `details` preserves the bounded original bridge event, including player dimension/coordinates and advancement data. The text bound is 16 KiB UTF-8, accommodating the bridge's 4096 UTF-16-unit limit for CJK/supplementary characters.

A panel send always prefixes `say ` and rejects control characters, empty/whitespace-only input, and more than 996 characters. The game messaging endpoint requires a running instance and connected bridge with server-chat support; otherwise it returns 409 without sending the command. General console commands are independent. A successful stdin write/flush means only that the command was submitted: it creates no game message. Only a bridge-observed event appears, whether the command came from the panel, the console or elsewhere. There is no guarantee of client receipt. The UI must not echo sends optimistically.

Example wire frame and corresponding API/archive record:

```json
{"type":"event","event":"chat","source":"server","timestamp":1730000000000,"message":"hello"}
{"type":"chat","source":"server","timestamp_ms":1730000000000,"text":"hello","details":{"type":"event","event":"chat","source":"server","timestamp":1730000000000,"message":"hello"}}
```

Player events retain `source:"bridge"`. Historical stdin submissions are filtered on read, not rewritten on disk. An all-submission batch can therefore have no messages: its sequence still advances the batch cursor. Count messages, not batches, for display or export.

## Protected API

All routes use existing authenticated routing; writes require the standard exact Origin and `X-MCS-Request: 1` pair.

- `GET /api/instances/:id/messages[?run_id=ID&after=N&limit=50]`
- `GET /api/instances/:id/messages/ws` (same optional query, WebSocket)
- `GET /api/instances/:id/messages/runs`
- `DELETE /api/instances/:id/messages/runs/:run_id` (no body): `204` with no body on deletion, `409` for the current run, `404` for an unknown instance or absent archive, `400` for an invalid run ID. Deletes only the selected message archive, never its console log.
- `GET /api/instances/:id/messages/config`
- `PUT /api/instances/:id/messages/config`
- `POST /api/instances/:id/messages` with `{"message":"hello"}`

Snapshot shape:

```json
{
  "instance_id": "example",
  "run_id": "1700000000000",
  "batches": [{"run_id":"1700000000000","sequence":1,"messages":[],"dropped":0}],
  "next_after": 1,
  "truncated": false,
  "status": {
    "connected": true,
    "supported": true,
    "partial": true,
    "capabilities": ["command","complete","telemetry","event_player_join"],
    "event_capabilities": {"chat":false,"server_chat":false,"player_join":true,"player_leave":false,"player_death":false,"player_advancement":false},
    "run_id": "1700000000000",
    "can_send": false,
    "dropped": 0,
    "storage_failed": false
  }
}
```

A run ID is the same safe per-run ID used by the process console. The optional top-level `truncated` indicates a sequence gap before returned history. Batch `sequence` is monotonic within a run; clients deduplicate on `(run_id, sequence)`, reset on a new run, and must not assume contiguity after retention or writer overload. `after` is a batch cursor; `limit` is 1..100 batches. An explicit run ID on HTTP reads persisted history chronologically; without a selected run the latest bounded live snapshot is returned, or a bounded latest archive tail after stop/restart. An unknown instance or explicit absent archive is 404.

WebSocket adds `type: "snapshot"` initially/on run transitions and `type: "messages"` for incremental batches or changed status. It subscribes before snapshot, waits for in-memory changes, and checks lifecycle status in memory once a second; **idle sockets do not reread archives**. A slow socket has a five-second send deadline. Explicit historical selection does not switch to a newer run.

The run index is `{"runs":[{"run_id":"...","size_bytes":123}],"current_run_id":null}`. After stop, current run is null; retained history remains readable. Sending while stopped returns 409. Send success is `{"accepted":true}`.

## Persistence and bounds

Managed metadata lives at `.mcs/messages/config.json`; one batched JSONL archive per run lives at `.mcs/messages/runs/<run_id>.jsonl`. Files are opened relative to pinned no-follow directory descriptors and must be single-link regular files. Archive allocation occurs only after successful process spawn. Archive setup failure does not fail game startup: realtime still works and status reports storage failure.

Configuration defaults:

```json
{"retention_runs":10,"max_total_bytes":104857600,"batch_interval_ms":250}
```

`retention_runs` counts archive files (1..500). `max_total_bytes` is an **aggregate** byte ceiling across retained message archives (1 MiB..1 GiB), not a per-file quota. `batch_interval_ms` is 50..5000. PUT accepts the complete object and returns `{"config":{...},"effective":"next_run"}`. Limits are applied on the next successful run; changing config does not unlink a current writer.

Events are batched in memory every configured interval or at 256 events/approximately 256 KiB. Realtime retains at most 128 batches and approximately 2 MiB. A separate nonblocking 16-batch queue feeds a disk worker. Archive writes use a 64-KiB buffer and a two-second flush cadence, with explicit final drain/sync on run end. On both requested stop and observed child exit the supervisor gives the existing bridge connection up to 500 ms to drain to EOF, seals the capture and drains the queued batches plus the final partial batch before flushing and calling `sync_data`. The run remains current until the writer finishes; a timed-out stop is not a successful stop and does not release the writer or publish a terminal state. Writer queue overflow or storage failure is visible; it never waits on the game's event/command IPC. Unsynced tail data may be lost on an abrupt backend/process/host failure.

Old archives are removed first to meet both limits. If a single active run consumes the entire aggregate budget, its archive rolls in place and continues recording new batches instead of permanently stopping at the byte limit. Earlier batches become unavailable, while sequence numbers stay monotonic. Live delivery is independent of rollover. A partial final JSONL append after a crash is not presented as a complete batch. Latest archived snapshots read at most a 2-MiB tail; explicit historical pages are bounded to 100 batches.
