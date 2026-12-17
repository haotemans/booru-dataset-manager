# Captions and tags

Applied character relations stay effective without repeat review. The Character page shows only unresolved ambiguous relations; optional applied-rule inspection, source refresh, offline retry and manual edits are in System Settings → Character relations → Character relation settings. Completed automatic work consumes no Character-page space.

Implemented: immutable raw sidecars, independent tags/caption artifacts, local protected-name merge, confirmed character hierarchy with coexisting variants preserved, exact-term protection, manually triggered background metadata discovery and reviewed/optimized artifact preservation. Download/dedup is an automatic pipeline; AI tags/captions and online alias/character discovery run only after explicit user action. Imports still materialize deterministic local tags using saved rules. Cached lookups and manually rejected character relationships survive restarts. The full classification/approved mapping vocabulary below is still being built; see [delivery and remaining limits](../planning/WORKFLOW_DELIVERY.md).

Three independent UTF-8 sidecars per basename: image.raw_tags.txt (source provenance, preserve order/text, never AI-rewrite); image.tags.txt (meaning-preserving normalized tags); image.txt (factual natural-language training caption). Each artifact has its own version, hash, source/model/prompt config, state, error and review status. Unselected targets are untouched; a failed target does not roll back successful targets; reviewed content is never silently overwritten.

Review tabs are ordered 原始标签 / 优化标签 / 自然语言 and initially select raw source text. Automatic import formatting (`local-normalization-v1`) is not an optimization result and does not populate the optimized tab. Generated tabs show only nonempty, provenance-bearing results in `complete` or `needs_review`; pending human confirmation remains visible. Without a target-specific optimization job or result, show 尚未优化标签 / 尚未优化自然语言 and disable Copy; no text-confirmation action is offered. Existing jobs without results show their running/paused/failure status. Reading or switching tabs never starts optimization. Tags and natural language remain independent; raw source storage preserves source order, whitespace and underscores. Review display and Copy suppress a redundant base character only when its confirmed specific variant is also present; a lone base survives. The same filter applies to optimized-tag display and tag exports (including previously reviewed artifacts), while stored source text and reviewed artifacts remain unchanged. Captions are not filtered.

Preset 默认数据集优化: artist enabled, local formatter emits @artist name and never sends artist name to AI; character enabled, canonical library name in plain format and never AI-rewritten; tags enabled, AI processes ordinary tags only and protected names are merged locally; caption enabled, factual training description. Artist-only must not call AI. Caption-only must not change tags/artist/character; tags-only must not change caption.

Classify artist, character, work-specific, anatomical/technical, visual feature, ordinary descriptive, and ambiguous/conflicting terms. Strong protection forbids deletion/generalization; conditional mapping requires reviewed canonical mapping; ordinary normalization permits meaning-preserving changes only. Unknown terms stay unchanged and require review. Never infer domain-term definitions without trusted evidence or human confirmation. Use exact normalized matching and explicit aliases, not naive substring matching.

Validate protected-term coverage, approved mappings, unauthorized replacements, unsupported additions, raw-source immutability and association stability. AI semantic judgement is supplemental, not the sole approval criterion. Write via temp file and atomic replace where supported; preserve prior valid versions.

Character relationship automation (2026-10-22): active exact Danbooru implications between two known character tags automatically enter redundant-tag normalization after canonical-name, human-rejection and graph-cycle checks. Cached candidates bearing the prior discovery provenance are processed locally on entering the idle Character page, with an explicit retry action; source refresh still starts only when clicked. Existing manual confirmations/groups and removals survive. Untrusted inferred candidates and cycles remain pending; implication alone never creates an exclusivity group or chooses between specific variants. Automatic processing updates only unreviewed local-normalization tag artifacts, preserving raw source tags, captions, AI outputs and reviewed text.

Character co-occurrence correction (2026-10-22): only remove the redundant general tag corresponding to a verified specific variant. Keep other characters and every specific variant, including multiple forms/costumes of the same character depicted together. Tag co-occurrence alone does not establish a conflict. The Character page no longer offers exclusivity groups, and previously saved group values remain compatible but cannot produce co-occurrence warnings or force tag review.

