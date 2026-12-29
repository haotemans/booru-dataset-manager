# Antigravity MCP for dataset curation

The existing native desktop executable also serves local MCP over stdio. The
model selected in Antigravity performs visual reasoning. No separate model API,
API key, Python MCP runtime or second executable is required. This service uses
the official Rust MCP SDK. It does not pick or hard-code a Gemini model name.

```json
{
  "mcpServers": {
    "booru_dataset_manager": {
      "command": "D:\\project\\booru-dataset-manager\\dist\\bdm-desktop.exe",
      "args": [
        "--mcp-server",
        "--catalog", "D:\\project\\booru-dataset-manager\\data\\catalog.sqlite3",
        "--project-root", "D:\\project\\booru-dataset-manager",
        "--library-root", "D:\\project\\booru-dataset-manager\\data\\library",
        "--allow-writes"
      ],
      "timeoutSeconds": 600
    }
  }
}
```

Add this entry to Antigravity's current MCP config, preserving its other entries.
The documented global location is `~/.gemini/config/mcp_config.json`; the client
can show its actual config path under MCP settings. Refresh/restart the MCP
server in the client after configuration or an executable update. Paths must be
absolute and the catalog/library must already exist. Omit `--allow-writes` for
inspection-only use. The server itself exposes no network listener. Client
permission prompts remain controlled by Antigravity's permission mode.

## Durable jobs and optional headless CLI

Protocol v3 adds `bdm_agent` for durable batches, leased work, job controls, operation-schema discovery, download queues, bucket planning and local health checks. Existing configuration above remains valid. The optional `bdm.exe mcp-serve` entry serves the same tools without linking the desktop UI; `bdm.exe --help` documents standalone JSON commands. See [the implemented control-plane contract](../agent-control-plane.md) for exact commands, restart behavior and current limits.

## Optional standby execution and billing

Use the native **API 配置 → 备用模型** editor to register a compatible image model. This saves no batch permission. Store secrets with the API profile, never in the ledger or a prompt. Optional review and crop capabilities are separate. Enter the per-request upper bound in USD. Only a loopback model can declare a zero charge. The provider must honor the quoted maximum for the local preflight budget to bound real charges.

In **任务中心 → 查看 → 更多 → 备用模型接管**, grant only the current job. Annotation and correction are selected initially. Review and crop each need an additional grant on a curation job. A crop proposal and visual comparison are separate budgeted calls. The model must inspect the full current image and the exact regenerated preview before any crop can be applied. Final review still requires permission.

The same settings are available through `bdm_job` and the `bdm.exe job_standby` command. A new MCP connection stays passive. Start with a read-only call and summarize the current owner, paused work, completed steps and unresolved requests. Only change the selected job on explicit instruction. A show request uses this shape.

```json
{"operation":"job_standby","input":{"job_id":42,"action":"show"}}
```

For `configure`, pass the current `standby.revision` as `revision`, the current `budget.revision` as `budget_revision`, and copy a model's `id` and `binding` from `profiles`. Amounts are integer millionths of a US dollar. This example allows up to 20 calls and a total of 0.50 USD.

```json
{
  "operation":"job_standby",
  "input":{
    "job_id":42, "action":"configure", "revision":0, "budget_revision":0,
    "calls":20, "microusd":500000, "confirm":true,
    "policy":{
      "profile":"<id>", "binding":"<binding>",
      "annotate":true, "correct":true, "review":false, "crop":false,
      "handoff":true, "quota":true, "disconnect":true, "delay_seconds":300
    }
  }
}
```

* With the latest revision and explicit confirmation, `handoff` and `quota` start immediate transfer. Report quota exhaustion only when known. `disconnected` starts the configured grace period. Closing an owning MCP session or expiration of the last active external lease can also start it. Status queries and heartbeats alone do not count as resumed work. Manual pause takes priority.
* `return` hands execution back. `cooperate` leaves review, cropping and final review with the external Agent and delegates eligible annotation work. `disable` revokes the grant. Changes to model identity or privileges require a fresh grant. Previous charges stay with the job. Before handoff finishes, wait for in-flight writes and check unresolved items.
* The running desktop, daemon and explicitly activated writable MCP host can process authorized work. For a one-shot CLI host, `tick` advances one authorized step. If all hosts are closed, no further requests are sent. Reopening a read-only client does not start a worker.
* Use `check` with the original `request_id` to look up a receipt. It can settle charges and recover a matching saved result, so the host needs write permission. Only `retry_lost` with the exact lost request ID, current revision and explicit confirmation allows another paid attempt. Each new inference needs its own reservation. Never retry an unresolved request to test billing.

### Provider contract

