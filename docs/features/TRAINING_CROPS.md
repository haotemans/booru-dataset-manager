# Automatic training crops and native-size export

The review ratio buttons define the source selection. Crop confirmation uses
an automatic native-pixel plan: keep the selection at its original scale and
align both output dimensions to 32 by trimming edges. There is no area ceiling
and no automatic downsampling, including selections larger than the 2048 tier.
There is no manual resolution selector. The toolbar shows an approximate
768/1024/1536/2048 tier, determined by the nearest equivalent-area resolution
`sqrt(width * height)`, and the save button shows the actual pixel dimensions.
The tier label never triggers resizing by itself.

`bdm_domain::training` follows the local sd-scripts
`BucketManager(no_upscale=True, reso_steps=32)` geometry, including integer
rounding and centered edge trimming. Images are never enlarged. The selection
and resulting image must have a short side of at least 576 and at least
550,000 pixels. All confirmed crop/repair outputs and optional resolution
variants are saved as lossless PNG with a matching `.png` filename; source
post extensions and original bytes remain unchanged. Source selection, resized
dimensions, trim offsets, final dimensions and native-pixel mode are
recorded with the edit. A nominal aspect label can differ slightly from the
final rounded bucket ratio.

For newly saved native edits, `current_edit.source_crop` in the Agent media
details is the effective rectangle in the verified original's pixel space.
It uses top-left `x,y` and `width,height` (exclusive right and bottom). It
includes all native offsets and alignment trims, even after another native
crop or a same-size repair. `crop` is still relative to the immediate parent.
Legacy, resampled and unverified chains may return null; never assume zero
offsets. This records spatial geometry, not pixel equality or evidence of a
visible attribute. Inspect the final image again before re-annotating it.

Retention is one complete original download and one current edited PNG, plus
one disposable preview thumbnail. Before an edit, an unchanged download needs
only one image file. Imports keep a separate `downloaded-original.<ext>` only
when transparency processing changes the working bytes. Edits preserve one
hash-verified original archive and replace the current PNG; they do not create
undo images or retain successive crop/inpainting versions. Crops and source
URLs remain in metadata. The review action **Restore complete original** returns
to the full verified download, rather than to a historical edited version.
Re-download likewise replaces the working result without an extra backup image.
Legacy files without a verified original are never silently called restored.

## Default: native-size flat export

All approved images with the selected successful text artifact are eligible,
regardless of their resolution tier. Each current image is copied byte for
byte, alongside its matching TXT, into the same directory. Export performs no
resizing, upscaling, tier filtering or tier-based folder splitting. Manually
modified images are protected, and existing text is preserved.

Re-exporting into the same managed directory updates the owned current image,
including a restored larger PNG with the same filename. Existing TXT files are
kept byte for byte, including their encoding and line endings; only missing TXT
files are created. This applies to flat, folder and multi-resolution layouts.
An existing TXT also permits an image-only refresh when the library has no
current completed text artifact; missing text is never synthesized or uploaded.
Ownership is checked against the prior image/source/hash receipt before replacing
an image. Manual image changes and unowned format collisions stop that item.
Old image formats are removed after the new image is verified. No image `.bak`
files are created, and matching hash-verified legacy export backups are removed.
A temporary metadata intent allows interrupted updates to resume without an
extra permanent image copy.

`dataset.toml` is a **1024 training reference**, with `enable_bucket=true`,
`bucket_no_upscale=true`, `bucket_reso_steps=32`, and random crop/flip/color
augmentation disabled. The trainer may resize or trim larger/unaligned inputs
when it loads this native-size export; exporting itself does not. This replaces
the former behavior that inferred the training resolution from the largest
crop ceiling and rejected mixed native dimensions. The local Anima/Moss entry
points use the managed reference when given its export directory.

## Optional: multiple resolution copies

An explicit, default-off export option generates separate `768`, `1024`,
`1536` and `2048` directories. Each contains flat image/TXT pairs and its own
matching `dataset.toml`. Variants are derived from the current image without
modifying it. Small images are not enlarged: an image can have identical
sizes in several larger-ceiling directories. A variant that cannot meet the
576-short-side/550,000-pixel floor is omitted; an image with no valid variants
fails the task with an explicit reason. Each generated variant is checked to
remain geometrically unchanged by the corresponding training configuration.

The configs use absolute export paths. Export again after moving the dataset.
Provenance is under `.bdm-manifests`; manual config changes are preserved and
reported as integrity conflicts. Cropping does not prove that existing text
still describes the cropped content. Review captions before training; neither
cropping nor exporting invokes an API or regenerates descriptions.

## Historical JPEG remediation

The explicit offline `--repair-crops-png <private-backup-dir> --catalog <absolute-db>`
command audits legacy JPEG crop records. Adding `--apply` first backs up the
SQLite catalog and each replaced JPEG. Only direct crops with a hash-verified
downloaded original, matching parent snapshot/bytes and an unchanged saved crop
geometry are rebuilt. The PNG is regenerated from that original, never from the
already recompressed JPEG. Unverifiable history is reported and left untouched.
Re-export migrates an owned JPEG/WebP pair to PNG after image hash and source
checks. Existing text is preserved; the verified new image replaces the old
format without retaining an image backup.