API failure diagnosis: a successful HTTP status is not an accepted optimization result. Detect `finish_reason=content_filter` and explicit refusal before parsing content; persist a bounded per-image failure history plus a sanitized `api_batch_failure` audit entry without response bodies, credentials or source text. Successful retries clear current per-image errors, while audit history remains. The dashboard shows accepted results within the selected scope, retry counts, target mode and the latest failure reason; cursor traversal is not success progress. Historical tasks created before this logging change cannot recover missing server responses.

Generated coverage (2026-10-26): review tabs, gallery presence filters and dashboard coverage share `TextArtifact::is_generated_output`. Nonempty provenance-bearing results in `complete` or `needs_review` count as generated; imported local normalization, missing provenance, empty output and unsuccessful states do not. Generated coverage does not confirm text or make pending captions eligible for export. Tags and natural language remain independent. Task failure messages describe the latest failed batch and preserve earlier successful results.

Caption name layout (2026-10-26): locally merge artist names first, character names second, then the natural-language description, separated by comma-space. Both name categories follow the selected text-name format (default artist `@name`, character `name`). Remove hardcoded `Characters:` / `Artist: @artist` suffixes from new captions. Existing unreviewed captions may be locally versioned into this format only when the exact old suffix matches the normalized source names; preserve provenance, source text, review state and successful job IDs, without a new API call. Arbitrary prose and already formatted captions are unchanged.


## Dual prompts and one-image/one-TXT AI labeling (feature branch)

API profiles now store independent, editable natural-language and Tag optimization system prompts, with separate restore-default actions. Existing saved profiles use safe defaults for these new fields. The strict JSON envelope, IDs, protected-name handling and response parser remain mandatory regardless of user prompt customization.

When **send images + paired TXT** is enabled, both optimization targets use vision. Each individual request carries exactly one managed image (in-memory JPEG preview) and the UTF-8 same-basename `.txt` content as `paired_txt`, alongside ordinary-source-tag reference data. Requests are still linked to stable media IDs. Missing, malformed or oversized paired TXT prevents that image from being uploaded and marks the ID for recovery. A blank TXT is permitted because newly imported media can have an empty caption sidecar. Files are read at dispatch, not copied into logs.

Image-enabled Tag mode may introduce visible descriptive tags or fix ordinary-tag inaccuracies. Such output always requires human review. The text-only Tag mode retains the original strict meaning-preservation/set-equality protection. Artist and character identities stay protected and are merged locally. Original `.raw_tags.txt` is never AI-rewritten. The existing target artifact writes remain separate: `.tags.txt` for optimized tags and `.txt` for natural-language captions; a caption run may replace its own unreviewed `.txt` only after an accepted response.

Image upload must be explicitly approved per target scope; both modes show the provider and selected image count. Single-item requests do not imply single-request concurrency. This branch has code-level tests for the request shape; real provider integration and native desktop checks require a Rust toolchain.


## Raw Danbooru metadata is a prior, not a description

Both optimization targets require image upload approval. Text-only Tag optimization is retired. The paired metadata is sourced from `image.raw_tags.txt` (the preserved Danbooru source sidecar), **not** `image.txt` (which holds generated caption output). The source may include artist, character and copyright fields, so the API request uses only locally known, unprotected category-0 generic tags. All other categories remain local. The image is the primary evidence; metadata is a potentially inaccurate prior for refining pose, clothing, facial expression, composition, style and lighting. This applies to both Tag and natural-language prompts.

The model may suggest generic details that were absent from the source. Current conservative acceptance only persists suggestions that already exist in the **local verified category-0 vocabulary**, and rejects unknown or protected suggestions. This prevents a hallucinated identity from bypassing local name ownership, but it also limits novel general tags until the local dictionary is populated. Output remains subject to review and no raw-source metadata is changed. Known identity mentions in captions are rejected rather than merged; the local formatter injects canonical names after acceptance. Unknown proper-name detection remains imperfect and requires further validation.


## Automatic acceptance and repeat optimization

