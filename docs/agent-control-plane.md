# Headless CLI and durable Agent work (v3)

The CLI `bdm.exe`, desktop MCP adapter and desktop task controls use the same local operations and persisted jobs. Vision/reasoning stays with the external Agent. Hosted annotation remains client-owned. Google 美学筛选必须逐图取得可信宿主的一次性授权；默认 CLI/MCP 守护进程仅可做本地检查及查询缓存。 Existing desktop download and export use cases are reused.

This implementation uses SQLite transactions plus a catalog-specific OS daemon lock as its local control plane. It does **not** implement the RFC's named-pipe/UDS RPC transport, distributed workers or a general resource scheduler. The old standalone MCP tools remain compatible.

## Start and inspect

```powershell
$bdm = 'D:\project\booru-dataset-manager\dist\bdm.exe'
$common = @('--catalog', 'ABSOLUTE_CATALOG_PATH', '--project-root', 'ABSOLUTE_PROJECT_ROOT', '--library-root', 'ABSOLUTE_LIBRARY_ROOT')
& $bdm --help
& $bdm policy @common
& $bdm doctor @common
& $bdm daemon-serve @common --allow-writes
```

Substitute the actual existing paths. `init --allow-writes` explicitly initializes a new catalog; ordinary reads never create a missing database. `--allow-writes` also installs additive v3 tables on an existing schema-v6 catalog. Without it, the CLI and MCP are read-only. All JSON results go to stdout; failures exit 2. No desktop window is started by the headless binary. The two binaries are different products, not duplicate backups.

The daemon runs in the foreground so a supervisor can own its lifetime. On Windows, launch background instances with `Start-Process -WindowStyle Hidden` and an argument list; do not interpolate untrusted JSON into shell commands. `daemon_stop --allow-writes` requests a drain after the current deterministic operation. A second daemon for the same catalog exits with an ownership error. Independent clients can continue listing images while inference runs.

`doctor` checks catalog/library access, daemon heartbeat, source credential **presence**, and default DINO weight presence. It never returns keys. Input `{"probe_runtime":true}` additionally probes Python plus torch/timm/Pillow/numpy with a five-second timeout, without importing the model or using the network. Presence is not a model checksum or a successful source-network probe.

`mcp-serve` exposes the same tools over stdio. The existing desktop `--mcp-server` command remains valid, so existing Agent configuration does not need its executable path changed.

### 守护进程状态与重启（BDM V2）

- `bdm status`、`bdm doctor`、MCP 的 `bdm_agent(operation="doctor")` 与桌面工作台读取同一个状态投影。无历史登记时 `daemon` 为 `null`。有登记时保留 `pid`、`alive`，增加 `owner_locked`、`stop_requested`。只读查询不创建锁文件。
- 只有原有的系统独占锁仍被占用且 SQLite 心跳在最近 10 秒以内，才判定在线。进程被强制结束后，旧心跳不能单独证明在线。`owner_locked=true` 且 `alive=false` 表示锁仍被占用但心跳过期或系统时间变化，应先检查长任务，不要删除锁文件或强行接管。空闲队列从 250 ms 起退避至最多 1 s，发现任务后恢复初始间隔；独立心跳仍每 3 秒一次，订阅轮询也保留独立期限。同库心跳仍可能影响备份变更检测。
- `daemon_stop --allow-writes` 仍可直接请求当前实例在本次操作结束时退出。自动化客户端建议从最新状态读取 PID，并通过 `--input` 传入 `{"expected_pid":1234}`，将示例数字换成刚读取的 PID。如果当前 PID 不同则拒绝请求；无进程时返回 `{"stop_requested":false,"reason":"offline"}`，不为下一次启动排队。PID 可能被系统复用，不能作为跨重启的永久身份或授权凭据。停止请求不是退出回执，应等待进程退出并复查锁状态。
- 重启仍使用原来的 `daemon-serve`，不创建第二个服务或重置任务。已提交的记录由原来的 SQLite 队列与幂等回执恢复。不可确定是否产生过文件副作用的任务保留原恢复规则，请先检查 `recovery_required`，不要盲目重跑。
- 复验：`cargo test --locked -p bdm-agent --test cli` 覆盖独占、强杀、立即重启和过期停止请求；`cargo test --locked -p bdm-infrastructure --lib agent::jobs::daemon_tests` 通过独立客户端提交合成图片分桶任务，关闭提交端后启动守护进程，再次启动并重放同一请求，核对桌面状态及分桶审计记录只出现一次。桌面状态投影测试不等于真实 Windows 界面验收。

## Typed tools and schema discovery

When policy advertises `typed_work_tools`, prefer these typed MCP adapters. They call the same operations and persisted state; `bdm_agent(operation,input)` remains compatible. Every typed tool exposes its full argument schema in `tools/list`, including nested regions, enums and required fields. Do not call `describe` before using these tools.

| CLI operation | MCP tool / arguments |
| --- | --- |
| `job_plan`, `job_submit`, `jobs_list`, `job_status`, `job_control`, `jobs_tick` | `bdm_job(operation,input)`; input is typed for each operation |
| `download_submit`, `download_query_submit`, `download_refresh`, `download_subscription`, `download_status`, `download_control` | `bdm_download(operation,input)` |
| `work_claim`, `work_view`, `work_preview`, `work_apply`, `work_assess`, `work_annotate` | Corresponding `bdm_work_*` tool, direct arguments without operation/input wrapper |
| `work_heartbeat`, `work_release` | `bdm_work_control(action="heartbeat"/"release",work_id,lease_token,generation)` |

Work payloads exclude server-owned identity/hash, overwrite, assessment stage and apply policy. Crop preview requires `expected_sha256` and payload, but no `request_id`; applying, assessing and annotating also require a unique write request ID. `next.tool` names the preferred adapter; `next.operation` remains the CLI/legacy operation. Existing standalone tools retain their behavior.

`bdm schema` lists operations, and `bdm schema work_annotate` returns the complete envelope/payload JSON Schema without opening a catalog, reading credentials or creating files. `describe` also includes `input_schema`. These schemas describe typed envelopes; CLI display defaults remain legacy PNG, so pass preview format explicitly when choosing display options.

## Compound work (capability `compound_work`)

