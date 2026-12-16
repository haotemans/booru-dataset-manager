# Offline dataset recipe planner v1

The planner consumes two versioned JSON files and writes a deterministic plan to
stdout. It installs no service, opens no SQLite catalog and changes no media.
Either file (not both) can be `-` for stdin.

```sh
bdm dataset-recipe --recipe foundation.json --manifest frozen.json > plan.json
```

## Recipe contract

```json
{
  "schema": "bdm-dataset-recipe-v1",
  "name": "Foundation",
  "version": 1,
  "seed": 42,
  "validation_basis_points": 200,
  "minimum_quality_score": 80,
  "caption_basis_points": {
    "tags_only": 2000,
    "short_caption": 1500,
    "long_caption": 2000,
    "tags_and_caption": 2000,
    "bbox_caption": 1000,
    "tags_caption_bbox": 1500
  }
}
```

Keep recipe versions as separate files. Increment the version on edits.
Basis points are integers; caption weights must sum to 10000 (omitted modes
have weight zero). Minimum quality is optional; if set, a missing score is
ineligible, and equality passes. Valid scores range from 0 to 100.

## Frozen manifest contract

Create this manifest separately for the exact training image and annotation
bytes you intend to use. Digests are lowercase 64-digit hexadecimal SHA-256
strings. Hash each component **after** serialization; a mixed assignment
identifies its constituent blobs, not a newly serialized combined text.

```json
{
  "schema": "bdm-frozen-manifest-v1",
  "manifest_id": "foundation-0001",
  "assets": [
    {
      "asset_id": 1,
      "image_sha256": "1111111111111111111111111111111111111111111111111111111111111111",
      "approved": true,
      "quality_score": 89,
      "annotation": {
        "valid": true,
        "for_image_sha256": "1111111111111111111111111111111111111111111111111111111111111111",
        "hashes": {
          "tags": "2222222222222222222222222222222222222222222222222222222222222222",
          "short_caption": "3333333333333333333333333333333333333333333333333333333333333333"
        }
      }
    }
  ],
  "links": []
}
```

Provide positive unique integer IDs for assets. Also include non-selected assets
required as link bridges, and explicit `links` (pairs of known IDs) for any known
duplicate, variation, edit pair or derivation. Exact equal image digests are
grouped automatically. The planner does not discover other relationships.
Schema, IDs, digests and size bounds are checked. The CLI caps the recipe at
64 KiB and the manifest at 640 MiB, with at most 1,000,000 assets and 4,000,000
links; those limits do not imply real-world throughput acceptance.

## Output and guarantees

The plan records recipe and manifest byte digests, the full recipe, planner and
partition algorithm versions, train/validation counts, and sorted assignment
and exclusion lists. Every assignment carries the asset/cohort ID, partition,
exact image digest, selected caption mode and exact needed component digests.
A row requires explicit approval, a valid annotation bound to the exact input
image digest, and a nonzero-weight mode whose components are present.
For mixed modes, use long caption if present, otherwise short. Weights are
renormalized over available modes per asset; zero-weight alternatives are
never chosen. Large cohorts can make the observed validation share differ from
the configured target. For the same IDs, inputs, seed and algorithms, assignment
is deterministic regardless of asset or link order; changing file order or
whitespace still changes that file's byte digest. Do not merge assignments
across manifests: a new link or a lower cohort member ID can change historic
partition assignments. Equal image digests keep rows in the same partition;
the planner does not remove duplicate rows.

Approval, quality, annotation correctness, and blob availability are assertions
by the producer of the input manifest. The planner does not read image/annotation
blobs, validate their semantics, enforce that a recipe version is unique, freeze
the catalog, protect blobs against removal, or regenerate missing bytes. It
does not yet launch the exporter or verify full dataset replay. The existing
GUI/CLI exports are unchanged; connect a content-retaining snapshot/export
workflow separately. Save both input files together with the plan and verify
blob digests at any future point of use.
