# DINOv3 visual identity and representative selection

## BDM V2：相似性只进入人工复核

V2 覆盖 D-123–132 中允许视觉双信号自动删除的旧规则。自动导入后筛查（`dedup-auto`）、手动筛查（`dedup`）、Agent 筛查（`agent-dedup`）及旧任务续跑都只登记候选。即使 pHash 距离 ≤2、兼容 DINOv3 余弦 ≥0.997 且特征已绑定当前文件，也不改原图、提示词、来源和收藏。历史统计 `dedup_removed` 原值保留；新扫描不再累加。双命中不是字节同一性的证明。

## 去重审核

手动筛查按本次范围选择检索方式，自动批次跨批检索。范围不超过 8,192 张时精确比较，超过后用 pHash 三段和 DINOv3 多探针近似检索，不再按 ID 预先截取 512 项或每桶 128 项。大范围的向量近似检索仍可能漏掉没有共享桶的图。原文件格式不参与视觉候选过滤。

“补查差分和相似图”默认启用。普通相似图默认门槛为 0.95（0.85–1.0），关闭补查时沿用 0.997。pHash 距离 ≤ 2 独立进入复核。同画师的版本线索另用较宽门槛（余弦 ≥ 0.94、距离 ≤ 20），不全局降低普通门槛。分类只给出复核建议。

- 重复图包括高相似且预览改动少的跨格式、压缩及尺寸版本。审核页提示分辨率和同尺寸 PNG，仍需检查画质。
- 差分图优先识别双方均有 variant_set 或 large_variant_set 的版本，也会参考 revision、textless_version、局部像素变化。无版本标签时补查要求同画师、余弦 ≥ 0.98、距离 ≤ 12，96 × 96 预览中任一通道变化超过 32 的像素占比约 1%–25%。
- 相似图包括普通相似、版本差异较大及不足以判定重复的配对。历史候选未记录类别时按双信号降级显示，重新筛查更新待审类别。

已选“两张都保留”不会因重扫再次进入待审。恢复忽略项只将原配对改回待审，校验 `media.metadata` 中工作文件的 SHA-256 及磁盘内容；**不代表恢复已删除文件**。

### 整组审核

在本次审核范围内，将同类待审的重复图或差分图按直接和间接关联分组。三张及以上自动显示整组。普通相似图不参与连接，忽略项仍逐对恢复。关联只用于展示，组内不保证每两张都相同。

先点「保留此图」，再逐个点「勾选删除」，也可点「勾选其余」选中其他图片。允许先勾删除项再指定保留图。蓝色的「核对删除 N 张」只显示保留图及待删除图，确认后才永久删除勾选项并将来源和收藏合并给指定保留图。其他图片继续保留。写入前校验相关候选、保留图和勾选图的 SHA-256。中断时可能已经处理部分图片，刷新后以实际图库为准。

### BDM Next：Agent 配对保护

- `scan` / `bdm_scan_duplicates` 仍然通过原有 pHash / 可选 DINOv3 检索候选。返回条目使用最多 64 个指定 ID 的有序组合查询复合主键，最多 2,016 次候选键查找，精确计数、最多返回 24 个待审配对。此界限只针对读取配对结果，不是对整个特征计算阶段的耗时承诺。
- `pair` / `bdm_resolve_duplicates` 只处理数据库中仍为 `pending` 的候选。先在同一会话看两张当前全图，按请求 ID 顺序带回两个 SHA-256。指定 `survivor_id` 时，只有未经编辑或归一化、已知原始 SHA-256 与工作文件一致、解码后原生像素 SHA-256、尺寸、通道类型、EXIF 方向与 ICC 一致，且无人工保护或审核冲突时，才允许排队供人工确认。配对操作本身不删除文件，不将保留项自动判为训练质量通过。双信号相似度不能代替像素证明。
- 逐张有界解码：沿用静态原图验证、单文件 64 MiB、每边 16,384、解码预算 256 MiB。超限、旧库缺少原始哈希、转码有损、缩放、局部变化等情况不自动入队；保留两图供人工判断。此比较不是色彩管理等价性认证，也不代表完成了图像配准或差分语义识别。
- 当像素不同但几何和通道等信息一致时，错误回复的 `next.difference_hint_bbox_1000_xyxy` 可提供局部检查线索。对长边 256 的预览取任一通道绝对差超过 16 的外包框，使用当前图归一化半开坐标 [左,上,右,下]，起点向下、终点向上取整。线索可为空；没有线索不代表像素相同。不可将其当作已验证的编辑指令、区域标注或蒙版。
- 可明确传 `survivor_id: null` 表示两图均保留，不覆盖既有质量审核。存在其他待删决策时请先人工处理。取消配对或 GUI “两张都保留”后，旧 Agent 结果不能重新排队；需要重新比较时，请先在 GUI 中明确恢复候选。配对状态、相关审核及审计在同一事务内提交，失败全部回滚，保留原始检索信号。
- 合成测试：`cargo test --locked -p bdm-infrastructure --lib -- agent::tools::duplicates --include-ignored --nocapture` 包含 100 万条临时候选边的比较。它不是百万张真实图片的端到端验收，也不调用外部模型。

