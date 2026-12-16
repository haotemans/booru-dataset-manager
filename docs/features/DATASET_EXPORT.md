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
