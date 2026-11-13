# Instance files API v1 — fixed integration contract

All routes `/api/instances/:id/files`, administrator session + existing CSRF policy (including search POST). JSON responses no-store/nosniff. Paths are UTF-8 canonical relative paths; root is empty string. No symlinks/hardlinks/special files/cross-device traversal.

* GET base `?path=` → `{path,revision,entries:[{path,name,kind,size,mtime,revision,capabilities:{browse,read,download,editable,create,delete,move},reason}],incomplete,capabilities,reason}`. mtime is Unix seconds. Directory revision is used for creates/uploads and destination revision. Bounded 10000 entries AND 4MiB serialized entries; incomplete explicit. No side-effect directory creation. Root create=true when stopped permits only explicit config/defaultconfigs/data directory creation (never root ordinary files).
* GET `/text?path=` → `{path,content,revision,encoding:"utf-8",bom,newline,editable,reason,truncated:false}`. 1MiB strict UTF-8, content includes BOM and original newline bytes; UI must preserve both.
* GET `/download?path=` → authenticated octet-stream attachment, max **1GiB**, fixed FD stream with initial Content-Length only (growth is not followed); safe ASCII fallback plus RFC5987 UTF-8 filename; no-store/nosniff. Global8 downloads, permit held through stream completion/drop.
* POST `/search` `{path:"",query,mode:"name"|"content",include_logs:false}` → `{hits:[{path,line?,snippet?}],scanned,partial,stop_reason}`. Depth32/items20000/results500/time5s/global2, request cancellation.
* PUT `/text` `{path,expected_revision,content}` → `{revision,operation_id}`.
* POST `/create` `{path,kind:"file"|"directory",expected_revision}` → `{revision,operation_id}`. expected_revision refers to parent directory.
* POST `/delete` `{path,expected_revision,confirmed:true}` → `{operation_id}`. Only files/empty directories; no recursive deletion.
* POST `/move` `{path,destination,expected_revision,destination_revision,confirmed:true}` → `{revision,operation_id}`. Rename uses same endpoint; destination_revision refers to destination parent. Destination MUST NOT exist. Only files or empty directories; nonempty directories are rejected, including protected descendants. Moving a file to a root-level whitelist directory name is forbidden.
* POST `/upload?path=...&expected_revision=...` multipart exactly one `file` field; path is full destination path; parent revision required, destination absent; max64MiB, no extraction. → `{revision,operation_id}`. Anonymous 0600 staging in pinned protected instance .mcs/file-staging; network transfer never holds lifecycle gate. Global2 permits remain held through drained mutation/audit even after disconnect; 15s idle/120s total transfer limit.

Mutations recheck root identity and stopped lifecycle under shared gate. Revisions bind root device/inode, path and metadata; text also SHA256. External same-UID writers are NOT covered by atomic filesystem CAS. Default deny writes outside ordinary config/, defaultconfigs/, data/; world binaries download-only. mods/, jars, scripts, startup/JVM/runtime paths are read-only. Credentials, .env* and Bridge remain protected. The root .mcs subtree has the read-only viewing exception below, not general file access. server.properties retains mutation/download protection, with the narrow root-file viewing exception below. Capabilities authoritative; UI must not infer extension policy. Missing revision428, conflict409, protected403, missing404, limit413, unsupported415, busy429; error `{error,message}`.

## Root server.properties viewing exception

The exact root path `server.properties` may appear as a readable regular file in listings and filename-search hits, and may be opened with GET `/text`. This uses the same authenticated audience as the existing `/properties/raw` endpoint and returns original content (including sensitive settings such as `rcon.password`), not a misleading redacted document. Do not log or persist its content in UI drafts.

The exception is **view-only**: `editable/download/create/delete/move/browse=false`; writes, uploads, replacement destinations, download and content-search remain forbidden. The UI directs modifications to the existing service-configuration page. Nested or differently-cased names remain protected. The same nofollow, hardlink, device, regular-file, UTF-8/size and stable-buffer revision checks apply.

## Revision and outcome semantics

List/create/upload/move revisions are **metadata revisions** for delete/move and parent-directory checks. GET text / PUT text revisions additionally bind the exact returned full-content SHA256. They are intentionally distinct: obtain GET text before editing; refresh list before delete/move after editing. Missing revisions return428, stale/different-scope revisions409. Revisions include a process secret, bounded128 root-FD incarnation lease, instance ID/created_at and root dev/ino. Restart or cache eviction may require refresh.