### 中断恢复与边界

- 桌面端打开图库时，`recover_deletions` 把无法证明授权来源的旧日志转为 `ReviewRequiredV1`。重复打开不会自动继续删除。未解决的条目仍在 `deletion_journal` 中，备份与搬迁继续受阻。恢复标签及同步侧车文件时跳过这些条目，避免覆盖残留的手改文本。
- `held_deletion_ids` 查询待核对 ID。经人工核对后，`keep_interrupted_deletion(id, expected_sha256)` 只解除匹配的挂起状态，并写入审计。文件变更、缺少当前标签或文本不符均不能解除。**旧版在中断前已经转移的来源、收藏和文本关联不会自动回滚。** 没有可信反向映射时应以核实过的备份或人工记录对账；不要清空日志或直接换回旧程序。上述接口尚未接入桌面恢复面板。
- 只要某项仍在删除日志中，不允许覆盖、正式固化当前编辑、提交裁剪或修复、恢复原件、重新下载或作为其他图的合并保留项。重新下载在请求前和取得写锁后都检查；这不能撤回已发出的请求。
- 同一项同时存在编辑恢复材料（`.repair-journal.json` 或 `overwrite_journal`）与删除日志时，跳过该项的自动编辑回放，不清理档案，也不允许只凭当前图片哈希解除挂起。保留两份记录，停止写入并保全库和文件，在独立副本中从可信备份核对工作图、原图、侧车与数据库；不要直接清掉任意一份日志。尚无自动合并此类冲突的功能。
- 用户明确确认的物理删除仍不可逆。新请求先持久化 `StagedV2`，逐项在同卷暂存整目录，提交关联和审计后才移除文件。若事务失败，尝试恢复至空缺的原目录；遇到路径冲突不能覆盖。若提交后清理中断，暂存目录可能残留，不代表可回滚已提交的关联变更。该流程不等于可撤销的审核隔离，不承诺多卷故障恢复或防止任意外部文件替换。
- 不新增表、模型、外发请求或原图副本。SHA-256 流式校验需要顺序读取所检查的文件。候选量可能增加，需人工复核；不以自动删图控制磁盘占用。

云端离线复现（合成临时图库，缓存向量不代表真实模型效果）：

```sh
cargo test --offline --locked -p bdm-infrastructure --lib -- deletion_hold held_deletion_safety editing::overwrite::
cargo test --offline --locked -p bdm-infrastructure --lib -- desktop_startup_skips_held deletion_ network_download_overlaps_dual_signal_dedup visual_review_decisions_preserve visual::tests
```

## Separate concepts

Do not collapse these concepts into one `duplicate` boolean:

1. **Exact duplicate:** same file bytes, detected by content hash and enforced by database uniqueness policy.
2. **Visual variant:** resized, recompressed, color-adjusted or cropped version of an image.
3. **Same subject/identity:** same character, person, object or visual identity across different scenes/poses.
4. **Similar composition/style:** visually similar but not necessarily the same image or identity.