Three optional typed MCP tools and matching CLI operations reduce client round trips while reusing the existing stage, lease, image-hash and write checks:

| Operation / MCP tool | Behavior |
| --- | --- |
| `work_next` / `bdm_work_next` | Claim one item and return its current image plus canonical `work` write envelope. Supply owner, optional job_id/ttl_seconds, unique request_id and optional top-level preview. |
| `work_apply_view` / `bdm_work_apply_view` | Existing apply followed by full-current view; payload is `{crop,preview?}`. Crop is the exact inspected proposal, including its native preview SHA. Inspect returned pixels before final judgement. |
| `work_finish` / `bdm_work_finish` | Existing final assessment followed by requested annotation for KEEP. Payload is `{assessment,annotation}`; final crop_candidate=false. REJECT/DEFER forbid annotation and retain existing human-review/deletion rules. |

For annotation-only work use next → inspect → annotate; do not add unrequested curation. For full curation without a crop, next → inspect → finish replaces separate claim/view/assess/annotate calls. Crop work remains next → inspect → preliminary assessment → crop preview → inspect preview → apply/view → inspect saved current image → finish. A harmful preview may instead be finalized with verified `crop_outcome=not_improved`. Applying and finalizing cannot bypass preview evidence or actual final-image delivery.

Claims optionally accept request_id (mandatory for work_next). Claim selection and its receipt commit in one SQLite transaction. Identical retries return the same snapshot, not another lease; owner/scope/effective lease-policy changes conflict. Empty claims remain empty on replay even after preflight advances: use a new ID once ready. Plain work_claim replays the original snapshot; work_next rejects a released/expired lease during its follow-up view. Neither silently reclaims. Existing callers without a claim ID retain ordinary claim behavior. Metadata `claim.items` is the original snapshot; `work` contains only work_id, lease_token, generation and the current expected_sha256.

Finish binds the entire request to its lease and uses stable child assessment/annotation receipts. If interrupted between phases, identical retry resumes/replays existing child outcomes. **This is ordered, recoverable execution, not atomic rollback.** Assessment may already have saved when annotation fails; inspect `assessment_saved`, both results, `next_stage` and `annotation.readback`/`verification`. Correct rejected/missing outputs with work_annotate; do not rerun approved work or change a prior request ID's input. Busy/ambiguous writes keep the existing recovery rules. Tag-coverage validation failures that saved nothing now retain the annotation-stage lease for correction.

If apply saved but subsequent view fails, the response remains an error with `applied=true` and `apply_result`. Resume image inspection under a valid lease; never assume the crop was rolled back. The two compound image operations always return pixels when successful, default to JPEG and require CLI `.jpg`/`.jpeg` output unless preview.format is explicitly PNG. Their previews never change original/crop/export pixels.

## Display previews

Typed MCP work tools default to longest edge 1024 and JPEG quality 90. Legacy tools/CLI operations default to PNG; the two new compound CLI image operations default to JPEG. Set `preview` on standalone view/crop arguments or `payload.preview` on work view/preview: `{"max_edge":2048,"format":"png"}`. The edge range is 256–2048; small images are never upscaled. Use PNG or detail tiles for fine text. These options affect Agent viewing only: originals, native crop PNGs and training export are never resized or recompressed by preview transport.

Each response reports native/display dimensions, MIME type, byte length, encoded SHA, a source-bound `display_preview.token`, cache hit and `not_modified`. An in-memory LRU holds at most 32 previews / 32 MiB, shared across leased work. Source hashes/path boundaries and fresh metadata are still checked before cache use. Disk caching is off unless explicitly configured below. Exact native crop proof (`preview_sha256`) is separate from display hash/token and verified again on apply.

To opt in across CLI/MCP restarts, start with `--allow-writes` and set `BDM_AGENT_PREVIEW_DISK_MIB=256` (0–2048 MiB per project, default 0). Read-only mode or zero RAM cache disables this tier. Keep the project root private. The directory `.bdm-preview-v1` directly below that root must be separate from the managed library; it holds **unencrypted image derivatives**, including requested originals/tiles, and is not a backup. Never share it. It may outlive a source deletion; with all BDM instances stopped the operator may discard the entire dedicated cache directory. Existing non-cache directories, lack of write permission or cache errors degrade to normal rendering.

The disk tier keeps up to 256 recent views by file modification time (touched on disk hits; limits applied at admission), at most 20 MiB per entry, using one staging file and bounded lock stripes. The key includes source and edit revision, SHA, native region, display format, edge, JPEG quality and encoder version. It never supplies native crop evidence. Each display response exposes `cache_tier` (`render`, `memory`, `disk`) and `cache_stats` (instance totals for renders, memory/disk hits, successful/skipped disk writes). Integrity checks still read source bytes even for hits. These counts are unrelated to model prompt caches. Only request the size needed: e.g. 384, 768, 1024, 1536, 2048 or a separate detail tile.

Supply `known_preview_token` only when the client retains and has actually inspected that exact full preview. A repeat full-current view under an already-viewed lease may return `not_modified:true` without an image block. Omit the token to fetch pixels again. A new lease, changed current SHA, original/detail tile and crop preview always send an image. Cropping clears the inspection receipt; the saved current image must be delivered/seen again. Cache hits alone are never inspection evidence.

MCP uses image content blocks with the actual MIME type, not Base64 in a text field. CLI writes only to an explicit unused absolute `--output` path: `.png` by default or `.jpg`/`.jpeg` with `format:"jpeg"`. JSON includes `image_file` and `image_mime_type`. A path/hash alone is not inspection; the calling Agent must open that file.

## A durable batch

Pass a JSON file with `--input ABS_FILE` or stdin with `--input -`. CLI image operations additionally require an unused absolute `--output IMAGE` path: actually inspect that file before submitting a visual judgment. Files cannot be silently overwritten. MCP delivers the display image directly.

Example `job_plan` / `job_submit` input:

```json
{
  "request_id": "curate-my-collection-001",
  "mode": "curate",
  "collection_id": 123,
  "outputs": ["caption", "tags", "regions"],
  "overwrite": false
}
```