New successful image-based Tag and Caption jobs do **not** require a human text-review step. The validated result becomes the current `complete` artifact and immediately materializes to its internal sidecar (`image.tags.txt` or `image.txt`). An explicit later optimization with a new job ID is allowed to replace the current value, including an older reviewed version. Previous rows remain in SQLite artifact history; the original `image.raw_tags.txt` is untouched. An API failure cannot erase the most recently successful result.

This does not remove the **image upload authorization** step, which is a privacy/permission gate separate from text-result review.

Training export already writes one image and same-basename `media_<id>.txt` in the export, choosing the current Tag or Caption artifact by the selected export mode. The internal `.tags.txt` filename is intentionally not used as the training sidecar.

## Final-image training bundle (Agent v3, additive)

A full current-image view advertises `training_instances_v1`. After a final
`keep` with an explicit retained-elements inventory, `annotate` or
`work_annotate` may submit a complete optional `training` object. A leased
plan must request both `caption` and `regions`; a regular `caption` is
still needed to fulfill the existing TXT target. Example field:

```json
{
  "training": {
    "short_caption": "Two figures face each other.",
    "long_caption": "The figure at left wears a blue coat. The other figure stands at right in a white dress.",
    "instances": [
      {"instance_id":"left","character_tag":"hero","variant_tag":"hero_blue","bbox_1000_xyxy":[0,0,450,1000],"tags":["blue coat"],"caption":"The left figure wears a blue coat."},
      {"instance_id":"right","character_tag":"hero","variant_tag":"hero_white","bbox_1000_xyxy":[510,120,984,990],"tags":["white dress"],"caption":"The right figure wears a white dress."}
    ]
  }
}
```

The example assumes both variants occur in source metadata and have verified
direct relations to the named character, and both clothing tags are verified
general tags. Omit uncertain identity fields. The local validator cannot infer
who is where. It rejects unknown bindings, duplicate IDs or boxes, unknown or
noncanonical tags, known identity names in anonymous prose, empty bundles,
out-of-bounds or empty regions. Limits: 64 instances, 64 tags per instance,
2,048 bytes per short or instance caption, 8,192 per long caption, 128 KiB
serialized bundle. Coordinates are integer edges relative to the top-left of
the current image, 0–1000, with exclusive right/bottom. Use the existing
floor(edge × source dimension / 1000) mapping for source pixels, not preview
dimensions. `TrainingAnnotation::inline_bbox_caption()` derives inline box
text; the structured data remains authoritative.

Omit `training` to preserve a current bundle. If an imported bundle is stale,
the full view hides it and sets `training_requires_refresh`; an independent
successful save archives that stale bundle in the local audit log rather
than binding old boxes to new pixels. Replacement requires `overwrite` and an
unchanged lease revision, or `expected_annotation_revision` from a fresh
standalone full view. Updated descriptions and instance records are stored
together in `annotation_details.training`, keyed by the enclosing
`image_sha256`, and included in the existing export index. They do not alter
the raw sidecar or create additional TXT files. A passed local check does not
verify visual accuracy, confidence, caption completeness, identity placement,
or all cross-caption contradictions. Inspect the actual pixels.

### Removing a fully cropped-out source identity (additive V2)

When a first native crop excludes an entire named subject, retaining its
source name in a new training prefix would be misleading. In the **same**
`annotate` / `work_annotate` payload supply complete final `tags`, `caption`,
and `training` (including all remaining visible instances). A leased plan
must therefore authorize caption, tags and regions. Example training field
when the right half is kept and the left-hand guest was entirely removed:

```json
{
  "short_caption": "One figure wears blue.",
  "instances": [
    {"instance_id":"right","character_tag":"hero","variant_tag":"hero_blue","bbox_1000_xyxy":[50,25,980,900],"tags":["blue coat"],"caption":"A blue coat."}
  ],
  "cropped_out": {
    "parent_sha256":"<SHA-256 of the inspected pre-crop image>",
    "subjects":[{"source_tag":"guest","parent_bbox_1000_xyxy":[100,25,500,980]}]
  }
}
```

