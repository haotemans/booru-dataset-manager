# Ingestion job state and retry contract

## Job states

`QUEUED → DISCOVERING → FETCHING_METADATA → DIMENSION_GATE → DOWNLOADING → VALIDATING_FILE → HASHING → EXACT_DEDUP_CHECK → IMPORTING → EMBEDDING_PENDING | EMBEDDING → SIMILARITY_SEARCH → REVIEW_REQUIRED | IDENTITY_ASSIGNED → COMPLETED`.

Terminal alternatives: `SKIPPED`, `FAILED_RETRYABLE`, `FAILED_PERMANENT`, `CANCELLED`. Persist stage, attempt count, last error code, retry-after time, source cursor and progress counters. A crash must not make a completed media import appear as a fresh unrelated item.

## Retry classes

- Retryable: transient network failure, provider 429/5xx, temporary disk busy, remote service timeout, transient model runtime failure.
- Permanent until user action: invalid credentials, unsupported media type, policy restriction, malformed source metadata, insufficient resolution, invalid output path.
- Review required: unknown dimensions, ambiguous visual identity, unknown/protected tag conflict, incomplete caption validation.

Use bounded exponential backoff with jitter, honoring provider `Retry-After`. Never retry indefinitely or retry an authentication failure as if it were a network outage. Cancellation stops scheduling new work and cleans temporary resources; already committed imports remain committed and are reported as such.

## Idempotency

A repeated provider record maps to the same source identity key. Repeated download of the same bytes must not create duplicate media. Retried embedding writes are keyed by media ID, model version and preprocessing version. Retried export/backup items are keyed by immutable job snapshot plus destination object identity. If remote outcome is unknown, query remote state before re-uploading or advancing job state.

## Progress semantics

Progress reports completed/total items and current stage. When total is unknown due to pagination, use indeterminate progress rather than invented percentages. A job is successful only when all required stages reach their defined completion condition; pending embeddings are surfaced separately rather than hidden inside a generic success count.


## One-shot job lifecycle

Ingestion jobs are finite and user-initiated. The user creates a job from source/search inputs; the job runs until it completes, is cancelled, fails into a persisted resumable state, or requires review. It must not restart or schedule itself after reaching a terminal state. A separate, explicitly enabled subscription can schedule later incremental runs. An individual ingestion job does not schedule itself.

Each job is a separately persisted, resumable work unit with a stable ID, immutable input snapshot, cursor/checkpoint, stage, progress and per-item outcomes. A failed/cancelled job must not invalidate items already committed successfully. Keep this contract independent of source adapter implementation so providers can be implemented and verified one at a time.


## Explicit incremental refresh

A completed `download_query_submit` or `download_submit` run pinned to **danbooru**, **safebooru** or **gelbooru** can seed a sequence of single updates. Inspect `download_status` and submit the following to the typed MCP tool `bdm_download` (CLI: `bdm download_refresh` with the usual absolute paths, `--allow-writes` and **only** the inner `input` object via `--input`):

```json
{"operation":"download_refresh","input":{"request_id":"fox-update-01","download_id":42,"collection_id":8,"source":"safebooru"}}
```

- Use the latest completed download ID in this chain. Reuse the same request ID and inputs after a lost reply. Find an existing successor in the previous job's `progress.next_refresh_id`; a different request cannot fork the same completed job. The successor, parent link, audit entry and request receipt commit together.
- The worker inherits the query, collection, library root, source, minimum short side and transparency setting. Safebooru remains General-only. The source, collection and root must match. Automatic/fallback, Pixiv and pipeline jobs cannot seed an update. No caller-supplied cursor, policy override, new credential source or timer is accepted.
- `progress.refresh.after_post_id` is the largest provider-specific ID examined in the completed run, **not** the descending `before_id` resume cursor. Skipped and duplicate posts count. An empty update carries the prior boundary forward (zero on an empty initial run). Pages must pass the usual source, query, ordering and rating checks before stopping at or below this boundary. No old files are fetched by the refresh.
- Start work through the existing daemon or `jobs_tick`. Pause, resume or retry the returned ID through `download_control`. Failed or deferred runs cannot advance the chain. Use a normal full submission to backfill late tags, changed historical posts, a different policy or incomplete legacy checkpoints. Completed runs predating this feature need an explicit source and matching persisted outcomes, not a schema migration.
- Each request queues **one** finite job. It does not create scheduled work. Existing queued jobs still follow the normal daemon policy.