DINOv3 embeddings are retrieval features, not proof of semantic identity and not an image-quality score by themselves. Candidate relation type must be recorded separately from the similarity score.

## Recommendation and human review

The default for a source-confirmed difference set is to automatically choose its most aesthetically appealing image as the representative. The user can manually replace that choice at any time. Keep the selection reversible and explainable; a manual choice overrides automation. For broader or uncertain visual relationships, DINOv3 supplies candidates and the user confirms the association. Crop suggestions always require explicit human approval.

The review UI should show candidates side by side with full-resolution inspection, zoom, dimensions, file size, source, artist/character links, review status and quality indicators. Actions should include choose representative, keep as separate variant, mark as related-but-distinct, reject a proposed relation, accept/edit/reject a crop suggestion, defer, and undo. A human decision takes precedence over automated suggestions until explicitly reset.

## User-confirmed representative preference

Ranking objective and supporting signals:

1. **Primary objective — overall aesthetic appeal:** choose the image that is most visually appealing and feels compositionally coherent and complete.
2. **Completion and quality:** consider whether the artwork looks finished, whether important details are intact, and whether defects materially harm the image.
3. **Supporting preferences — fewer distractions and less visible text:** prefer clean compositions when aesthetic quality is otherwise comparable. Visible text is a contextual signal, not an unconditional rejection.

Do not let dimensions, file size, source priority, or DINOv3 similarity stand in for aesthetic judgment.

Use a vision API to assess these subjective signals and provide concise reasons. The assessment is advisory: confidence/uncertainty should be surfaced and the human reviewer makes the final decision. DINOv3 similarity must not be used as a substitute for aesthetic evaluation.

## Crop suggestions are non-destructive derivatives

The vision API may suggest a crop or framing adjustment when it plausibly improves composition without harming the image's aesthetic intent. For example, a portrait image with a 9:16 aspect ratio may look better if the crop window is shifted slightly upward. This is an example, not a fixed rule.

Required behavior:

- Return a crop proposal (normalized rectangle or equivalent coordinates), target aspect ratio if relevant, and a short rationale; do not modify the source file.
- Display original and proposed crop side by side, with an adjustable crop window and a clear indication of what would be excluded.
- The reviewer must explicitly approve, adjust, or reject the crop. Do not auto-apply it to originals or silently replace the representative.
- Store approved crops as derived assets/recipes linked to the original media ID and source hash. Track crop coordinates, target dimensions/aspect ratio, generator/provider/model version, approval state and timestamp.
- Exports use the crop only when the user explicitly enables the approved derived variant. Original export remains available and unchanged.
- If the proposed crop removes important subject details, text that is part of the artwork, or otherwise changes the image's meaning, reject it or request human review.

## Quality signals and vision API

Use the vision API to assess aesthetic/completion quality, visual clutter and visible text, and to explain its recommendation. Technical signals remain useful supporting evidence:

- Decode validity, sharpness/blur, compression artifacts, clipping/overexposure where measurable.
- Native dimensions, aspect ratio and possible upscaling indicators.
- Metadata completeness and source/original status, shown as context rather than as automatic aesthetic priority.

Do not treat larger dimensions as automatically better. Avoid presenting model outputs as objective truth. Keep provider/model/prompt version, response status, rationale and review outcome for audit and evaluation. Before choosing a provider, decide privacy and cost controls; sending images to an external vision API must be opt-in and clearly disclosed.

## Safe automatic policy

- Automatic grouping of DINOv3-inferred near-duplicates only uses a versioned threshold policy evaluated on labeled data; do not hard-code an unvalidated threshold. Trustworthy source-declared difference-set relationships may be grouped automatically with source provenance.
- Automatic grouping is reversible and non-destructive; ambiguous or cross-identity candidates go to review.
- Exact duplicates can be recognized by hash independently of DINOv3.
- Representative selection is a metadata decision. Keep all original files and source records; do not physically delete or silently quarantine non-selected images.
- Crop suggestions are proposals only. No crop changes the original, and no crop is used in export without explicit human approval.
- Exports default to the selected representative when representative-only mode is chosen; allow exporting all variants and optionally approved crop derivatives.
- Human choices must be preserved as explicit overrides with audit history.
- Re-embedding with a new model/preprocessing version must not silently rewrite prior human decisions.

