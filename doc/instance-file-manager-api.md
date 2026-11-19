# Instance files API v1 — integration contract

All `/api/instances/:id/files` routes require an administrator session and the existing CSRF policy (including search POST). JSON responses use no-store/nosniff. Paths are canonical UTF-8 relative paths; root is the empty string. Symlinks, hardlinks, special files and cross-device traversal remain rejected.

## Central business read-only policy

`instance_files::READ_ONLY_PATHS` is the authoritative internal table. Only these **exact, case-sensitive instance-root entries and descendants** are business-read-only:

| Root | Reason / maintenance path |
| --- | --- |
| `.mcs` | Platform metadata, installation records, operation audit and editor backups are platform-managed. |
| `libraries` | Runtime dependencies belong to installation/repair workflows. |
| `mods` | Mod management owns dependency checks, managed Bridge protection and audited mutations. |
| `world` | World data requires dedicated backup/restore/reset procedures. |
| `server.properties` | Use service configuration; `level-name` is fixed to `world`. |

Each normal entry exposes nullable `readonly_reason`, containing the detailed localized explanation from this table. Descendants inherit the same explanation. The preview header displays it immediately after the path/name.

Other ordinary paths—including root files, `.mixin.out`, other hidden names, scripts, JVM/runtime files, credential-like names and nested `config/server.properties`—have **no additional business filename restrictions**. They remain subject to stopped/recovered-instance checks, FD/path/link/device guards, revisions, special permission-bit guards, size limits and no-overwrite/empty-directory rules. Editing an existing executable preserves its ordinary executable permission bits. This scope intentionally supersedes the earlier config/defaultconfigs/data write whitelist and credential/script/hidden-name policy.

Read-only is not a download prohibition: **all ordinary files, including all five read-only areas, are downloadable by administrators**. Original content may contain credentials or internal metadata; there is no redacted-file fiction and no public access. UI drafts are not persisted or logged.

## Endpoints

- GET base `?path=` → `{path,revision,entries:[{path,name,kind,size,mtime,revision,capabilities:{browse,read,preview_image,download,editable,create,delete,move},reason,readonly_reason,default_viewer,viewers}],incomplete,capabilities,reason}`. mtime is Unix seconds. List is bounded to10000 entries/4MiB serialized entries; incomplete is explicit. Listing does not create directories. Root create=true when stopped allows ordinary files and directories outside the five protected entries.
- GET `/text?path=` → `{path,content,revision,encoding:"utf-8",bom,newline,editable,reason,truncated:false}`. Strict UTF-8,1MiB/50000-line/16KiB-per-line limits; content includes BOM and original newline bytes.
- GET `/download?path=` → authenticated octet-stream attachment with a safe ASCII fallback and RFC5987 UTF-8 filename. No filename/type or1GiB size prohibition for ordinary files. Fixed-FD streaming uses the initial Content-Length, does not follow growth, and never buffers the entire file. Global8 download permits remain held through stream completion/drop. This is not an immutable snapshot against external writers. no-store/nosniff remain mandatory.
- GET `/image?path=` → authenticated inline PNG/JPEG/GIF/static-WebP bytes. `preview_image` is path/size eligibility, not proof of decodability. Stable input ≤8MiB; edge ≤8192, canvas ≤16Mi pixels, applicable frames ≤128 and aggregate canvas-frame budget ≤32Mi pixels. Header checks are not full codec validation; browser decode failures show metadata. SVG/HTML are not served as images. Shared8 blocking read permits, no-store/nosniff, inline disposition, CSP sandbox/default-src none and same-origin resource policy. Root server.properties stays text-only (image403).
- GET `/nbt?path=&expected_revision=` → bounded read-only Java NBT or lazy Anvil/Region JSON. Further reads use `snapshot,node,offset,limit` or region `snapshot,chunk`. See [NBT contract and limits](nbt-preview-design.md). Text/image also accept optional metadata `expected_revision`, checked before and after reading; returned text revision remains a content revision.
- File entries include backend-recommended `default_viewer: text|image|nbt|info` and `viewers: [{id,available,reason}]`. Eligibility is not proof of valid content. Nondefault opening requires confirmation and keeps a manual-mode indication; failures retain the chosen mode and alternatives, with no automatic retry.
- POST `/search` `{query:"",mode:"content",include:"",include_logs:false}` → `{hits:[{path,kind:"file"|"directory",line?,snippet?}],scanned,partial,stop_reason}`. Always searches the pinned instance root; legacy `path` is accepted but ignored, and `mode:"name"` remains backend-only compatibility. `include` is a comma-separated OR list of case-sensitive globs: slashless patterns match basenames at any depth; patterns containing `/` are instance-root-relative; `*`, `?`, bracket classes and whole-segment `**` (zero or more directories) are supported. Whitespace/empty comma parts are ignored; max2048 bytes total,16 patterns,256 bytes/pattern; absolute/parent/invalid paths or malformed classes return400. Nonempty query is a case-insensitive literal content match (AND include), returning file line/snippet hits. Empty query plus nonempty include lists matching files and directories with no line/snippet in either mode; both empty returns400. Depth32/items20000/hits500/time5s/global2 with cancellation remain enforced. Glob prefixes prune impossible subtrees; basename filters necessarily retain traversal. Real content searches prune the five read-only trees and, unless include_logs=true, logs/crash-reports; include-only/name searches may list them.
- PUT `/text` `{path,expected_revision,content}` → `{revision,operation_id}`.
- POST `/create` `{path,kind:"file"|"directory",expected_revision}` → `{revision,operation_id}`. Revision belongs to the parent directory.
- POST `/delete` `{path,expected_revision,confirmed:true}` → `{operation_id}`. Only ordinary files or empty directories; no recursive deletion.
- POST `/move` `{path,destination,expected_revision,destination_revision,confirmed:true}` → `{revision,operation_id}`. Rename uses the same endpoint. Destination revision belongs to its parent; destination must not exist. In-place rename supports non-empty directories; cross-directory moves via this endpoint are limited to ordinary files and empty directories. Protected source and destination prefixes are both rejected. Root-level destinations are allowed outside the five protected entries.
- POST `/upload?path=...&expected_revision=...`: exactly one multipart `file` field, full destination path, parent revision and absent destination, max64MiB, no extraction. Returns `{revision,operation_id}`. Anonymous0600 staging lives in pinned `.mcs/file-staging`; transfer never holds the lifecycle gate. If the first root upload initializes `.mcs`, the gate first validates the client revision, then checkpoints only that internal initialization before accepting bytes. Commit still rechecks the resulting revision after transfer. Global2 permits remain held through drained mutation/audit;15s idle/120s total transfer limits.