For an explicit verified-original rebuild, add `--native-originals <directory>` to
the offline repair command. Each `media_<id>/original.jpg` must match both the
source-post MD5 and the verified parent SHA-256. Retained original downloads or newly downloaded
originals with identical verified bytes are accepted. The old working PNG and catalog
are backed up; the original crop selection is regenerated at native scale,
never at its previous smaller area ceiling. Missing/invalid original files prevent
changes. Only 32-alignment edge trimming remains. Legacy saved crop plans without
`native=true` retain their old meaning when read; they are not silently relabeled.

## Leased A/B comparison (CLI and MCP)

For a curate job, view the current image and flag a preliminary crop candidate.
Use `work_preview` once for A (protect the composition), then for B (an alternative
only if warranted). Inspect **both returned images**. Each response identifies
`preview_slot`; `crop_comparison` contains the retained A/B proofs and their
actual native selections. Repeating a selection does not consume another slot;
a third distinct preview replaces the least recently previewed one. The receipt
is scoped to this lease and current SHA, and survives a client restart.

Example second preview payload for a 960×1280 image, after a 3:4 proposal
for the same area:

```json
{
  "ratio": "4:5",
  "bbox_1000_xyxy": [0, 0, 1000, 940],
  "reason": "Retain the full width while trimming the bottom strip",
  "model": "unknown",
  "composition": {
    "protected_regions": [[100, 100, 900, 800]],
    "removed_regions": [[0, 960, 1000, 1000]],
    "predicted_benefits": ["Remove an empty margin"],
    "risks": ["Less space below the subject"]
  }
}
```

`composition` is optional for existing clients. Protected and removed boxes
are half-open xyxy normalized to 0..1000 in the **full current image**, not
the display or proposal. Up to 32 boxes per list; up to 8 observations per
list of at most 256 UTF-8 bytes each. After 32-pixel alignment the server
requires complete protection and zero intersection with removed boxes.
It cannot verify that the Agent identified the correct subject or visually
inspected the previews.

Echo the chosen ratio, input bbox and native `preview_sha256` with reason and
model into `work_apply` or `work_apply_view`, **not** a slot alone. Leased
crops always preserve the verified original. Inspect the saved image again
before final assessment. For ORIGINAL use `crop_outcome=not_improved` on
final assessment; for a replan preview again, or hand off to human review
through existing controls. Handoff, expiry or release discards the previews.
Do not send the extra composition fields inside the apply payload.

## Oversized static PNGs

Local import, checked preflight and Agent `view` support non-interlaced,
non-animated PNGs with either edge over 16,384 or over 256 MiB of decoded
pixels. The source is still subject to the **64 MiB encoded import limit**;
the streaming path additionally requires at most 32,768 pixels per edge
and 320,000,000 pixels total. PNG row decoding has a 16 MiB ancillary data
budget. One row-streaming operation runs at a time per process. The entire
compressed stream is read and checked, even for a small region: this bounds
memory, **not** I/O time. JPEG and WebP do not have this fallback.

The checked source bytes are retained unchanged. If flattening is requested,
oversized images with transparent pixels (or 16-bit alpha, for which the
8-bit preview cannot prove opacity) are refused. Use `flatten_transparency:
false` to preserve transparency. No reduced image is substituted for an
original or used as input to a native edit. Full-resolution edit, export and
other decoders may still reject images over their own resource limits.

The 384px thumbnail and 256..2048px Agent views use an alpha-weighted box
reduction with nearest-integer aspect fit, no upscaling. `view_transform`
records the decoded-byte estimate, decoder type, EXIF orientation and the
selected native rectangle in source pixels. No implicit orientation is
applied. First inspect the entire view, then request a normalized
`bbox_1000_xyxy` for a detail. The full-resolution selection remains in
`native_view_dimensions`; do not use returned JPEG/PNG dimensions as native
coordinates. Repeat requests reuse the revision-bound display cache.

Run the opt-in large synthetic import and viewing test with
`cargo test --locked -p bdm-infrastructure --lib extreme_portrait_10000_by_30300 -- --ignored --nocapture`.

### Native crop and restore on an oversized PNG

For the static PNGs above, the native crop path can select a region of up
to 256 MiB decoded from an 8-bit-per-channel source (including expanded
palettes and grayscale). It reads whole rows and retains only the native
selection. This is **not** the display reduction: it preserves source channel
values including colors under zero alpha. Larger results and oversized
16-bit sources fail closed, rather than being downscaled or truncated.
The ordinary preview proof, explicit apply and original archive checks still
apply. Restoring a verified original regenerates only its thumbnail by row
reduction, not the archived bytes. This does not extend full-resolution
inpainting, desktop display or training export decoders.
