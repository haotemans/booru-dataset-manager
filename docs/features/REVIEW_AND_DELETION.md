# Review and deletion

## Image editor: navigation and draft scope

- Leave a dirty working image with **继续编辑**, **放弃编辑并离开**, or an available **保存…并离开**. Ctrl+Enter (⌘Enter on macOS) invokes the enabled save. Navigation waits for the matching successful commit. A failed save leaves the draft in place. An unfinished polygon, unavailable model or required repair preview is not silently finalized.
- Pixel edits update the working image, not the original source metadata. The preserved source archive is distinct from a history of every intermediate working image. A late receipt can refresh its image, but cannot wipe the next editor’s draft or present stale pixels as a new preview.
- In the person-region editor, the same save shortcut from the exit confirmation saves the caption, box and protection state through the annotation-revision check. A stale revision does not overwrite another edit.
- **补充提示重审** is a local, unsent refinement hint, not a saved Caption. Up to 64 nonempty drafts (2,048 characters each) stay in this window, keyed by gallery, media ID and working-image SHA. Switching back restores the draft. After an edit, an older hint can be copied explicitly; it is not prefilled. Closing the application clears these drafts. Refining one image does not change batch settings or authorize upload of another image.

## Review and recovery

Image-edit confirmation mode (D-136): the shared persistent “编辑后二次确认” switch is available in the review editor and System Settings → Image editing. Default on previews crop/inpainting before a second confirmation. Off changes the buttons to “裁剪并保存” / “去水印并保存”; clicking runs the operation and commits a validated result directly. Drawing masks/crops alone never saves. The mode is captured at click time. Explicit discard disposes unsubmitted processing results; a background save cancels before durable journal intent, or finishes consistently if intent is already published. Failure retains the error and, if available, a result for inspection/retry. Both modes use the same hash/dimension/format validation and recovery journal. Image dimensions, thumbnails and caches update on success; the selected repair tool remains available for repeated edits. This is the optional exception to the preview-confirm descriptions below. It does not disable deletion or text-output confirmation.

Saving runs off the UI thread: image decoding/encoding, thumbnails, hashes, file promotion and SQLite writes use a worker. Direct-save skips display-preview decoding and upload. Manual preview pixels are also prepared on a worker. “正在保存…” remains visible while the interface responds; closing or switching images retains result tracking until the worker finishes so committed dimensions do not go stale. Saving blocks concurrent processing/deletion until acknowledged. Existing source-format and journal recovery checks remain intact.

Image review and similarity review are separate. Grid and large-image views show source, artist/character, tags, caption and similarity candidates. States: pending, keep, unsatisfactory, needs review; ratings 1–5; quality flags include blurry, low resolution, compression, composition and content mismatch.

The current review workspace occupies the app window with a persistent image canvas and an independent right text/editor panel. Originals load asynchronously on open; Open original launches the current managed image in the system viewer. Wheel zoom follows the pointer, dragging pans, double-click resets to fit, and 100% uses physical screen pixels. Switching images resets the viewport after the draft decision above. Fixed controls and implemented shortcuts: A/D or arrows navigate, S or 1/Delete queue rejection, E pending, W or 3 keep, Space toggles current selection, Ctrl+A selects the frozen review scope. Decision-and-next is enabled by default and can be disabled; failed saves do not advance, and the last decision completes the session through logical-hold confirmation when needed. Text confirmation is separate from image Keep. Ratings/quality flags, association/tag editing, AI region detection, prompt-based repainting and source re-fetch remain pending.

Original tags are grouped by the source's artist, character, general, copyright and meta fields; unmatched terms remain in Other. Artist and Character appear before General so they remain visible with long general-tag lists. Tokens retain underscores, and Copy returns the exact complete source text. This display starts no optimization or metadata job.

Crop is a third right-panel mode. Drag to draw, drag inside to move, or drag a corner to resize; Free, 1:1, 4:3, 3:4, 3:2, 2:3, 16:9, 9:16 and Original ratio are supported. Selection coordinates remain in current-image pixels during pan/zoom and stay inside the image. Preview is local and requires no model. Confirm replaces the current image under the later unified editor decisions D-065–D-078; the source archive is preserved, not a snapshot of every intermediate crop. Cancel/switch/close preserves the current file. Current dimensions, hash, thumbnail and visual caches update together; immutable source-post dimensions and text remain separate. Subsequent inpainting/crops and exports use the current dimensions.

Inpainting is integrated into the right panel (D-068–D-072). Select rectangle, brush or polygon, create/refine a mask in source pixel coordinates, then generate a local Anime LaMa/LaMa preview. Right-drag pans while a selection tool is active. Current image / Repair preview supports comparison. Only Confirm replace writes the current managed image; explicitly discarding a preview leaves the current output intact. Installation is a separate explicit download; inference never uploads images or silently switches to an API. [Local model details](../../models/inpainting/README.md).