The SHA is also returned in the current full view's `current_edit` for a
first crop. Exclusion boxes are **parent** coordinates; visible instance
boxes still refer to the **final** image. Use the effective specific source
tag, never an alias, approximate match or presumed hidden identity. Submit
only a complete inventory. Partial intersections, ambiguous or protected
identities, nested crops, resized crops, stale hashes, inconsistent counts,
missing texts, rejected tags and manual/confirmed text block the projection.
Do not drop uncertain subjects: defer for review instead. A successful save
commits the bound text pair and annotation in one catalog transaction;
the original tags, hierarchy and image stay unchanged. Later unrelated text
changes block export until the projected texts and bindings are reconciled.
Geometry checks do not prove the model located or identified people correctly.

### Expression sheets (V2)

Add an `expression_sheet` array to the final-image training bundle. Give the
whole sheet a short and/or long caption. A cell refers to exactly one entry
in `instances`; that entry supplies its visible box, optional verified
character/variant, visual tags and factual regional caption. For example:

```json
{
  "short_caption":"Two depictions face forward with different expressions.",
  "instances":[
    {"instance_id":"a","bbox_1000_xyxy":[0,0,500,1000],"caption":"The face at left smiles."},
    {"instance_id":"b","bbox_1000_xyxy":[500,0,1000,1000],"caption":"The face at right frowns."}
  ],
  "expression_sheet":[
    {"instance_id":"a","expression":"smiling","action":"Facing forward."},
    {"instance_id":"b","expression":"frowning"}
  ]
}
```

Use 2–64 cells and cover **all** instances once. Expressions (256 bytes)
and optional actions (512 bytes) follow the same anonymous prose rules.
The save receipt and `annotations.jsonl` include `expression_layout`.
The server groups overlapping horizontal and vertical projections of the
**submitted** boxes. Only a full rectangular occupancy yields grid sizes
and row-major IDs. Irregular/overlapping layouts retain the submitted
boxes without invented grid positions. `same_character` compares bound base
identities, not appearance or count, and is null if any identity is unknown.
The export keeps the whole image; no automatic pixel detection, emotion
classification or single-cell slicing is implied. Check the actual picture
before using any inferred grid for further processing.

### Local, per-instance correction (V3)

On a final KEEP image with retained elements and a current training bundle,
open 图片审核 → 自然语言 → 编辑人物区域与服装. Select a box, move it or drag
its corners, or enter normalized integer edges. The right mouse button pans;
the wheel zooms. Keep names in the identity fields, not in prose. For a
repeated character use separate boxes and verified source variants. Swapping
bindings keeps the IDs and geometry in place. Expression sheets keep their
cell membership; edit the corresponding rows without deleting cells.

Save rechecks the pixels, sidecars, current assessment, active status,
revision, vocabulary, exclusions and full bundle. It does not rewrite TXT,
source names, short or long captions. Recheck global captions and counts
after changing membership. The local audit records the previous and new
instances. New and changed rows lock by default; unlock explicitly in this
panel. A new Agent revision can change other rows but must preserve locked
instances and their expression cells. Locks belong to the current image,
not to unseen pixels after a crop. This control is not a model invocation.

To request a focused, already-authorized external review, use
**复制所选框复核请求** on an unchanged, unlocked subject. This copies a
brief with the media ID, SHA, current revision and two MCP read arguments.
No image bytes or model calls are sent by the button. A standalone MCP
reviewer must recheck the full image first, inspect the tile in context,
and submit only one existing `instance_patch` (same fields as a complete
instance in `training.instances`) to `bdm_save_annotation`, plus media ID,
current expected SHA and annotation revision, overwrite=true, reason and
actual model. All coordinates are relative to the full current image. It
cannot add IDs, touch other people, replace TXT or authorize a projected
identity change. Leased work uses its original full-bundle contract.

A newly rendered full-image preview may include
`view_transform.grid_candidate`: up to 36 proposed boxes in row-major
order based on regularly spaced pale/transparent gutters and textured
interiors. This is neither an expression classification nor an instruction
to split. Check the original composition, cell boundaries, overlaps and
each visible instance independently. Tiles, small previews and older
cached views may omit it; absence is not a negative finding.