## Explorer clipboard and conflict review

The clipboard is local to the current instance view. Copy/cut and cancel only update the selection; they do not write files. Shift selects a range of visible tree entries. Tree download (including multi-download) is deliberately disabled; the existing single-file download in the preview is independent.

1. `POST /transfer/preflight` with `{mode:"copy"|"move", destination, items:[{path,expected_revision}]}` plans the transfer without modifying the instance. The response contains a `token` and `items`. Each item has `source` and optional `target` metadata (path, kind, size, mtime and revision), its `destination` path and a `status`: `create`, `merge`, `conflict` or `skip_only`.
2. Review source and destination side by side. A directory/directory collision merges children, never replaces the whole destination tree. Files found only at the destination are untouched. For each same-name file, choose **skip** (keep the destination file) or **overwrite** (use the source file). An incompatible type can only be skipped. Skipped move sources remain in place. No file is silently overwritten.
3. `POST /transfer` resubmits the same mode/destination/items plus `{token,confirmed:true,decisions:[{destination,resolution:"skip"|"overwrite"}]}`. Revalidation rejects stale snapshots; never retry with old decisions after a 409. A batch is not a filesystem transaction: inspect `completed`, `skipped`, `failed`, `requires_reload` and `audit_pending`; refresh both source and destination after a partial or unknown outcome rather than replaying the batch.

Ordinary files inside a business-read-only area may still be copied out. A protected directory cannot be copied as a tree. Moving a protected entry, writing into a protected tree, and replacing a protected destination are forbidden. Copying or moving a selection into its current parent is rejected rather than offered as an overwrite. Upload and rename still require an absent destination; neither silently overwrites an existing file.

Operation history uses `file_copy_batch` / `file_move_batch` for these writes. Each recorded result item identifies its relative source and destination and its outcome. History retains up to 64 expanded items per batch; `item_result_count` and `items_truncated` distinguish the stored subset from the full count. This history limit does not truncate the preflight review. Single-file edits identify the affected path in the operation summary; contents, revisions, and transfer tokens are not part of the log.