Commit validates dimensions/format/hash and mask compatibility, retains the source format, saves the current mask/model/settings/source provenance, refreshes the thumbnail and invalidates visual-analysis caches. Crop stores its rectangle and output dimensions without a fabricated mask; a prior inpainting mask is removed after crop commit. A sibling repair journal makes a confirmed replacement recoverable after interruption between image promotion and SQLite metadata commit. Source-post metadata and text artifacts stay unchanged; the source hash remains available even after successive edits. There is one current working image plus its preserved source archive, not a full version history. JPEG replacement includes JPEG re-encoding. Remote detection, remote backup and source re-fetch are outside this implementation.

**V2 desktop review and recovery** supersede the old irreversible ordinary review confirmation (D-080–D-083). In the gallery or single-image review, S or Reject adds a proposal. No file is deleted. 移入回收站 opens on the whole queue, however long, and checks it by itself in batches of 64. The reason stands beside every image it cannot move, and images held by a running task are checked again once the tasks end. Skip an item to exclude it without altering the stored review. One click on 移入回收站 · N 张 moves every checked image; there is no separate preflight button and no second confirmation. Esc or Cancel discards unconfirmed local proposals without changing another client's reviews. Persisted Agent proposals remain pending until you update their decision or quarantine them. New letter shortcuts ignore repeats, focused text inputs, modifiers, popups and the image editor.

The desktop uses the same guarded plan as CLI/MCP, with a non-transport entry for a **human** rejection. It records no synthetic model. A changed SHA, report, lease or annotation invalidates the plan; the list is then checked again and the person decides once more. Approval is the only conclusion a batch yields to. Approved images are counted apart as 另有 N 张已通过，未改动 and are never moved or deleted; to reject one, open it and reject it there. Edits, annotations, similarity pairs and a machine's earlier deferral or pair choice never stop a person's rejection: the replaced report stays as evidence, the pair is settled when the hold commits, and no review keeps naming a held or deleted image as its survivor. A running task, an interrupted deletion record, a dataset membership, a missing or changed file or a broken sidecar still blocks with its reason. 永久删除… checks the same list and asks once. This path never merges sources or falls back to physical deletion. On the dashboard use 回收站, choose 恢复此项 or 恢复整批, review the remaining IDs and 确认恢复. It restores the files in place to pending status. The sample-mode demonstration still changes in-memory rows only.

Deleting an artist/character from its collection list means deleting that record and all canonical media associated with it (D-134). Images have one library identity across views: remove each affected image once, along with its owned text/review/analysis data and all references from other artist/character views. Other artist/character records remain, with updated counts/covers. Do not expand the deletion to those records' unrelated images or the image's entire visual identity group. Editing an association separately is not this delete action; shared tag definitions, models and other images' data survive.

The desktop provides one toolbar delete entry on both Artist and Character lists. Click it to enter selection mode, click cards to select/unselect, then click Delete to review the frozen record IDs AND media IDs, record Tags, affected image thumbnails/filenames and both deletion counts. Cards have no individual trash buttons. Cancel or Escape exits selection mode; cancelling/closing the confirmation returns to the selection without changing records or images. Confirmation removes only the reviewed scope; changed associations require reconfirmation before any mutation. Confirmed deletion exits selection mode and cleans media selections, review/deletion queues, action scope, contexts and pagination. Both collection types and the dashboard derive counts/covers from the remaining unique media, with no hidden orphan images.

## Production cleanup and remaining limits

Production media cleanup is connected through SQLite and a durable deletion journal for originals, sidecars, owned artifacts/analysis and references. Active processing blocks deletion confirmation. If collection record deletion fails after media cleanup, the remaining records and error are retained for retry. Cross-process coordination and a complete partial-failure recovery UI remain pending. Sample cascades remain memory-only. See [workflow delivery](../planning/WORKFLOW_DELIVERY.md) and [collection workflow](COLLECTION_CATALOG.md).

## Logical recycle (CLI and MCP)

The separate `recycle` operation (`bdm_recycle`, see `bdm schema recycle`)
can put an already rejected image on hold.
It never purges, moves, renames or re-encodes a file, never restores an earlier
physical deletion, and does not authorize the legacy deletion commands. It
does not reclaim storage. Normal assessment alone does not stage anything.

Example JSON inputs, in order:

1. Preview a hold: `{"action":"stage","media_ids":[42],"actor":"review-desk","policy_version":"curation-v1"}`
2. Inspect the returned IDs, model, reason and hashes. To commit, repeat the
   same input with `"expected_plan_sha256":"<returned plan_sha256>"` on a
   write-enabled host. A successful hold returns a `batch_id`.
3. Inspect holds: `{"action":"list","after_id":0,"limit":24}`. Continue with
   `next_after_id` until null. A `batch_id` filter is optional.