## Scheduled refresh (opt-in)

Create a subscription from a completed eligible fixed-source run using the CLI operation `download_subscription` or `bdm_download` with the same operation:

```json
{"action":"create","download_id":42,"collection_id":8,"source":"safebooru","interval_seconds":21600,"request_id":"fox-subscribe-v1"}
```

The JSON above is the CLI input; in MCP wrap it as `input`. Use `{"action":"list"}` (optional `after_id`) for the status, latest download, and next eligibility time. To stop future starts, send `{"action":"control","subscription_id":1,"command":"pause"}`; `resume` starts a new interval and `cancel` ends the subscription permanently without removing job history. An already claimed download may finish. Use `download_control` on the head download to pause that work itself. To run the same chain manually, cancel the subscription then refresh its completed head.

Both the subscription and the actual daemon process must opt in. Start `bdm daemon-serve` with the normal absolute paths plus **`--allow-writes --enable-refresh-schedules`**. Ordinary daemon start, single-shot `jobs_tick`, MCP and opening the desktop alone never start scheduled work. At most 64 non-cancelled subscriptions may share one local catalog binding; intervals are 30 minutes to 30 days. Creation and resume wait one full interval. The daemon checks only on idle ticks, at most once each 15 seconds, and serially starts at most one due download per check. Missed periods do not create multiple downloads. In-flight job expiry pauses the download; a failed, deferred or interrupted head does not advance the chain. Inspect and explicitly retry that job; after it completes, resume the schedule if it is blocked. Automatic source fallback and automatic restart of failed jobs are disabled here.

The schedule belongs to the canonical project/catalog/library paths and the catalog's native file identity and creation time (filesystems that cannot supply these stay manual-only). Normal restart preserves it, but a copied catalog or same-path file replacement cannot activate the copied schedule. Official ModelScope backup/restore strips schedules in staged copies without changing your live catalog; the local relocation command and portable batches also strip them and reject packages containing schedule rows. Older BDM clients do not run the scheduler. Stop BDM before third-party in-place SQLite restore or replacement, and start without the enable flag to check subscriptions and re-enroll deliberately. In-place writes by external tools on the same file identity are not a supported restore mechanism or detectable by the file fence. Do not retry incremental jobs with binaries that predate incremental refresh support.

### Desktop subscriptions

Open **Agent 工作台 → 下载订阅** on a local live catalog. Choose a fixed source and queue the first search, or select a completed eligible search. Explicitly enable its interval to start a chain. The panel shows the latest head's counts, not a lifetime total. Edit the interval, pause future starts, or make eligible schedules due now (one or all on this page). These actions do not bypass the daemon's idle checks. A second opt-in in the panel starts a separate desktop worker running the usual writable daemon **including existing jobs** and scheduled refresh. It can outlive the GUI. The online indicator cannot prove that a separately started daemon opted into scheduling. Stopping a daemon affects the entire catalog.

New `download_subscription` inputs (also via `bdm_download`):

```json
{"action":"dashboard"}
{"action":"reschedule","subscription_id":1,"expected_version":"<version>","interval_seconds":3600}
{"action":"expedite","items":[{"subscription_id":1,"expected_version":"<version>"}]}
```

Use each row’s returned `version` to guard edits. `control` also accepts `expected_version`. If another client changes the schedule or a new head is claimed, refresh before editing. Batch expedite checks the entire selection in one transaction. An interval edit does not resume a paused schedule.

## Independent DINOv3 analysis work

Successful import is defined by validated media and provenance committed to managed storage/database; it does not wait for embedding or visual similarity analysis. Enqueue DINOv3 analysis by default after import as a separate persisted work unit. If the model/runtime is missing or analysis fails, retain the imported item and report analysis as pending, retryable, failed or requiring review independently of import status.

Expose a separate batch-analysis/reanalysis action for existing library items. Key analysis results by media ID, model version and preprocessing version. Re-analysis creates versioned results and must not silently overwrite human-confirmed grouping or representative selections. Show import-job and analysis-job progress separately; users can still browse, review metadata and export an already imported item while its DINOv3 analysis is pending, subject to export filters.