A transfer accepts at most 128 selected items / 2048 expanded nodes; a copy is bounded to 64 MiB per file and 256 MiB total. Preflight has a five-second scan budget and the resulting token is valid for five minutes. Select overlapping ancestors only once. Sources with the same basename from different folders must be pasted separately so each destination has an unambiguous decision.
## Revisions, lifecycle and outcomes

Mutations recheck root identity and stopped lifecycle under the shared gate. Capabilities are advisory snapshots; server checks remain authoritative. Root directory/metadata revisions and content revisions are deliberately distinct: GET text/PUT text additionally bind SHA256 of the exact stable content. Refresh listing before move/delete after a save. Revision scope includes a process secret, bounded128 root-FD incarnation leases, instance ID/created_at and root device/inode. Restart/eviction can require refresh.

Missing revision428; stale/state conflict409; protection403; missing404; limit413; unsupported415; busy429. Error shape: `{error,message}`.

Successful mutations return200 and `{revision,operation_id,audit_pending}`; delete revision is empty. A committed rename/unlink/mkdir followed by fsync/revision failure returns202 with `{revision:null,operation_id,committed:true,requires_reload:true,durability_warning:true,audit_pending}`. UI retains drafts and requires reload/comparison; **never blindly resend202 or unknown-outcome requests**. Detached mutations have a global8 budget. Disconnected staging writes drain before their permit is released.

Text retains UTF-8 BOM and LF/CRLF. Mixed newline files are read-only; saves reject newline/BOM conversion. No lossy text decoding. Listing/text use global8 blocking readers, whose permits survive canceled HTTP requests until work drains. Search cancellation cannot interrupt a blocked kernel filesystem syscall.

Backups: `.mcs/file-editor`,0600 bundles containing a JSON path/revision/operation/hash/byte-count header and exact prior bytes. Up to3 versions/path,20MiB/instance FIFO retention and conservative100MiB registered-instance global reservation. No UI restore, automatic orphan cleanup or audit restart reconciliation is promised. There is no universal filesystem CAS against external same-UID writers. Privileged mount-race injection has not been performed.

## Service configuration and startup

- Structured properties responses mark `level-name` as `read_only:true`; its control is disabled and every structured update targeting it is rejected.
- Raw writes retain their existing basic key=value checks, additionally parse effective Java Properties values and require missing `level-name` or exact logical value `world`. Raw editing may repair a legacy non-world value to world; it cannot introduce another value via escapes or duplicate keys. `validated:false` still means full schema validation was not performed at raw-save time.
- Effective-value parsing handles CR/LF/CRLF, Java whitespace, comments, separators, continuations, escaped keys/values, Unicode surrogate pairs and last-decoded-key-wins semantics. Malformed Unicode fails closed without echoing secrets. Unsupported structured rewrites involving escaped duplicates/continuations are rejected rather than reporting a save that did not change the effective value.
- Preflight adds `properties_validation`; the common actual spawn path independently repeats it, including direct and vanilla callers. Missing file/key uses world. Explicit non-world, invalid known booleans/integers/ranges/versioned enums or unreadable/unsafe configuration blocks launch. Unknown mod keys remain allowed. Strings are not claimed to have semantic validation beyond the schema type; unknown versions use modern enum rules.
- Configuration reads are FD-relative, nofollow, regular/single-link, same-device, stable and bounded to1MiB with a read deadline. These checks do not make later external filesystem mutations atomic with Java startup.

## Current verification

Evidence directory: `/data/srv/mcs/data/verification/instance-files/read-only-policy/`. Isolated filesystem/API/process fixtures cover the five read-only roots, ordinary root/script/credential-like mutations, executable-mode retention, first root upload and stale revisions, protected downloads, sparse files above1GiB (headers only; payload not materialized), schema/world guards and actual-spawn refusal. Existing authentication, CSRF, state, conflict, upload drain, backup and202 regressions are retained.

Run `cargo test --lib instance_files` and `cargo test --test instance_files` from `mcs-backend/` for bounded traversal, read-only policy, revision, and HTTP regression coverage. From `mcs-web/`, run `npm run test:unit`, `npx tsc --noEmit` and `npm run build`. The isolated browser fixture under `mcs-web/test/file-manager-browser/` uses mock file responses; it does not start a game instance or modify production files.