**集合范围（BDM-01）**：先用 `collections`（MCP `bdm_collections`）按名称子串查找，核对返回的 `provider`、`kind` 和 `id`。上例中的 123 要替换为该图库中的实际 ID。`list`、`job_plan`、`job_submit`、`import_local` 共用同一查询规则：

- 首选 `collection_id`（正整数），不存在时返回 `collection_not_found`，绝不退回全库。
- 旧参数 `collection` 仍支持唯一的精确名称。多个图源或类别重名时返回 `ambiguous_collection`，不合并范围、不选择第一项。找不到名称时，列表为空，任务拒绝，仅导入可以新建查询集合。规范化后与已有集合冲突时，改用 ID。
- `job_plan` 的 `plan_sha256` 包含解析后的集合 ID，两个集合即便成员相同也不能交叉复用预览。升级前尚未提交的按名称预览请重新生成。已提交的相同请求仍按原回执重放。
- 仅指现有图库集合，不是跨图库标识，也不是新增的训练数据集 ID；不修改数据库结构。桌面任务看板读取同一个任务快照，不按名称再次扩展范围。

Use exactly one of `media_ids`, `collection_id` or `collection`. A submission snapshots 1–10,000 IDs, image hashes and annotation revisions. Modes are `curate`, `annotate`, `bucket`, `export`; each remains independently usable. `job_plan` has no effects and returns `plan_sha256` plus at most 16 preview items by default (`include_items:true` explicitly requests the full snapshot). Optionally pass it as `expected_plan_sha256` on submit to detect changes between preview and submission. Submission retries use the same request ID and the exact original input; a changed input requires a new request ID. Replays retain the original scope, including after the job itself edits images or text.

1. Submit once. A running daemon performs local preflight; otherwise call `jobs_tick`. Already-complete requested outputs are skipped in normal annotation continuation. Original image files are verified before work is offered.
2. `work_claim` with `{"owner":"actual-client-name","job_id":123,"limit":4}` returns up to 16 independent work items. Each includes `work_id`, `lease_token`, `generation`, `expected_sha256`, `stage` and expiration. Treat tokens as local credentials, not captions or logs.
3. Use `work_view` on each full current image. Follow `next.tool` / `next.operation` through `work_assess`, `work_preview`, `work_apply`, `work_view`, final `work_assess` and `work_annotate` as applicable. Prefer typed MCP tools, whose complete arguments are already in `tools/list`. Older clients may retain `bdm_agent` and call `describe` once for an unfamiliar payload.
4. Every work call carries its work ID, token and generation. Writes also carry a unique `request_id`, the inspected `expected_sha256`, and a `payload` matching the corresponding standalone schema **without** media ID/hash. The server owns media identity, stage, overwrite policy and final-assessment requirements. A view of the original or a small tile does not replace seeing the full current image.

Example write envelope:

```json
{
  "work_id": 456,
  "lease_token": "TOKEN_FROM_CLAIM",
  "generation": 1,
  "expected_sha256": "HASH_FROM_VIEW",
  "request_id": "annotation-456-001",
  "payload": {
    "caption": "Factual English visual prose without identity names.",
    "tags": ["solo"],
    "text_regions": [],
    "visual_regions": [],
    "special_elements": [],
    "reason": "Observed the final current pixels",
    "model": "actual-client-model-or-unknown"
  }
}
```

Empty region arrays assert an actual inspection found no such elements; do not fabricate an empty inspection. Identity formatting, variant merging and artist-first prefixes remain local. Raw source data is immutable. Regions-only jobs may save regions without touching existing training TXT. Corrections may omit fields already saved in earlier calls; completion is checked against persisted outputs, not just the latest response.

Full curation routes preliminary crop candidates through a preview before a final decision. Applying a crop clears the full-image inspection receipt; the new saved PNG must be viewed again before final assessment. Final KEEP is required before full-curation annotation. Rejection enters the human review queue and never directly deletes image files. Ordinary confirmed desktop rejection now uses reversible quarantine; separate legacy destructive actions are not part of this path.

## Desktop and Agent synchronization

Point the desktop and BDM MCP/CLI at the same catalog and library. A read-only
SQLite observer checks committed changes about once per second. A changed
`data_version` triggers a page of up to 256 persisted invalidations, not a
library reload. IDs are deduplicated within the page and used for indexed
reads of only affected media, current text, collection rows or tasks. An idle
observer skips these reads. Ordinary metadata updates never trigger a full
file-existence sweep; original presence checks run independently and increment
by path change. Reads and rolled-back writes do not generate invalidations.
The desktop defers replay while an editor owns unsaved input. A lost event
window requires a full projection; a replaced catalog file requires explicitly
reopening it. Do not replace a live SQLite file in place. A catalog's initial
projection still retains its media metadata in memory.

Every Agent operation opens a fresh catalog connection, so its next view/list
reads native changes without restarting MCP. Image-hash, annotation-revision and
lease checks continue to reject stale writes. This synchronization applies to
one shared local catalog; separate catalogs on other machines still require the
explicit ModelScope transfer/catalog synchronization operations.

### Resumable local invalidations (v1)

Use CLI `changes`, typed MCP `bdm_changes`, or `bdm_agent` operation `changes` for
one read-only page. CLI `watch` streams those same pages as JSON Lines. The
optional input file contains e.g. `{"after":42,"limit":64}` (exclusive event ID,
default 0; page size 1–256, default 64). Existing v7 catalogs without the feed
need one authorized initialization via the desktop or `init --allow-writes`.

```text
bdm changes --catalog ABS_DB --project-root ABS_DIR --library-root ABS_DIR
bdm watch --catalog ABS_DB --project-root ABS_DIR --library-root ABS_DIR --input cursor.json
```

Each page has `head`, `next_cursor`, `snapshot_required`, and `events` in ascending
`id` order. Each event gives a `topic`, `entity_id`, and `operation`, not an
authoritative object or a command to apply. Re-query relevant media, source,
membership, annotation, quality, review, collection, tag rules, download or job
state (including handoff/work). Coalesce repeated invalidations as needed.
Deduplicate by event ID per catalog; save `next_cursor` **only after** processing
the page, and use it as `after` on reconnect. If behind `head`, read again.