## Data model additions

Suggested `visual_groups` fields: `id`, `group_type`, `created_at`, `policy_version`, `review_state`.

Suggested `visual_group_members` fields: `group_id`, `media_id`, `relation_type`, `similarity_score`, `embedding_model_version`, `decision_source`, `decision_state`, `added_at`, `removed_at`.

Suggested `representative_decisions` fields: `group_id`, `media_id`, `decision_source` (`automatic` or `human`), `policy_version`, `quality_profile_version`, `reason_json`, `created_at`, `supersedes_decision_id`, `is_current`.

Suggested `media_quality_measurements` fields: `media_id`, `measurement_name`, `measurement_value`, `measurement_version`, `measured_at`, `state`, `error_code`.

Suggested `crop_suggestions` fields: `id`, `media_id`, `source_sha256`, `crop_rect_json`, `target_aspect_ratio`, `provider`, `model_version`, `rationale`, `review_state`, `approved_at`, `created_at`. These are logical proposals until migrations are implemented.

Enforce at most one current representative per eligible group transactionally. Keep decision history; do not mutate old decisions in place.

## Evaluation requirements

Evaluate grouping separately from representative ranking and crop proposals. For grouping, report precision/recall, hard-negative false positives, candidate recall at K and latency. For representative ranking, collect human pairwise preferences or group-level preferred-image labels; report top-1/top-k agreement and disagreement rates. For crop proposals, collect accept/edit/reject rates and track whether reviewers believe the crop improves framing without losing important content. Include 9:16 portrait examples with varied subject placement, text, watermarks, cropped and alternate-pose examples. Split evaluation data by identity/group to reduce leakage.

Do not enable unattended representative selection by default until evaluation establishes acceptable performance. Human review remains required for final representative and crop approval.


## Tiered grouping behavior

- **Exact duplicates:** identify with content hashes and database-enforced uniqueness; do not infer byte identity from DINOv3.
- **High-confidence near duplicates:** resized or recompressed versions may be automatically grouped only when a versioned policy has passed evaluation on labeled examples. Decisions must be reversible and preserve all originals and provenance.
- **Semantic or broader visual relations:** different poses/scenes, crops that alter content, alternate frames, different character identities, or merely similar composition/style are surfaced as candidate relations for human review. Similarity alone must not silently assert identity.
- **Uncertain cases:** retain as review candidates. Do not substitute an arbitrary fixed score threshold for evaluation evidence.

Every automated and human decision records relation type and decision source. Human decisions override automation until explicitly changed, with audit history preserved.


## Broad visual-association groups and difference sets

An association group may contain several related but non-equivalent images, including difference/alternate artwork sets such as variants of the same Danbooru work. This is a relationship container, not a duplicate bucket. Each member must carry an explicit relationship type and provenance, for example:

- exact byte duplicate;
- resized/recompressed near-duplicate;
- crop or content variation;
- difference/alternate artwork variant;
- alternate pose/frame;
- same subject or character in another scene;
- same artist, or merely similar composition/style.

Use source-provided relationship metadata when the adapter can reliably obtain it, recording the provider and remote relationship identifier/URL. If source metadata is unavailable or ambiguous, make association a human-confirmed decision; embedding similarity alone is not enough to assert a broad semantic relationship. DINOv3 can retrieve candidates for review but must not silently turn all visually similar images into one identity group.

### Representative selection scope

A broad association group does not automatically have one representative for all members. Representative selection operates only within an explicitly eligible subset of interchangeable near-duplicates/variants for the intended export or review purpose. Difference images that intentionally depict distinct expressions, outfits, censorship states, or other meaningful artwork changes must remain selectable as separate variants. Do not exclude them from export merely because they share an association group. Preserve every original and allow users to inspect, keep separate, split, regroup and undo decisions.


## Difference-set representative selection

For an explicit, trustworthy source-declared difference set, automatically create the association and offer two selection modes:

- **Automatic:** select one representative using the configured quality ranking: aesthetic appeal/completion first, then fewer distracting artifacts, with text-free artwork preferred when other factors are comparable. Record the ranking and policy versions and a concise rationale. If the scoring/vision service cannot provide a usable or sufficiently reliable ranking, mark the set as needing representative selection rather than inventing a result.
- **Manual:** show the variants side by side and let the user choose one. A manual decision overrides the automatic choice and is recorded in history.

Representative-only export includes the selected image for each eligible difference set. All variants remain in the managed library, and an explicit all-variants export remains available. Do not physically delete unselected images. This rule applies to source-confirmed difference sets or other groups whose members are eligible substitutes; it does not collapse an entire character, artist, or broad visual-association group to one image.


## Independent analysis lifecycle

DINOv3 analysis is queued by default after successful media import but runs as a separate, persisted work unit. Model/runtime unavailability leaves analysis pending and does not invalidate the import. Embedding or search errors are reported on the analysis job, not by rolling back media. Provide a separate batch analysis/reanalysis action for existing library items and for new model/preprocessing versions. Preserve older analysis outputs and never silently overwrite human-confirmed relation or representative decisions. Display ingest and analysis status independently.


## Layered candidate retrieval

For a newly imported image, run candidate discovery in layers:

1. **Exact duplicate:** use the canonical content hash and database uniqueness constraint; do not rely on embeddings.
2. **Known source relationships:** attach trustworthy provider-declared difference-set relationships and provenance when available.
3. **Near-duplicate candidates:** query a persistent, indexed embedding/search structure for high-similarity candidates. Automatic grouping is allowed only under the separately evaluated near-duplicate policy.
4. **Broad visual associations:** search across the entire library, including other providers, for potential related artwork, poses, scenes or subjects. These are candidates for review unless an explicit trustworthy source relation applies.

Do not restrict cross-source discovery by provider. Use bounded top-k queries and index-backed search; do not load every embedding into memory per image. Persist model and preprocessing versions with vectors and results. Index rebuilds must be resumable. If the index is stale, unavailable or incompatible, show that visual search is incomplete and queue repair/reindexing rather than reporting a complete result.


## Confidence-tiered near-duplicate decisions

- **Exact match:** canonical content hash and database uniqueness decide byte-identical media.
- **High confidence:** only resize/recompression-style near duplicates may be auto-grouped, after the versioned policy passes evaluation on labeled data.
- **Medium or low confidence:** show candidates for human confirmation; do not auto-group.
- **Uncalibrated or incompatible model/index:** do not auto-group; report analysis as pending/incomplete or require review.

Do not invent universal numeric thresholds. Calibrate confidence bands using labeled positive pairs and hard negatives, including meaningful difference variants, crops, alternate poses/scenes, different identities and composition/style lookalikes. Keep original files, provenance and undo history. Human-confirmed relation decisions override automation until explicitly changed. Keep near-duplicate relations separate from broader difference-set associations and preserve meaningful variants in export.


## Model and embedding version migration

Treat the model artifact/version, runtime/export format, preprocessing parameters, embedding dimensions/normalization and distance metric as a compatibility identity. Persist that identity with each embedding and index. Do not compare incompatible embedding spaces directly.

For upgrades, keep the active index serving queries while a resumable background job computes the target-version embeddings and builds a separate index. Ingested media must also be queued for the target version during migration. Track per-item and overall progress, failures, retries and coverage. Validate embedding/index integrity and retrieval quality before an atomic active-index switch. On interruption or validation failure, keep the previous index active and resume or retry the target build. Preserve rollback capability until the new index is accepted; do not delete prior vectors prematurely.


## Visual retrieval result presentation

Group candidates by relationship type first, then sort within each group by calibrated confidence/relevance. Do not present a single global similarity ranking as if it established semantic relationship. Distinguish exact duplicates, resize/recompression near-duplicates, crop/content variations, difference/alternate artwork, alternate poses/frames, same subject in another scene, same artist and composition/style similarity when supported by evidence. Keep uncertain candidates explicitly unclassified or marked for review. Show available confidence, provenance and evidence, and restrict bulk actions to relations for which the action is semantically valid. Similarity alone never authorizes deletion, representative-image selection or collapsing meaningful variants.