Use a compatible image chat completions endpoint over HTTPS or a local loopback endpoint. BDM sends `X-BDM-Request-ID` and `Idempotency-Key` with the same request ID. Return an annotation object as JSON text in `choices[0].message.content` and integer `usage.cost_microusd` with the final charge. If the response has a `request_id`, it must match the original. A missing amount stays unresolved even when an otherwise valid result can be saved.

The optional receipt route is relative to the same API base, for example `receipts/{request_id}`. GET accepts only the original `request_id`, a matching `model` if included, and a nonnegative integer `cost_microusd`. The supported status values are listed below.

| Status | Required evidence | Effect |
| --- | --- | --- |
| `charged_result` | Final charge and a `result` object containing the annotation or the original completion | Settle once. Reuse only if work, image, authorization, locks and annotation versions match. |
| `charged_lost` | Final charge and explicit loss of the result | Settle once and wait for manual retry approval. |
| `not_executed` | Zero cost, no result and explicit non-execution | Release the original reservation. Retry at most twice within authorization and remaining limits. |
| Unknown, malformed, unavailable or mismatched | Insufficient evidence | Hold the reservation and isolate the request. No automatic inference retry. |

This is a request-level integration. A balance-only API cannot establish whether an individual request ran. Lookups do not estimate the charges of an external Agent's own model. Without a compatible route, review unresolved requests under **任务中心 → 待处理 → 核对请求**.

### Annotation history

Open **图片工作台 → 更多 → 标注历史与回退** for one image or **任务中心 → 查看 → 更多 → 标注回退** for a batch. Select fields, preview the affected images and review the conflicts before confirming. The preview compares the prior, saved and current values. Locks, later manual edits, changed pixels and modified TXT files remain protected. A later verified Agent change requires separate approval. Undo records a new version and rechecks the same protections. The ledger starts with new edits. Legacy changes with no recorded before-value cannot be reconstructed.

## ModelScope backup and restore in Antigravity

Install the Python dependencies on each machine. The backup MCP server can start on the destination before a local catalog exists. It uses the same `config/modelscope.json` and Windows Credential Manager entries as BDM desktop.

```powershell
python -m pip install 'mcp>=1.26,<2' 'modelscope-hub>=0.7.1,<1' pywin32-ctypes
python scripts/modelscope_backup.py --repo owner/name configure
```

Enter the Access Token at the hidden terminal prompt. Add `bdm_modelscope` to Antigravity's existing `mcpServers` and refresh the server. Use absolute paths to the Python interpreter and script.

For a dataset under `www.modelscope.ai`, add `"env": {"MODELSCOPE_BACKUP_SITE": "modelscope.ai"}` to the `bdm_modelscope` entry on each computer. The default is `modelscope.cn`.

```json
{
  "mcpServers": {
    "bdm_modelscope": {
      "command": "C:\\Python312\\python.exe",
      "args": ["D:\\BDM\\scripts\\modelscope_mcp.py"],
      "timeoutSeconds": 1800
    }
  }
}
```

`bdm_modelscope_status` reports the site, local paths and whether a token and source catalog are available. `bdm_modelscope_configure` saves the dataset ID and optionally the `site`. `bdm_modelscope_transfer` accepts `check`, `backup`, `restore`, and `receive`. Use `backup` for A and `receive` for B to follow the desktop workflow. Finish editing and download jobs before starting a backup. `receive` downloads the latest verified version to a versioned directory and reuses the local copy on repeat. `restore` targets a new directory and accepts a historical `backup_id`.

