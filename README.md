# Booru Dataset Manager

**Start here:** [仓库结构与文档导航 / Repository map](docs/README.md) · [Development and CI rules](AGENTS.md)

The optional headless `bdm.exe` provides JSON CLI commands and stdio MCP using the same local operations as the desktop. Durable Agent jobs, download queues, inspection leases, bucket planning and failure recovery boundaries are documented in [Agent control plane v3](docs/agent-control-plane.md).

在 **画师 → 单个 Danbooru 画师 → 画风聚类** 中可直接比较本地作品，查看 [交互式画风时间轴和分时期训练标签说明](docs/ARTIST_DATASET_SYNC.md#画风聚类)。使用 `bdm.exe artist-style --help` 查看命令行参数。聚类在本机运行，原图库和导出文件保持不变。

Image sources are selectable in System Settings → 图片来源: Danbooru, Safebooru (`safebooru.donmai.us`, General-only with shared Danbooru IDs/account), and Gelbooru. The existing Automatic mode remains Danbooru → Gelbooru. See [provider integration and live verification limits](docs/integrations/SOURCE_PROVIDERS.md).

A Windows desktop application for managing booru-sourced image datasets, visual identity, metadata sidecars, dataset export, and versioned ModelScope backups.

> **Project status:** Danbooru static-original download, SQLite v3 media/source persistence, character hierarchy, protected tag normalization, text-only AI optimization, local pHash/DINOv3 candidate analysis and dual-signal deduplication, coordinated deletion and basic dataset export are connected. See [implementation status](docs/planning/IMPLEMENTATION_STATUS.md) for verification and remaining work.

V4 开发和独立验收见 [V4 工程账本](docs/v4/PROGRESS.md)。未通过最终验收前，仅使用隔离测试图库。

## Run the desktop UI

Crop confirmation preserves the selection at native scale, aligns dimensions to 32 by edge trimming, and never resizes it. The toolbar shows the approximate tier and actual save dimensions without requiring a manual tier choice. Default flat export copies all eligible tiers at their current resolution, with matching TXT files and a 1024 training reference; the trainer handles any necessary scaling. Optional multi-resolution copies are explicitly enabled. Original downloads remain archived. See [training crops](docs/features/TRAINING_CROPS.md).

For a Windows test build, download `bdm-desktop-windows` from the matching successful [Rust CI run](https://github.com/haotemans/booru-dataset-manager/actions/workflows/ci.yml), extract the whole ZIP, and launch `bdm-desktop.exe`. The same package contains the optional `bdm.exe` CLI/MCP entry point. See the [repository map](docs/README.md) for the source layout and package boundaries.

Open a thumbnail to browse the current order, or use **开始审核 / 继续审核** for undecided images in the current scope. Both entry points advance after a successful decision by default. **更多 → 自动下一张** saves a separate preference for each. Press **W** to keep, **S** to mark pending deletion, **A** to go back, **D** to skip without changing a decision and **Z** to undo recent decisions one at a time. Marking, leaving and finishing a review never delete files. A decision requires a displayed preview of the current image.

Review preloads nearby whole-image previews. Zooming in or editing loads the current local file for detail. **系统设置 → 图片查看 → 审核时自动加载原图** can also request detail on every image change. Click **原图** in the viewer to toggle detail. Opening a local file does not download the source.

Press **C** to crop or **R** to repair. Switching crop ratios keeps the frame centered on the previous selection where possible. In **纯色填充**, use the eyedropper or Alt-click to sample a pixel and fill a selection or paint directly. You can also correct a model preview before saving. Hold **按住对比** or Space to view the input, and use **Z** to undo draft edits. Saving returns to the same image for review. Local DINOv3 and inpainting inference use CPU even when CUDA is available.

The review toolbar’s **重新下载** action first asks for confirmation, explaining that source restoration replaces the current crop/repair and keeps a backup. Cancel or Escape leaves the image untouched and does not start a download. After confirmation, a status popup opens. Downloading, validation failures and completion remain visible above review; close the result popup to continue. Saved crop/inpainting edits can be replaced with a validated source original, restoring its dimensions and retaining the previous file in a `.redownload-backup-*` file beside the image. Unsubmitted previews must be confirmed or discarded first. This action is independent of the image-edit second-confirmation preference.

Image review gives the image the full width by default, followed by three fixed rows. The first row has wide-to-tall aspect buttons, including 21:9, 7:5 and 5:7, with free/source aspect modes at the end. Clicking the selected ratio again cancels its selection without saving; clicking another ratio switches the crop. The second row has **裁剪确认** (direct save), **局部修复**, **描述**, original/open/redownload and zoom controls. The third row has **通过**, **拒绝**, auto-advance and navigation. Reject queues the image for the final deletion confirmation; it does not immediately delete the file. The pending-review button and its `2` shortcut are removed. **更多** contains crop adjustment/exit, restore-previous-version and inpainting confirmation preferences.

Download, deduplication, API optimization and export task status/continuation controls appear only on **总览**. Artist/character collection and image-gallery pages retain launch buttons for the current selection, without duplicating global task cards. Task history remains in **运行日志**.

Use Rust 1.88 or newer and a native platform linker (MSVC Build Tools on Windows, or a configured MinGW toolchain).

Runtime diagnostics are saved locally in `data/logs/desktop.log`; Rust panics also produce `data/logs/crash-<timestamp>-<pid>.log` with the source location and a forced backtrace. Recent crop actions include the media ID, image dimensions, ratio and selection bounds. Logs include startup/build identity and normal exit; an abrupt native/OS termination may leave only the last recorded action. Logs are not uploaded. The previous runtime log is retained as `desktop.previous.log` when the file exceeds 5 MiB at startup. If a build supplies matching Windows debug symbols separately, keep them beside the executable when investigating a crash.

```powershell
cargo run --locked -p bdm-desktop
# Explicitly enter the in-memory sample preview:
cargo run --locked -p bdm-desktop -- --preview
```

First normal startup creates an empty collection catalog; later launches restore saved artist/character records. On either collection page, query a complete Danbooru Tag, review its category and API count, then confirm addition. Queries run in the background; duplicate additions reuse the existing record. Select cards or enter a collection gallery and click **下载图片**. Downloads run in the background with bounded retries, cancellation, saved cursors and explicit resume. See the [collection workflow](docs/features/COLLECTION_CATALOG.md).

Developers can use `--preview` to load in-memory samples for cards, grid/masonry layouts, filters, selection and image review, including a rejected-image list and explicit batch-deletion confirmation; there is no sample-mode button or sample suffix in the window title. Sample deletion affects only the current session; production deletion uses a durable cleanup journal for originals, sidecars and database references.

AI API profiles support masked API Key input and secure Windows Credential Manager storage, isolated by stable profile ID; ordinary settings contain only non-secret metadata. Saving does not make network requests; text-only AI jobs are available from **优化**; explicit connection tests remain pending. The [UI design and interaction guide](docs/overview/UI_DESIGN.md) records page ownership, scope rules, preference storage and native screenshot commands.

In **系统设置 → Danbooru**, enter a username and API Key, then save. Windows stores the identity/key pair in Credential Manager; the ordinary preferences file stores only the username. A blank key preserves the saved key for the same account; changing accounts requires a new key. Saving does not make a network request. Explicit Tag queries use saved credentials, or anonymous access when no account is saved. The latest public Tag smoke passed; the saved account failed explicit profile verification. The Add dialog offers inline credential correction and user-selected anonymous retry; System Settings has a Verify Connection action. Successful authenticated access is not verified. Public original ingestion is verified; authenticated access still depends on valid saved credentials.

Artist and Character lists use one toolbar delete entry: click it, select cards, then confirm deletion of the selected records AND their associated unique images. Cards have no individual trash buttons. Deleting an image also removes its owned data and references in other views; unrelated images and unselected collection records remain. The confirmation lists both record and image counts and affected thumbnails. SQLite v1 also supports confirmed deletion of collection records with zero local images. Real image cleanup is connected; running workflows gate destructive actions and changed scopes require reconfirmation.

Collection/media metadata and preferences are stored under the project directory: `data/catalog.sqlite3` and `data/app.ron`. Default originals and sidecars live in `data/library/`. Development startup discovers the repository from the executable location; a standalone packaged executable uses its own directory. Changing the managed-media root preference affects new imports and does not relocate existing data. `--preview` and `--capture` skip the real catalog, source credentials and Tag requests.

Use the [manual ModelScope backup and restore commands](docs/features/MODELSCOPE_BACKUP.md) to back up the catalog and managed images to a private dataset.

## Planned architecture

- Rust workspace with an `egui`/`eframe` desktop application
- SQLite-backed metadata and migrations
- Managed original media with exact-hash duplicate detection
- DINOv3 embeddings and human-reviewable visual-identity matching
- Three UTF-8 sidecars per image: `*.raw_tags.txt`, `*.tags.txt`, and `*.txt`
- Independent artist, character, optimized-tag, and caption processing targets
- Dataset export profiles and resumable jobs
- Manual, versioned ModelScope dataset backups with SHA-256 verification

## Requirements and safety principles

- Original raw tags are provenance and must not be silently rewritten.
- Unknown or ambiguous domain-specific tags must be preserved for review, not guessed or generalized.
- Artist and character names are protected from AI rewriting.
- AI image upload is opt-in; API keys and session credentials must never be sent to AI providers or committed to source control.
- Source adapters must respect provider authentication requirements and access restrictions.
- A backup is considered current only after its complete manifest and all required objects have been verified.

## Development status

Default acquisition is static images only: skip GIF, videos (WebM/MP4 and other formats), and other animated images. The default configuration, desktop preference compatibility and domain type gate are implemented; original classification, bounded transfer and actual PNG/JPEG/WebP format/dimension/animation validation are connected. Unsupported static formats are skipped explicitly. See [ingestion pipeline](docs/features/INGEST_PIPELINE.md).

The implementation-status document distinguishes specified, implemented, and verified work. Build, platform integration, model inference, provider authentication, and remote-backup behavior must not be marked verified until the relevant checks have actually run.

## License

License selection is pending. Do not assume this project is licensed for redistribution until a license is added.

## Download, optimization and deduplication

- **下载来源:** System Settings → 图片来源与 Gelbooru 备用 supports 自动：Danbooru → Gelbooru, 仅 Danbooru and 仅 Gelbooru. Gelbooru uses its own numeric User ID/API Key, stored separately in Windows Credential Manager. Automatic download fallback occurs after bounded network/service retries or zero eligible primary results; authentication failures, Cloudflare challenges and rate limits do not trigger it. Source/cursor/fallback reason persist with each job. The SQLite v6 migration backs up older catalogs and namespaces remote post/tag IDs by provider; identical images still share one managed file. Gelbooru metadata, tag categories and original downloads use the official DAPI/CDN independently of Danbooru. Account-authenticated live access still requires a user-configured Gelbooru account; automatic character implication discovery remains Danbooru-specific.
- **标签合集:** Open 画师 → 添加 → 标签合集 (or use 标签下载). Enter exact Danbooru tags separated by spaces, for example `official_art zenless_zone_zero`, to download posts matching **all** terms. Saved queries appear as **标签合集** cards on the Artist page and open one gallery for review, cropping, optimization and export across the entire batch, including posts without artist tags. Each image retains its actual source artists; the query name is never inserted as an artist tag or caption identity. Save a collection for later or choose 保存并下载; progress remains in 总览, existing images are reused, and previous saved queries appear on the Artist page automatically. Wildcards and search operators are unsupported; source permissions still apply.
- **下载图片:** Select artist/character cards or enter their gallery. Default originals live in the project's `data/library/`; a configured absolute managed root is used for new imports. Images must be static PNG/JPEG/WebP with a default minimum short side of 800 px and at most 64 MiB. System Settings → Download scope lets you save a different minimum (1–16384 px); new jobs use it and resumed jobs retain their original threshold. Raw tags and source identities remain preserved.
- **角色分级:** Expand the Character page hierarchy. Download completion queues cached alias/relationship discovery; manually refresh, confirm/correct base-to-variant relations, and edit mutually exclusive costume groups. Cyclic relations are rejected and manually removed candidates remain rejected. Only confirmed relationships remove redundant base tags; ambiguous variants stay visible in Tag Management.
- **优化:** Choose one target (tags or caption) and a saved OpenAI-compatible profile. Requests are strict JSON, exclude artist/character/unknown protected names, and merge names locally. Caption output requires review. Reviewed text is retained; prior artifact versions remain in SQLite.
- **下载 → 去重流水线:** New commits enter a durable queue while later images continue downloading. One dedup worker consumes batches of up to 64. pHash <= 2 and DINOv3 cosine >= 0.997 follow D-123–132. One signal produces a review candidate; two signals use aesthetic-if-available, resolution, PNG and confirmed watermark-free priority. Deletion is permanent, preserves source/collection associations and records an audit entry. Pause stops automatic continuation; **继续自动去重** resumes queued media. Restart needs explicit resume. Missing-model/failed items remain available for later retry.
- **手动标签处理:** Tag optimization, caption generation and online alias/character discovery start only when you click their controls. Downloads preserve source tags and apply saved deterministic local rules; they never dispatch AI optimization or metadata discovery.
- **导出:** Choose tags or caption plus an absolute destination. The initial layout writes one `media_<id>/` folder per Keep image, selected text as `<basename>.txt`, and an integrity manifest. Existing output must match both image hash and text; conflicts stop the job rather than overwrite.

For local DINOv3 development, run `powershell -File scripts/setup_analysis.ps1`; **系统设置 → 下载模型** downloads the pinned model and checks the published SHA-256. This machine's model is prepared under `models/dinov3/` and the isolated Python runtime under `target/analysis-runtime/`. Release packaging of that runtime remains pending. Images never leave the computer during DINOv3 analysis; this version's AI requests contain text only.

## 批次迁移

[把一个筛选与标注批次带到另一台机器](docs/portable-batch.md)：支持离线批次导出／导入、私有魔搭仓库备份／导入，以及从批次 JSON 选中恢复点。