The feed retains 8,192–8,255 recent invalidations once full. A missing range
or cursor ahead of the feed sets `snapshot_required`; watch prints this page
and exits with code 2. On first sync or a gap, take the returned `head` **before**
reloading full state, then resume from that head. Repeat if the window rolled
over during reload. Always restart and rebuild on catalog replacement, restore
or switch, even at the same path: event IDs alone cannot identify a catalog.

Watch emits an initial page even when empty, drains backlog immediately, then
checks a connection-local revision every 500 ms and sends a page at least every
30 seconds while idle. It finishes each read transaction before writing stdout.
Slow readers may fall outside the replay window but cannot hold up the writer.
This is local observation, not a remote listener or an exhaustive audit log.

## Lease, failure and recovery rules

- Default lease TTL is 600 seconds, configurable 30–1800 on claim. `work_heartbeat` renews it; `work_release` releases it. Expiration, pause and cancel fence old tokens/generations. Standalone mutation tools cannot bypass an active work lease.
- `job_control` uses `job_id` and action `pause`, `resume`, `retry`, `cancel`. Pause fences idle work immediately; a write already committing may finish. Cancel prevents subsequent stages and cannot be resumed. Resume never replays an already-completed effect.
- A repeated write with the same request ID/payload returns its original receipt, including validation errors. Change the request ID for a corrected payload. Another lease cannot obtain that receipt using a guessed request ID.
- Detected image or annotation/sidecar changes produce a conflict and preserve newer data, including when overwrite was authorized at submission. Inspect current data and submit a fresh plan when the snapshot is obsolete. Protected stale annotations are deferred rather than counted as newly generated success.
- The implementation journals intent before a write. If the process dies between the effect and acknowledgment, `recovery_required` blocks automatic retry: inspect current images/TXT and receipts, then submit a reviewed new plan. This is deliberately conservative; it is **not** an exactly-once filesystem transaction or an automated repair engine.
- Finished/failed/deferred jobs leave the dashboard progress area; `jobs_list` and `job_status` retain their history and retry information. `job_status` pages work via `after_id` / `limit` (default 64, maximum 128), returns full stage counts and compact per-item results, and includes the full immutable scope only with `include_plan:true`. Interrupted local workers have a five-minute renewable deadline. No completed image or existing TXT is rolled back just because its parent job paused.

## Buckets and exports

`bucket_plan` accepts `media_id` and returns candidates for the existing ratios only. It chooses among 768/1024/1536/2048 using native area and checks actual `BucketManager(no_upscale=True, reso_steps=32)` geometry. It does not automatically force 1024. The Agent still chooses composition after seeing the image.

With capability `composition_geometry`, after full inspection and **before** marking a crop candidate, optionally supply the observed composition to CLI `bucket_plan` or MCP `bdm_agent(operation="bucket_plan",input=...)`. Use the current view SHA, not a display token:

```json
{"media_id":123,"expected_sha256":"CURRENT_SHA256","composition":{
  "protected_regions":[[110,100,440,780],[620,140,890,720]],
  "removed_regions":[[0,960,1000,1000]]
}}
```

Boxes are normalized current-image xyxy. Protect every subject, margin, prop, gesture, semantic text and intentional negative space that must survive. Describe only genuinely dispensable regions the operator may trim. All declared removals must be completely outside the final selection. The original `choices` remain unchanged. `composition_plan` checks 17 presets on a bounded set of centered and edge-trimmed windows. It can suggest no crop, a single maximum-area proposal or a second materially different proposal when the protected envelope becomes more centered. This is not an exhaustive search or visual score. Do not force centering against gaze or intended composition.

Use just the suggested `ratio` and `bbox_1000_xyxy` with those same `composition` observations and your own reason/model in the existing `work_preview` payload. The query never creates preview evidence or permits applying a suggestion. Compare the actual previews against original pixels and use the existing durable apply/reinspection or `not_improved` path.

Leased crop previews include the exact native-pixel selection, recommended tier and trainer resize geometry. Any extra trim needed to avoid a subsequent Kohya edge crop is shown **before** apply. Apply saves that exact selection as native-pixel PNG, preserves the complete original and never downsamples the stored image. If this trim harms the expression, keep the original and report `not_improved` after inspecting a preview. `training_resize_required=true` means the trainer will resize for that tier; no-upscale does not mean no downscale. The guarantee applies to the reported tier and no-upscale/32 settings, not every possible training configuration. Legacy crop/restore records retain their earlier geometry semantics.

The Rust geometry is tested against 44 outputs generated from the user's local `sd-scripts/library/dataset.py`; the fixture records its SHA-256. Native flat export remains the default: source-sized current PNG and existing selected TXT, with managed ownership checks and a single dataset annotation index. Export mode additionally requires absolute `destination` and `text_kind` (`caption`/`tags`). Explicit `export_layout:"multi-resolution"` opts into the existing separate-resolution export; it does not replace flat export or resize the library original. Export the whole selected batch once, not one new export/index per image.

## Downloads and standalone dedup

`download_submit` accepts a unique `request_id`, an existing `collection_id`, `source` (`automatic`/`danbooru`/`safebooru`/`gelbooru`), and `minimum_short_side` (default 800). `safedanbooru` is an alias for `safebooru`: the fixed `safebooru.donmai.us` General-only entry, sharing Danbooru's IDs and account, with no source fallback. It queues the desktop ingestion use case; only daemon execution or `jobs_tick` starts network requests. Source credentials stay in the native credential store with the same portable/global account scope as the desktop. `download_status` and `download_control` use `download_id`; controls support pause/resume/retry with saved cursors and failed items, including the persisted safe-entry mode. Desktop controls route these managed downloads through the same queue.

