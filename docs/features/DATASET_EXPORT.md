# Dataset export

Artist page, character page and global center use one ExportService. Scope presets: current artist, current character, artist plus character, multiple artists, multiple characters, custom filters, whole library. Multi-select within one category defaults OR; artist plus character defaults AND. Character export defaults to linked media, with options to exclude media linked to other characters or include all associations.

Filters: review state, rating, resolution, source, tags, missing text and DINO variants. Default includes only Keep; pending, unsatisfactory and needs-review are excluded unless configured. Representative-only export uses the automatically selected most-aesthetically-appealing image per eligible source-confirmed difference set by default; users can manually override the choice, and all variants remain available through an explicit all-variants export option. Broad association groups must not be collapsed to one image unless the selected relation set is explicitly marked interchangeable for that export purpose.

Layouts: artist/character folders; nested artist/character; or images/, captions/, tags/, raw_tags/, manifest.jsonl. Conflict choices: skip, overwrite, auto-rename, cancel. Preview counts, exclusions, disk estimate and conflicts. Profiles reusable; job snapshot immutable, resumable and logged. Hardlinks are same-volume dependent and can expose in-place mutation risks. Manifest includes media ID/path/hash, sidecars, associations, source and review state.

## Training-ready flat export and verified incremental refresh

New export jobs default to `flat` layout: `media_<id>.png|jpg|webp` alongside exactly `media_<id>.txt` in the selected destination. The selected Tag or Caption artifact determines the TXT content. Per-item provenance and integrity metadata are stored in hidden `.bdm-manifests/media_<id>.json` files rather than cluttering the training root. The UI can explicitly switch to the original one-folder-per-image layout; old jobs without a layout snapshot retain that legacy behavior.

Rerunning a flat export checks the existing image hash and skips unchanged file pairs. If only an automatically exported TXT changed, it is atomically replaced **only** when the prior manifest proves the existing text and image match the previous exported version. A manual modification, unknown pre-existing text, or image hash mismatch yields an integrity error rather than overwriting the user's data. The task keeps its persisted cursor for bounded resume.

## Offline linked-group split

`bdm dataset-split --input plan.json` plans train and validation partitions without
opening a catalog or modifying media. Use `--input -` to read stdin. Example:

```json
{
  "asset_ids": [1, 2, 3, 4],
  "links": [[1, 2], [2, 3]],
  "seed": 42,
  "validation_basis_points": 200
}
```

Supply an explicit link for each known duplicate, variation, edit pair,
or derivation connecting the selected assets. Links are transitive: IDs 1, 2
and 3 share a cohort. If links reference additional graph members required
to preserve connectivity, include their IDs and filter only after splitting.
Unknown or duplicate IDs fail; repeated links are harmless. This command does
not discover links or prove that the input graph is complete.

The single JSON report records the versioned algorithm, seed, requested ratio,
actual counts and sorted per-asset assignments. The ratio is a deterministic
target over cohorts, not a guarantee over images. Small cohorts or a few very
large linked groups may yield different proportions or an empty partition.
Freeze the report alongside the dataset to reproduce its exact splits; adding a
link can merge cohorts and change a partition. This is a planning command,
not an immutable snapshot or an automatic export policy. The input is limited
to 128 MiB, 1,000,000 IDs, and 4,000,000 links.

## Offline training recipe planner

For approved, revision-bound annotations, the separate
[versioned recipe planner](../data/DATASET_RECIPE_V1.md) selects a reproducible
mix of caption formats and train/validation cohorts from supplied frozen
content references. It does not create or protect catalog-backed snapshots.

## Offline pinned snapshot

Use the [offline snapshot](../data/OFFLINE_SNAPSHOT_V1.md) commands to
pin a completed, approved flat export to an independent content-addressed
store and verify it without reopening the export or library.


## 普通训练目录的增量标注索引

通过桌面训练导出再次写入同一普通训练目录时，程序会重新核对选区、当前图片、文本和区域标注。只有本轮规范化 JSONL 的 SHA-256、磁盘上的 `annotations.jsonl` 和已完成的索引回执三者一致，才原样复用索引与回执，不另写一整份临时 JSONL。仅凭文件名、时间戳或待完成回执不会跳过校验。

标注或审核证据变化仍按原流程更新；程序中断留下的待完成回执仍走恢复流程，人工改写且无有效回执的索引不会被覆盖。该优化仅针对索引与回执：数据库暂存、完整性读取、导出运行报告及其他配置不等于零开销，已经冻结的配方包也不会因此变成可写目录。