Use `bdm_modelscope_catalog` for the shared Git catalog. Install Git on each machine. The tool accepts an `action` and an optional `arguments` object. Call `view` for the local catalog and change summary, `pull` to get metadata, and `original` with `{"entry_id":"…"}` to download one original. `add`, `import`, `edit`, and `delete` stage local changes. Use `commit` with `{"message":"…"}` and then `push` to publish them. See the [shared catalog workflow](../features/MODELSCOPE_BACKUP.md#shared-git-catalog).

The defaults are `<project>/data` for backup, `<project>/data-restored` for `restore`, `<project>/dist/modelscope-received` for `receive`, and `<data>/modelscope-catalog` for the shared Git workspace. Configure these with `--data`, `--restore-to`, `--receive-to`, and `--shared-workspace`. Repeat `--library` for additional source library roots. The `receive` and `restore` results provide `catalog`, `library_root`, and `project_root` for opening a BDM MCP server scoped to the received copy. The existing MCP connection keeps its original catalog until reconfigured and refreshed. See [backup and restore details](../features/MODELSCOPE_BACKUP.md).

## Project annotation skill

The workspace skill [booru-visual-annotation](../../.agents/skills/booru-visual-annotation/SKILL.md)
guides visual evidence, caption/tag separation, text-region inspection and saved-result
verification. Open this repository as the Antigravity workspace and request
`Use booru-visual-annotation to annotate the selected collection` in a new conversation.
It includes a read-only local audit helper; it does not replace visual review or fix
server-side formatting bugs. Creating/loading the skill does not itself run annotation.

## Tools

| Tool | Purpose |
| --- | --- |
| `bdm_policy` | Read the curation workflow and preservation constraints |
| `bdm_collections` | Find existing artist, character or query collections |
| `bdm_list_media` | Page IDs, current hashes and annotation/review states |
| `bdm_view_image` | View the current image, verified complete original or a detail tile |
| `bdm_crop` | Preview, then apply a native-pixel crop with 32 alignment |
| `bdm_restore_original` | Deliberately replace an existing edit with the full source before expanding a crop |
| `bdm_save_annotation` | Save visual captions/tags and text-region details with local identity formatting |
| `bdm_assess` | Save explained aesthetic/training scores and keep/reject/defer decisions |
| `bdm_scan_duplicates` | Analyze up to 64 explicit IDs using existing local pHash/DINOv3 tooling |
| `bdm_resolve_duplicates` | Keep both images, or queue one duplicate while designating its survivor |

Collection and image lists are paginated with `after_id`/`next_after_id`; the
collection tool also accepts a name substring in `collection`. Responses use
compact metadata to fit the client's inline tool budget. Long existing text
can be shortened in inspection results with `content_truncated=true`; stored
TXT bytes are never shortened. Duplicate scans return at most 24 pending pairs
per response; resolve them and rescan the cached scope for remaining pairs.

The model must view the full current image before a mutation. An exact crop
preview is required before applying that crop. Bboxes use normalized
`[left, top, right, bottom]` coordinates in 0..1000 relative to the current image,
not the thumbnail. Inspection displays may be resized to 1024 pixels; saved
images retain the selected native pixels and are center-trimmed only for 32
alignment. No JPEG re-encoding, upscaling or automatic 1024/2048 downsampling is
performed. The existing 576-short-side/550000-pixel floor still applies.

Mutations require the inspected SHA-256, a reason and the client's model label.
Stale hashes fail. Files are restricted to the configured library. Database
mutations share an OS file lock with the GUI. The GUI periodically refreshes
agent results while idle; close an active image-edit panel to refresh it.

Rejecting an image queues it in the existing deletion review. Neither an
aesthetic score nor a duplicate scan permanently deletes images. Final review
checks stale decisions and transfers duplicate collection associations to the
survivor. Human cancellation/overrides persist. Every agent action is logged.
Scores are subjective and may be null; they are stored separately from training
text. Annotation updates retain those scores and raw source data. General tags
are filtered through locally known/source-verified categories. Artist/character
prefixes are merged locally, artist first, with underscores replaced by spaces.
Successful or manually edited text is preserved unless `overwrite=true` is
explicitly requested. A crop marks old annotation results for review.

Only the complete original, current edited PNG and thumbnail are retained.
Crop previews are temporary and removed automatically. Decision reports contain
metadata, not image backups. Missing DINOv3 weights/runtime are reported; a
pHash-only result is not labelled successful DINO analysis.

## Annotation protocol `bdm-agent-v2`

Read `bdm_policy.protocol` once after refreshing the MCP server. For annotation,
the normal path is one full `bdm_view_image` and one `bdm_save_annotation` per
image. The view includes `tag_vocabulary.source_general` (locally accepted
candidates, still requiring visual evidence) and existing `annotation_details`.
No network category lookup or extra model API is used. Detail tiles are optional
when small text needs inspection. After a crop, inspect the new current image.

Save returns `status`, `saved`, `preserved`, `accepted_tags`, individual
`tag_rejections` codes, `readback` content/hashes/truncation and sidecar
verification in the same response. A rejected unknown term no longer discards
a valid caption. `partial` means some output saved; `needs_correction` means no
new output saved. Saved tag text consists of artists, characters, then accepted
generic terms; source meta/protected terms are not copied back. Omitted
`text_regions` and `special_elements` preserve prior values independently;
explicit `[]` clears the selected field. Do not resend already saved caption
just to correct tags. Replacing saved tags requires deliberate `overwrite=true`
and resubmitting the complete desired generic tag array.

All tool responses include compact `next` guidance. Validation errors carry
`code`, `message`, and a recovery step. `unknown_category` requires a verified
term or prose instead; retrying the same unknown word cannot succeed. Existing
successful/manual outputs preserved by `overwrite=false` are not failures.
Readback validates structure/storage, not visual truth. Only fetch full TXT when
truncation prevents review; do not repeat full view/list calls to confirm a save.

The new behavior requires the rebuilt executable and an MCP server refresh.
Loading the updated Skill alone does not upgrade an already running old server.

### Rich regions and dataset index

Check `bdm_policy.capabilities` for `rich_text_regions`, `visual_regions`,
`review_reasons`, and `dataset_jsonl`. Text regions additionally support optional
`language`, `appearance`, and subjective `confidence` (null or 0..1). Legibility
is `readable`, `partial`, `unreadable`, or `decorative`; the last two require the
exact text sentinel `unreadable text`. Partial text contains only recognized
original characters. Do not infer missing words from source tags.

`visual_regions` records important subjects/backgrounds, stickers, overlays,
embedded images, `detail_inset`, `x_ray` and `cross_section` regions. Each has a
normalized full-current-image box, `description`, `relation` to the main frame,
and optional confidence. A separate cutaway and an internal view superimposed
on the subject are different structures, not interchangeable tag spellings.
Protocol enums use underscores; verified Danbooru tags normally use the
hyphenated `x-ray` and `cross-section`. No automatic per-image network lookup is
introduced. All optional region fields share the existing save call.

Nonempty `review_reasons` defers the image and removes training approval while
preserving files. It can be submitted without caption/tags (`review_saved`), so
uncertain content need not be annotated before deferral. Unresolved reasons
block automatic keep decisions. Clearing reasons does not itself approve it.
Region snapshots include the inspected image hash; stale structured data must
be replaced or cleared after inspecting a changed crop. Audit events retain
saved structures so later corrections are traceable without image backups.

On export, a single root-level `annotations.jsonl` includes region/OCR data,
confidence, source, image/text hashes and recorded agent/human review history.
Existing training TXT naming/layout remains unchanged. Repeated exports update
rows by image path, preserve other rows and protect user-modified index files.
For multiresolution variants, coordinates explicitly refer to the source current
image and the record includes its scale/crop transform. Existing legacy records
with no coordinate hash are marked unknown, not silently treated as verified.

## Crop-first quality curation

Capability `crop_first_assessment` adds optional `stage` (default `final`),
`crop_candidate` (default false) and `crop_outcome` to `bdm_assess`. Preliminary
assessment always defers; a correctable crop candidate cannot be rejected or
reset before it is resolved. Apply a previewed crop, inspect the new current
image, then assess with `stage=final,crop_outcome=applied`. If a preview does not
improve expression, keep the original and assess it with `not_improved`.
Edit-parent or preview evidence is checked by the server. Preview receipts are
connection-local; applied edit provenance and pending assessment persist.

For selected full curation, `bdm_save_annotation(require_final_assessment=true)`
requires a current final KEEP result. Standalone annotation defaults false.
Final rejection removes training approval and queues existing human deletion
review; no source file is deleted. Assessment state, keep flag and audit commit
in one SQLite transaction. This does not implement the proposed scheduler or
automatic best-tier/bucket optimization.

## Reviewing images with the desktop open

Use `bdm_job` with `job_status` to read `pending_review_count` for the job.
Each unresolved visual question on the returned page carries
`pending_review_reason`. Give a concrete reason when deferring an image.
The desktop opens these images from **待复核**. Skipping leaves the question
open. A human decision resolves it, and undo restores the prior decision
when the image and review still match.

While a desktop editor holds an image, continue other items. On
`media_leased`, release your own work item if applicable and retry later.
After an edit, inspect the new version before submitting any new result.
Honor `preserve_manual_crop` in the work view by keeping the current framing
and setting `crop_candidate` to false. A desktop rejection can end the
outstanding lease for that item. Read job status before continuing.

## Example instruction for Antigravity

> 使用 booru_dataset_manager MCP 处理 redum4 收藏，先读 bdm_policy。
> 分批查看图片、评分并扫描重复候选；比较原图后决定保留或加入待删除。
> 保留画师风格和不同构图，不把同一角色的不同作品当重复图。
> 只对确有改善的图片预览并应用裁剪，保持原像素、PNG 和 32 对齐。
> 根据最终裁剪画面生成详细自然语言和通用标签，描述可见文字、水印等细节，
> 不猜看不清的文字。跳过已成功且仍与当前画面一致的标注；确需改写时使用
> overwrite=true。完成后报告实际处理、保留、待删除及失败的 ID 和原因。

Configuration reference: [Google Antigravity MCP documentation](https://antigravity.google/docs/mcp).
SDK reference: [official Rust MCP SDK](https://github.com/modelcontextprotocol/rust-sdk).