For a completed single-source Booru download, `download_refresh` queues one incremental run for newer post IDs only. See [explicit incremental refresh](features/INGEST_JOB_STATE.md#explicit-incremental-refresh) for the exact scope, cursor and retry rules. Use [scheduled refresh](features/INGEST_JOB_STATE.md#scheduled-refresh-opt-in) only with a deliberate local daemon opt-in.

For Pixiv, call `bdm_download` with `operation: "download_pixiv_submit"` and `input: {"request_id":"pixiv-first-batch","user_id":87610448,"max_works":3}`. The numeric ID comes from `/users/<id>`. The first submission verifies the public profile and creates the artist collection. `max_works` optionally limits the newest artwork entries, including all eligible pages within each work. The queue downloads publicly accessible all-ages still originals and applies the usual size, dimension, and integrity checks. Monitor with `download_status` and process the returned `collection_id` through the ordinary annotation tools. Upgrade an older headless catalog with `bdm init --allow-writes` and the same catalog/project/library arguments while the old server is stopped. Schema v7 retains existing source IDs and adds a Pixiv namespace.

`bdm_scan_duplicates` / `bdm_resolve_pair` remain standalone MCP tools. DINO/pHash inference runs outside the media mutation lock; current hashes are revalidated before a short feature/candidate commit. Scans never auto-delete images. Pair decisions still require viewing both images in the same MCP session and use the existing final human deletion queue. The durable curation job does not yet schedule visual duplicate-pair work itself.

## Validation boundaries

Tests use temporary catalogs/images, verify cross-client continuation, lease fencing, stale/manual-text conflicts, idempotent writes, crop-first ordering, native PNG geometry, regions-only saves, download queue semantics, CLI JSON behavior and unchanged desktop workflows. They do not invoke a paid model, download a user's gallery or alter the real dataset. Windows CI builds and publishes both executables.

## Visual crop proposals and retained element boxes

Agent crop calls require one of policy.crop_ratios, a visually chosen bbox and a composition-specific reason after full-image inspection. The preset planner keeps nominal aspect error within 2% on the 32-pixel grid. Previews return the exact native selection and preview_sha256; durable apply must echo the same bbox/ratio/hash. A changed ratio or altered proposal needs a new inspected preview. Pure native-image alignment in a bulk loop is not an Agent visual crop plan.

Final KEEP reports retained_elements (text, watermark, sticker, overlay, logo, signature; [] only after actual inspection). Full-curation annotation validates matching BBox kinds before writing text. Plans with retained elements must include regions output. OCR uses text_regions; non-text watermarks/logos/signatures now also have visual_regions kinds. All boxes refer to the final current image SHA. The desktop More menu can display these boxes without changing image pixels and suppresses stale-SHA boxes and boxes over a different edit preview.

Prefer cropping a safely removable edge watermark. If removing embedded typography or a large watermark damages the subject or composition, retain the artwork and label each occurrence. The server validates proof/geometry/schema consistency; the external Agent remains responsible for seeing every occurrence and judging composition. The project Skill documents the exact decision rules; no hosted vision calls or image edits are automatically performed by installing this update.

## Annotation completeness

Image inspection returns `tag_vocabulary.baseline_tags` for comparison, not mandatory verbatim retention. Unchanged-image baselines include locally accepted ordinary source/current tags; edited-image baselines use outputs bound to current image/content hashes. Quality/admin terms, canonical duplicates and local identities are excluded. The Agent may remove redundant concepts and broader terms fully covered by retained specific ones while preserving independent visual details. The service blocks an abnormal reduction of at least 5 canonical baseline terms AND at least 30% of the baseline before any output is written (`tag_coverage_incomplete`). Padding with unrelated terms, reasons and overwrite flags do not bypass it. Allowed saves include exact `tag_changes` in their receipt and audit so the Agent can review lost concepts without another tool call. This numeric safeguard does not establish semantic redundancy; large valid simplifications require review rather than blind restoration. Stale pre-edit source tags are not mandatory on new pixels. No hidden auto-merge is performed.

Caption instructions require coverage of all important visible subjects, clothing/actions, scene/composition, light/color/rendering and text/compound regions, without a word-count target. Region coordinates remain structured metadata. File/schema validation does not certify semantic completeness. These checks reuse the existing view/save calls.

## Local character prefix repair

Artist downloads persist `StoredMedia.artist_scope` from the actual selected artist collection. Artist identity formatting, review/copy, API/MCP annotation and fresh export use those explicit targets; unrelated source artist tags do not create extra cards or training identities. An explicit download of the same bytes for another artist adds that actual target, including across providers. Character/query imports retain source-driven artist discovery while no artist target is selected. Original source artist metadata and raw TXT are immutable. Startup backfill uses recorded successful/reused artist-download outcomes, not inferred membership in auto-discovered cards; only empty automatic extra cards are cleaned up. The scope also participates in leased annotation revisions.

Explicit local `TagRules.excluded_artists` corrections suppress known incorrect source artist tags in normalized identities, review/export output and MCP artist metadata. Automatic source collection discovery/attachment respects the same exclusions. Original source records and raw TXT remain unchanged; numerical spelling alone never makes an artist invalid. The existing bounded identity repair also removes excluded leading artist tokens while preserving visual prose and unrelated identities.

Artist/character identities remain local. Confirmed base→variant relations apply to caption prefixes, optimized tags, copy/display, new writes and new exports; verified ancestor chains also work when an intermediate tag is absent. A base by itself and unrelated characters are retained. Relationships are never inferred from similar spelling or co-occurrence alone.

`character_repair` accepts explicit `media_ids` (1–64) and defaults to `apply:false` preview. With `apply:true` and `--allow-writes`, it repairs current caption/tag outputs under existing verified rules, preserves description-body bytes and reviewed/state/provenance flags, and records an audit event. It does not add character relationships, invoke a model, edit images or raw source data, or overwrite sidecars that differ from their recorded content. Active work leases block repair. Existing exported TXT preservation remains unchanged.

## Tag pipeline and compact batch scans

Use these typed MCP tools with direct arguments. The service operations are `pipeline`, `quality_scan` and `aesthetic_scan`. Discover them in policy.capabilities. Existing work leases and crop proof requirements still apply.

| Tool | Example | Scope |
| --- | --- | --- |
| bdm_pipeline | `{"action":"submit","query":"blue_archive","request_id":"batch-001"}` | Download a tag once. Repeating an identical request returns the original download ID. |
| bdm_pipeline | `{"action":"status","download_id":42}` | Counts only. Include after_id=0 for 24 screening rows, then use next_after_id. |
| bdm_pipeline | `{"action":"advance","download_id":42}` | Without a daemon, advance only this download or its curation preflight. Long download and dedup steps may outlast an MCP client timeout. Check status before retrying. |
| bdm_quality_scan | `{"media_ids":[7,9]}` | 1–64 local images, integrity, existing duplicate and rejection flags, short side, contrast and exact exclusion tags. No DINO run here. |
| bdm_aesthetic_scan | `{"media_ids":[7,9],"illustration_minimum":7}` | 1–20 images, local gates then cached results. allow_google_upload=true 只是意向，不授予外发权限。 |

### 复用筛选阈值（v1）

`bdm_pipeline` / CLI `bdm pipeline ... --input request.json` 共用同一输入。只读预检 `{"action":"preview_recipe"}` 返回默认值；自定义时传 `{"action":"preview_recipe","recipe":{"version":1,"minimum_short_side":1024,"illustration_minimum":8.5}}`。本地保存其 `recipe` 对象即可命名、复制、修改和导入。预检既不登记下载也不调用模型。

正式运行时另行明确范围，例如 `{"action":"submit","query":"blue_archive","request_id":"batch-002","recipe":{"version":1,"minimum_short_side":1024,"illustration_minimum":8.5}}`。CLI 提交需要 `--allow-writes`。短边取 1–16384，美学阈值 0–10。状态查询返回提交时冻结的 `recipe`，重启后用原 `download_id` 继续。旧版顶层阈值和既有任务仍可用；不能同时给出两套阈值。配方不携带查询范围、上传权限、预算或覆盖已有标注的授权，导出也不会复制这些字段。此接口不是通用工作流编辑器，不修改内置八项排除规则。

Pipeline preparation selects new imported records bound to the download, provider, post and collection, up to 10000. It excludes earlier collection members and linked duplicates. For multiple imports it runs non-deleting agent-dedup over the new batch. Missing model or incomplete scans block preparation. Only passing IDs enter a protected curate job. The default score threshold is 7, default short side 800. No automatic crop, annotation overwrite, deletion or export. Job completion can include deferred results.

By default the Agent screens actual pixels during triage. 流水线申请外发仍需同时声明 allow_google_upload=true 与 max_uploads (1–10000)，但本身不构成授权。 The executing process needs GEMINI_API_KEY. The budget reserves attempts before transmission and includes failed attempts. Over-budget cache misses are held. Cached decisions use the image SHA and model/rubric revision, independent of the score threshold. The desktop session cache remains separate. Use action=retry only after resolving a preparation failure. Download control and job control remain separate. Check the supplied screened_score on work_next, inspect pixels, and submit normal screening/assessment fields. Do not charge for the same score twice.

### Continuous review and retry boundaries

When policy advertises `finish_next`, a client continuing the same job can put `next_owner` in the usual work_finish payload alongside assessment and annotation. Omit it for a final single image. The ordinary finish result describes the previous item. Only a terminal, successful finish with a scoped job ID may request one subsequent lease. The server derives the claim request from the completed work ID, generation and request ID. An exact retry revalidates the same claim. Changing the payload conflicts with the receipt.

- `next_item_status=ready` means inspect the attached next image, then use `next_item.work` and its current SHA. Do not request another item.
- `empty` means no immediately available work. Check job_status before making a fresh claim.
- `error` preserves the earlier save. Inspect next_item for lease or view errors. The composite never persists pixels in the write receipt.

A screening tick handles up to 64 local decisions or cache hits, yielding after a network attempt. Pipeline status includes held and remaining counts, max_uploads, uploads_remaining and unconfirmed_upload. Before a Google call the service records an intent and reserves the attempt together. A matching cached result resolves an interruption. If the result is unknown, inspect billing before explicitly retrying the failed stage. Retry acknowledges the outstanding intent and does not replenish the budget. Standalone scans are separate from pipeline budgets.


## BDM-04：v3 增量契约和兼容边界

### 同一任务的三个入口

已有 `bdm-agent-v3` 协议、操作名、退出码、`code`、`state`、`counts`、`items` 和分页字段不变。新增字段可忽略；严格拒绝未知输出字段的客户端应先升级解析器。下面以已有合成任务 17 为例，实际 ID 取提交回执：

- 桌面任务板使用 `monitor::read(path, Some(-17))` 读取独立任务；暂停和恢复调用 `jobs::control_id`，下载走 `jobs::control_download`。无需人工直接写表。
- CLI：`bdm job_status --catalog ABS_DB --project-root ABS_PROJECT --library-root ABS_LIBRARY --input -`，标准输入 `{"job_id":17}`。失败仍退出 2；命令行参数错误沿用嵌套 `error.code=cli_error`。
- MCP：工具 `bdm_job`，参数 `{"operation":"job_status","input":{"job_id":17}}`，首个文本内容为同一服务 JSON。任务控制将 operation 改为 `job_control`，input 增加 `"action":"pause"`；需要可写服务。

`job_status` 页和聚合计数来自同一 SQLite 读快照。新增 `progress` 含 `job_id,state,processed,total`，即使分页也统计整个任务；processed 包括成功、复核、延后、失败、待恢复和取消，**不等于成功数**。提交和控制与 `agent_job_event` 同事务；旧提交回放只返回原 ID 时请查状态。桌面按持久化修订号重新读，不承诺实时网络订阅。

运行或暂停的任务可暂停、取消；仅暂停态可恢复。仅失败态可重试且不能包含结果不明的写入；取消不会改写已完成或待核验工作。下载暂停按队列/运行态进入 paused/pausing，原有 paused、failed、deferred 的 resume/retry 保留。未知未来状态不接受控制动作。

服务错误保留原 v3 `code`；新增 `error_kind` 用于区分 `disk_full`、`database_busy`、`authentication`、`permission_denied`、`network`、`timeout`、`rate_limited`、`conflict` 等。仅在实际适配器保留错误类型时细分，普通存储错误不能据此推断空间耗尽。未经验证的诊断文本不解析为操作指令，不回显无效路径、未知参数或原始反序列化输入。历史错误和第三方框架日志不由此自动清理。

### 受管来源和外发

1. `AgentService::google_screen_scope` 仅供本地宿主读取确切图库、受管目录、媒体 ID、当前 SHA-256、流水线 ID（或独立任务）及所有来源的 provider/post_id。预览与消费许可各使用一个 SQLite 读快照复核媒体与全部来源，复用 `source_binding` 的图源键校验。主来源必须与原始记录一致；每条来源都必须显式声明平台、与关联键及原图 MD5、长度和尺寸一致、未标为删除且可定位作品和页面。宿主还绑定目录中记录的原件身份（SHA-256 和字节数），不以 MD5 作为许可依据；裁剪后若原件身份已不可追溯，不能批准新外发。来源不明、旧记录只有隐式默认平台、来源超过 256 条或其元数据合计超过 8 MiB 均不允许新外发，不影响本地查看。
2. 宿主必须核对每个来源的用途限制、目标 Google 美学筛选及费用，取得用户批准后才能调用 `with_google_screen_approval` 绑定单图和进程内单调时钟的有效期。它不是 CLI 参数或 MCP 工具。**当前 CLI/MCP 无可信签发界面**，仅传布尔值或密钥不会启动新上传。需要审批准入的工作流等待宿主接线。
3. 每次缓存未命中、且在预算内，重新核对范围；许可供所有服务克隆合计使用一次，失败也不自动重放。来源按稳定键排序，并在进程内绑定完整来源元数据的 SHA-256 修订摘要，不向调用端返回原始元数据。即使来源 ID 不变，元数据刷新后也须重新复核。无有效许可时，在读密钥、占用预算、创建上传意图和发出请求之前拒绝；本地筛选、缓存命中仍可用。旧批准不能推广到云备份、训练、再分发、其他图源、图片或其他服务。
4. 这里不替代完整 L4 策略、来源授权证明、桌面其他独立外发路径或历史魔搭备份复核。未作真实收费请求。来源专项验证：`cargo test --locked -p bdm-infrastructure --lib -- agent::source_use ingest::source_identity`；其他验证：`cargo test --locked -p bdm-infrastructure --lib agent::`、`cargo test --locked -p bdm-agent --test cli`。使用临时库与合成图，不连接生产图库。

## Explicit gallery Caption handoff

In the ordinary local image gallery, select **1–32 explicit images**, choose
**委托补 Caption**, review the count and scope, then **确认创建本地任务**. Opening
the preview or returning to the gallery creates no job. Confirmation creates
the existing `annotate` job with *only* Caption and `overwrite:false`, and
pins that job in the Agent workbench. It does not run a worker, call a model,
send images, export or start a download. An already connected worker can pick
up the job normally. Use `job_status` or typed MCP `bdm_job` to inspect it.
A changed catalog, selection, image or annotation requires a new inspection;
reconfirming the identical plan returns the same job. A pending image
replacement is never replayed as a side effect. This command is not enabled
in received galleries or the virtual dataset panel: dataset-scoped text is
not authorized as global gallery text.

## Desktop / Agent curation handoff

A running curation job has one active turn, `agent` by default or `human`. The task monitor controls “我来继续” and “交给 Agent” use the same job state as `bdm_job` with `operation: job_control` and `action: handoff_human` / `handoff_agent`. Use a handoff only when the user authorizes that transfer. The handoff blocks new claims immediately, waits for existing writes and bridge receipts, and preserves the batch, image revisions, completed work, and budget. `job_status.handoff` identifies the current turn. While `handoff_pending` is present, wait for the transfer to finish. An Agent must not claim or create a duplicate job during transfer or while the human has the turn.

Manual takeover prevents new automatic writes by default, including replies still in transit. Record the provider receipt even when the write was blocked. Only when the user explicitly asks to save already dispatched replies before taking over, send `finish_inflight: true` with `handoff_human`. It permits those requests to finish against their original live work and generation. This choice does not authorize additional calls. Pausing cancels a pending transfer.

The first desktop slice can claim and actually view initial or post-crop review images, then explicitly approve unchanged pixels for annotation when no further crop or retained-element boxes are needed. The same assessment validator applies (including the configured illustration threshold). Returning the task to the Agent resumes from annotation, with a fresh inspection on the new lease, not a second initial review. Desktop crop/annotation controls outside this handoff screen do not yet count as queue steps. Upgrade desktop and MCP together before testing on one catalog.

V6.1 records the latest accepted leased step at `job_status.items[].result.checkpoint`
and in the original successful `work_*` reply. The desktop shows it on the same
image card as “已登记”. Its `work_id`, `generation`, `actor` and **completed step**
`stage` describe the last receipt, not ownership, permission, current stage, or
success of the whole job. Read the separate current stage and `handoff` before
continuing. No checkpoint is fabricated for older work, a failure, or an
unconfirmed effect; an earlier confirmed checkpoint may remain. Do not use it
to overwrite human annotations or replay uncertain writes. After a reconnect,
use normal scoped claim/view; the old desktop draft is disabled if generation
has changed, even when the new owner has the same media and stage.

For an isolated Linux smoke test, set `BDM_SAFEBOORU_TEST_IMAGE` to an absolute path to one static General-rated PNG/JPEG with short side at least 800, then run the ignored `safebooru_linux_curation_handoff` test. The test imports the file into a disposable catalog and writes a synthetic caption; it does not call a model or contact backup services. It does not establish live BDM provider ingestion or human GUI input.

## BDM Next：外部视觉宿主、租约上限与计量

需要在同一个本地宿主会话连续收取单图、返回真实模型执行结果时，见 [vision-run 双向管道](integrations/VISION_RUN.md)。原有 MCP 与逐条 CLI 仍可独立使用。

在 `job_plan` / `job_submit` 的 `curate` 或 `annotate` 请求中可以加入以下字段（示例型号并不表示运行环境实际具有这些模型）：

```json
{
  "vision_agent": {
    "preferred_model": "Hydrogen",
    "models": {"caption": "host:caption"},
    "fallback_model": "Luna",
    "automatic_fallback": true,
    "available_models": ["Luna", "host:caption"],
    "prompt_versions": {"caption": "v2"},
    "max_in_flight": 2
  }
}
```

- 该配置进入计划摘要和持久化任务选项。显式传入 `vision_agent: {}` 默认每任务最多同时持有 2 张 Agent 图片租约（范围 1–16）；跨 CLI/MCP 客户端在原领取事务内执行，批量领取可能少于请求值。不传该配置保留 v3 的领取限制。它不是全进程图片解码或网络并发限制。精细分析首选 `work_next`，一次只交付一张图；批量领取也要逐张查看。
- 完整当前图的 `work_view`、`work_next`、`work_apply_view` 返回 `vision_context`。从 `policy.instructions` 读取稳定 UTF-8 前缀（SHA-256 见 `vision_agent.prefix_sha256`），动态参数、元数据、图像和任务在后。不同图片应隔离内容，不能用缓存判断跳过实际检查。每个任务的 `analysis_seed` 包含协议、策略、阶段、对应 Prompt 版本、图片 ID、当前 SHA、裁剪信息和必要的标注修订等。宿主仍须自行验证其他输入、模型版本及缓存能力。没有自动复用旧结论。
- 模型以宿主实际 ID 配置。默认优先 Hydrogen；`available_models` 只能填写宿主已确认的可用 ID（最多 32 个），未提供时状态为 `unverified`。只有显式允许且候选模型确实在声明列表中才建议自动回退。不可用时为 `unavailable`。宿主仍要复核实际可用性和许可。各项均为路由提示，不代表已执行、不增加处理范围、不会发起上传、也不改变 Google 的逐图授权。
- `models` 与 `prompt_versions` 可按 `screening`、`aesthetic`、`watermark`、`crop`、`tags`、`caption`、`bbox`、`review` 配置。预留的 `variation` 不创建双图任务。仅填非敏感标识符，禁止密钥、用户数据或 Prompt 正文。
- 确有宿主计量时，可在 `work_assess`、`work_annotate`、`work_apply` 的业务 payload 内加入例如 `"host_usage":{"task":"caption","model_version":"v1","input_tokens":1000,"cached_input_tokens":512,"elapsed_ms":900}`。任务类型必须符合当前阶段与请求目标，`model` 是实际执行型号，型号和版本必填；输入、输出 token 数、耗时与费用未知则省略，不支持缓存统计时省略 `cached_input_tokens`，不可用展示预览命中数代替。复合操作填在对应子 payload 内，同一次推理仅报告一次。实际模型及版本进入成功回执的 `analysis_key`。回执不会自动触发重试、收费或缓存写回。
- `job_status` 指定 `include_usage:true` 才聚合此任务的成功写入回执，重放与复合父回执不重复计入。命中率为 `cached_input_tokens > 0` 的报告数除以报告缓存计量的数量；没有分母时为 `null`，不代表全量计费审计或已验证的模型执行。测试：`cargo test --locked -p bdm-infrastructure --lib agent::vision::`，使用本地合成图和合成计量，不调用模型。

复现领取查询基准：`cargo test --locked -p bdm-infrastructure --lib agent::vision::tests::benchmark_claim_selector -- --ignored --nocapture`。它在临时内存 SQLite 中创建 100 个合成任务、100 万条工作记录（99 万条已完成，末批首张已有租约），比较基准提交与当前实现对同一个下一条记录的选择。各运行 9 次、输出中位纳秒，分别检查有无 job_id 两种情况。只度量 SQL 选取，不代表图片处理、整次领取、真实图库或 Windows 资源消耗。指定 job_id 时必须为正整数，错误类型不再扩大为整队列领取。

### Local sidecar reads for annotation plans

`job_plan`, new job submission and the Agent's protected-text checks compare the
exact bytes of ordinary Caption and Tag sidecars. Missing and empty are distinct.
A sidecar over 65,536 bytes returns `sidecar_too_large`; no prefix is accepted,
no new job is created for that selection, and no text is replaced by this
check. Existing successful submission receipts still replay their original job.
For compatible shorter files the revision bytes and digest are unchanged.

The cap is per opened file: at most 65,537 stream bytes can be consumed
(including the overflow probe), sequentially, for each of two sidecars per
image per plan pass. The existing CLI/MCP scope cap remains 10,000 images.
This is not a whole-command I/O quota, an SQLite-metadata bound, a limit on
all image reads, or a guarantee about storage latency.

### stdio MCP overload

Each stdio server allows two ordinary blocking calls and reserves two separate
slots for lease heartbeat, release and job control. The limit is shared by
server clones and covers image reply encoding. A full lane returns
`error.code = "server_busy"` and `retryable = true` before opening a catalog or
starting the request. Apply backoff and normally use the original request ID
for retried idempotent mutations. Disconnecting a caller does not release its
slot before the underlying blocking call finishes. These limits do not replace
persistent job leases and do not cap separate CLI, GUI, or daemon processes.

### 本地 Agent 资源配置

启动前设置 `BDM_AGENT_RESOURCE_PROFILE`。不设则保持均衡模式。由同一个有效配置驱动 MCP 阻塞任务准入和编码预览 LRU：

| 配置 | MCP 普通任务槽（含图片处理） | Agent 编码预览缓存 |
| --- | ---: | ---: |
| `eco` | 1 | 16 MiB |
| `balanced`（默认） | 2 | 32 MiB |
| `performance` | 3 | 64 MiB |

可用 `BDM_AGENT_WORK_SLOTS`（1–4）与 `BDM_AGENT_PREVIEW_CACHE_MIB`（0–64，0 不留缓存）单独覆盖。最多保留 32 个预览；缓存预算仅统计缓存保留的编码字节，不算响应持有的图、Base64、解码缓冲或整个进程的内存。设置不改变输出像素、图像准入规则或独立的两个控制槽；非法配置在 CLI/MCP 打开目录前拒绝，不回显原值。配置仅在启动时读取。

示例（PowerShell，应与启动命令处于同一环境）：

```powershell
$env:BDM_AGENT_RESOURCE_PROFILE = 'eco'
$env:BDM_AGENT_PREVIEW_CACHE_MIB = '16'
bdm.exe mcp-serve --catalog ABS_DB --project-root ABS_DIR --library-root ABS_DIR
```

`bdm policy` / `bdm_policy` 返回当前配置和实际上限。一个 stdio 实例的所有 MCP 请求共享其工作槽；它不是全机、跨进程、跨图库的限额，也不对 Python/DINO 内部线程、GUI 缩略图缓存、后台下载并发或外部模型执行量作承诺。未实施系统级软内存限制或动态 CPU 调速。现有下载策略/授权、租约和视觉宿主授权保持不变。