4. Preview recovery: `{"action":"restore","batch_id":"<returned batch_id>","actor":"review-desk"}`.
   Alternatively, replace `batch_id` with `"media_ids":[42]`. Review the
   remaining scope, then repeat with its own plan SHA as in step 2.

Both writes are atomic for 1–64 distinct IDs, including their audit entry.
The actor and rule version are declared provenance, not authentication.
The service checks the configured library, file hash, source references,
sidecars, current review and annotation revision. It refuses active or
unresolved Agent work. Staging is limited to ordinary final rejects: no
current Keep, manual or AI text, character override, edit, annotation
details, duplicate relation, virtual dataset membership or deletion journal.
The desktop's own rejection path (above) is wider on purpose for a person's
scope: only approval, active work, a dataset membership, a deletion journal
and the file checks stop it, and it settles duplicate relations itself.
Changed evidence requires reinspection, not an overwrite. If a response is
lost, check the list before retrying; repeating a committed plan cannot
apply it again.

The hold is stored with the review in SQLite. Files, annotations and
associations remain in place. Held items leave the local pending-deletion
queue, Agent lists, new work scopes and pending analysis. They remain
unapproved for training export. They can still be inspected directly.
Restore changes the decision to **defer** for fresh human review, not keep
or reject. The pre-hold proposal and recycle history are retained in the
report and audit trail. Restore before modifying or deleting a held item.
Use only updated clients on a library with active holds. The dashboard and the CLI/MCP list and restore controls share the same holds.

The first committed hold installs an independently pinned set of SQLite
guards and a partial index in that same transaction. They prevent deletion
journal inserts, media deletion or replacement (including MD5 conflicts),
and overwriting or removing a held review. A verified restore temporarily
suspends **only** the review update guard inside its immediate write
transaction, reinstates it and rechecks the pinned schema before commit.
Failure rolls the DDL back with the rows. This does not change the v1 event
signature. These guards do not protect filesystem changes made outside BDM
or by old clients before they attempt SQL. **Stop older clients before
staging, and do not run them against a library with active holds.**

ModelScope shared-catalog sync cannot represent logical holds. It refuses
the initial snapshot if any hold exists and rechecks under a write lock
before importing remote changes. Direct sharing of an individual held item
is refused as well. A hold placed during network transfer blocks writeback;
it does not retract an earlier snapshot already in transit.

Startup defers artist-scope backfill, collection attachment, tag repair
and sidecar materialization for held images. This preserves manual file
changes for reconciliation instead of replacing them during startup.
Normal backfill resumes after restore. The offline relocation script
requires all holds to be restored before making a staging copy.

## V4：外部文件冲突与恢复

- 覆盖时变更图片格式，若新扩展名的目标已被占用，拒绝提交，不把该路径自动视为当前图片所有。重放已提交的覆盖日志时，只接受同一路径的旧内容、已写入的目标内容或空缺位置；跨格式清理旧图前再次比对旧 SHA-256。
- 固化编辑、覆盖、物理删除和解除删除挂起时，现存下载原件及编辑源档案必须与记录的摘要一致。物理删除及解除挂起还会核对现存的 `original.raw_tags.txt` 与原始来源文本。摘要核验使用流式顺序读取，不下载文件，不另存原图、不改数据库结构。
- 如果冲突发生在覆盖意图提交后，自动恢复可能暂时阻止图库打开。停止其他写入，先保全图库、数据库及相关文件，在副本上核对新旧内容。将确认来自外部的冲突文件另存到媒体目录以外的安全位置，保留日志，再重试打开。不要删除日志或覆盖冲突文件来强制恢复。
- 检查针对操作前或恢复时已经发生的内容替换，不能完全排除外部程序在最后一次核验与文件操作之间抢写，也不提供已确认物理删除的撤销功能。
- 复现命令（临时合成图库）：`cargo test --offline --locked -p bdm-infrastructure --lib -- editing::tests::changed_files:: editing::overwrite:: held_deletion_safety`。

文件边界：V4-06 负责编辑与删除保护；`ingest/publication.rs` 仅将既有路径检查 `present` 扩为 crate 内可见，直接复用文件类型与平台链接检查，不改变导入行为。

### 还原与重新下载的文件事务

还原上次编辑、还原原图和重新下载共用覆盖恢复日志。元数据、日志及待发布的工作图、缩略图和必要的透明原件先在同一个 SQLite 事务持久化，随后再替换文件。取消或事务失败不改原文件；文件发布中断则保留日志，重开时按校验结果续作。回退到不支持新日志的版本之前，须先在现版本确认所有待处理的编辑已恢复完毕。

恢复和重下都不会覆盖校验失败的现有工作图；重下在联网前和拿到写锁后都复核。固化、编辑、恢复及物理删除遇到无法核验的旧撤销像素或父记录会暂停，而不是按名称清理。暂存的工作图及被白底处理的原始图可能短期同时占用 SQLite 日志及 WAL，不新增永久副本。不是跨卷断电或 Windows 实机通过的证明。