## Human-confirmed relationship overrides

Persist human decisions as first-class overrides, distinct from model-generated relationship candidates. Model upgrades, embedding/index rebuilds and batch re-analysis may update model scores and generate new candidates, but must not silently change or delete an override. The user can explicitly edit or clear an override to permit reassessment. Keep an audit trail including media IDs, relationship type, decision source, timestamp and prior state. If a schema migration makes a stored decision ambiguous, flag it for review rather than silently reinterpret it.


## Visual analysis failure and recovery

The default policy retries retryable DINOv3 analysis failures automatically up to three attempts. When exhausted, mark the analysis item failed/deferred, expose an actionable error and provide a manual retry action. Persist attempt count and failure history across application restarts; restarting must not silently reset the retry budget. Use bounded backoff for transient failures, and do not repeatedly retry permanent model/configuration incompatibilities. A successful media ingestion remains successful regardless of analysis failure; the analysis queue is independent of ingestion and must not block unrelated gallery operations. Manual retry begins an explicit new cycle while preserving previous attempts and errors.


## Analysis queue scheduling

Prioritize DINOv3 analysis for newly ingested media over bulk analysis/backfill of existing library items. Backfill runs using remaining capacity so a large historical backlog does not indefinitely delay newly added media. Persist queue priority and expose new-ingestion analysis progress separately from backfill progress. Ensure backfill still makes progress under sustained ingestion (for example, via a bounded fairness policy); failed items must not block unrelated work. Manual priority controls may be added later but are not required for the initial policy. Ingestion completion and visual-analysis completion remain separate states.


## Pause and cancellation semantics

Visual analysis and backfill jobs support pause and cancel. Pause prevents new work from being dispatched and allows safe handling of in-flight work; resume continues the remaining queue. Cancel removes not-yet-started items from that job and requests cooperative cancellation at safe checkpoints for in-flight items. Preserve all already committed valid embeddings/results and index data, media files and human-confirmed relationship overrides. Do not report incomplete outputs as completed; clean up or reconcile temporary artifacts safely. Cancellation must not stop ingestion or unrelated jobs. Persist job state across restarts. A cancelled job is terminal; an explicit rerun creates a new job and may reuse compatible valid results.


## Resource budget and performance target

The initial target library size is up to 50,000 images. Do not design the initial implementation around a one-million-image target or introduce distributed-scale infrastructure without measured need. Run DINOv3 inference and index work in the background with conservative defaults to protect desktop responsiveness. Allow configurable inference concurrency and batch size within safe bounds; determine shipped defaults through benchmarks on supported hardware, not invented CPU/GPU/RAM assumptions. Benchmark throughput, peak memory, index build time, retrieval latency and UI responsiveness at representative sizes up to 50,000 images. Resource tuning must preserve durable job state, safe pause/cancel, index integrity and independent ingestion.


## Inference device selection

Use CPU for local DINOv3 inference, as requested on 2026-10-23, even when the installed PyTorch supports CUDA. Do not automatically probe or select CUDA. Preserve committed valid results and never mark incomplete output as complete. Retry only affected work, report the selected device, and keep analysis failures independent of ingestion. Benchmark CPU on representative hardware before setting performance expectations.


## Model distribution and storage

The application manages DINOv3 model downloads; users do not need to fetch model artifacts manually. Model files are separate from the application installer and are stored in a dedicated model directory. Provide a sensible platform-appropriate default under the user's application data area, and allow the user to choose a different directory to control disk usage. Show the active model path and provide a way to change it. Download into temporary files, verify integrity against trusted published checksums or equivalent release metadata, and only promote the files into the active model location after verification succeeds. Interrupted or invalid downloads must not be treated as usable models; retain any previously working model until a replacement is verified. Keep model artifacts and versions identifiable so runtime compatibility and embedding migration policies can be enforced.

**Status:** User-confirmed distribution policy; exact model artifact source, checksum metadata, directory UX, download recovery and implementation remain to be completed.