Ordinary successful mutations return200, `{revision,operation_id,audit_pending}`; delete revision is an empty string. If rename/unlink/mkdir committed but fsync/new-revision failed, return202 `{revision:null,operation_id,committed:true,requires_reload:true,durability_warning:true,audit_pending}`. UI must not call this an ordinary save success or retry blindly: reload/compare and keep the draft. A post-commit audit outage sets audit_pending; durable pre-intent remains, but **automatic restart reconciliation is not implemented**.

Text UTF-8 BOM is included in content. Mixed newline files are editable=false; saving rejects mixed/newline conversion/BOM changes. No lossy decoding. Listing/text global8 read workers, permits held inside blocking work even if HTTP cancels. Search global2; hard time/cancellation checks occur in directory enumeration and traversal, with the normal limitation that a blocked kernel filesystem syscall itself is not interruptible.

## Root .mcs read-only subtree

The exact root `.mcs` directory and its descendants may be listed, found by filename search, and opened by GET `/text` within the existing UTF-8/1MiB/line limits. Dot-prefixed names are visible without a UI toggle. This is authenticated administrator access, not public exposure. The API returns original contents (including platform metadata, historical backups and logs); the UI does not persist drafts or log these contents. Unsupported binary/encoding/size cases show metadata in the right pane rather than a top-level unsupported-file alert.

`open_view` validates the entire relative path before the narrowly scoped exception; `.mcs/../...`, symlinks, hardlinks, special files and cross-device traversal remain denied. Nested `config/.mcs`, `.mcs-other` and differently cased aliases are not exceptions. The existing generic `open`, writable-path rules, download restrictions and content-search exclusions are unchanged. All `.mcs` entries have `editable/create/delete/move/download=false`, even when stopped. An ordinary directory can have `browse=true`; an ordinary file within the size limit can have `read=true`. No upload, rename, move in/out, overwrite, backup restore or archive extraction is added.

Backups: protected .mcs/file-editor, 0600 self-describing bundles (first line JSON path/revision/operation/hash/byte-count, remaining exact old content). Up to3 versions per path, FIFO eviction for20MiB instance budget; conservative100MiB registered-instance global reserve before editing. No UI restore or automatic crash recovery promised.

Configured world paths are excluded even when named data/config; unreadable/escaped/continued world configuration fails closed for generic writes. World binary download remains allowed subject to1GiB cap. Per-request capabilities are advisory snapshots; every mutation rechecks.

## Backend delivery verification

Isolated fixtures only; no production instance writes, deployment, commits, frontend tests, TypeScript checks or browser tests were performed by the backend subagent.

* `cargo test --lib instance_files -- --nocapture`: **12 passed**. Includes real router file workflow, auth/CSRF, root replacement and registration scope, links/special files/path rejection, permissions/root-destination protections, configured-world collisions, text/revision conflicts and size limits, backup manifests/retention, enumeration cancellation/deadline, HTTP202 after committed-write finalization failure, global backup budget, and disconnected upload staging/commit permit draining.
* `cargo test --test instance_files -- --nocapture`: **3 passed**, independent integration agent's complete workflow/security/lifecycle tests.
* `cargo test --lib mod_writes_reject_deleted_and_recreated_id_at_same_path_and_timestamp -- --nocapture`: **1 passed**, existing lifecycle arbitration regression.
* Evidence: `/data/srv/mcs/data/verification/instance-files/final-core-tests.log`, `final-integration-tests.log`, `lifecycle-regression.log`.
* Final world-parser review fix: preserve value trailing spaces, recognize only Java whitespace (space/tab/form-feed), consume at most one `=`/`:` separator, preserve non-Java Unicode whitespace as data, and fail closed for bare CR/unsupported escapes/continuations. Added 21 parsing cases plus a real trailing-space nested-world mutation rejection test. Re-ran module suite: **14 passed**; independent integration: **3 passed**. Updated evidence: `world-parser-core-tests.log`, `world-parser-integration-tests.log` in the same directory.

Detached mutations have an additional global8 budget. Upload cancellation drains dispatched staging disk writes before releasing its global2 permit; commit/audit owns that permit after handoff. Download concurrency is bounded through stream completion. No filesystem atomic CAS against external same-UID writers is claimed. Cross-device rejection is implemented, but privileged mount-based race/fault-injection coverage was not performed. Audit restart reconciliation and automatic orphan-temp/backup recovery remain intentionally unimplemented and must not be represented as completed. Full project regression/release validation is left to the parent agent.
