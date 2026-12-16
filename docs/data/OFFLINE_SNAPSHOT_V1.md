# Offline flat-export snapshot v1

Run only on a completed, approved flat export and a dedicated, disjoint local
snapshot store. Use existing absolute directories. Do not run a producer or
allow another program to modify either directory while pinning/verifying.
Neither command uses the catalog or changes source/export files.

```text
bdm snapshot-create --approved-export ABS_EXPORT_DIRECTORY --store ABS_SNAPSHOT_STORE
bdm snapshot-verify --store ABS_SNAPSHOT_STORE --snapshot SNAPSHOT_SHA256
```

`snapshot-create` checks the finalized index receipt and the exact
`annotations.jsonl` bytes. For each unique media ID it requires a current flat
receipt with `review: keep`, matching image/TXT digests, and actual TXT matching
the exporter-requested digest. The producer's structured annotation digest in
the index must match what the export receipt recorded. Export again with this
version into a new directory when the index lacks that digest field; old
indexes without it cannot be pinned. Unknown text, changed files, pending or missing
index receipts, multi-resolution output, an empty index and invalid references
fail closed. Caller approval is explicit: the command does not infer approval beyond
the supplied export evidence or run a semantic/visual check. A finalized index
receipt is not a signature, job-completion certificate, or current catalog
approval. If the applicable approval is uncertain, do not pin that export.
The exporter can preserve an older TXT when reusing a destination. If that
text does not match the current approved export request, export to a new
directory before pinning; the snapshot command will not overwrite the old TXT.

## Storage and verification

Each unique object is copied independently of the source (no source links).
The store reuses an existing object only after hashing it and rechecking the
source bytes. Layout:

```text
blobs/AA/BBBB...              SHA-256 split into 2 + 62 lowercase hex digits
snapshots/SNAPSHOT_SHA.jsonl  deterministic, immutable manifest
```

The snapshot's SHA-256 covers the manifest. Its first line identifies the
schema and hashes of the exact annotation JSONL and finalized index receipt.
Following lines pin one flat pair's image, TXT and media receipt with the BDM
media ID and original image filename. TXT names are `media_<id>.txt`; media
receipts are `.bdm-manifests/media_<id>.json`. The two index files retain their
original names/locations. Same contents yield the same ID, not a duplicate
snapshot or a fresh copy of each original.

The verifier opens no source directory. It rehashes the manifest and each
referenced object, and validates the manifest and reviewed per-item receipts
against the pinned index. Missing, unexpected or changed content fails. Use it
after making an independent backup of the store. It can still verify after the
training export is changed or removed.

Writes stage within the store, use the existing per-volume disk reservation,
and publish without replacement. The snapshot manifest is published only after
all referenced blobs are pinned. A failed or
interrupted attempt can leave unreferenced verified blobs available for reuse;
there is no automatic garbage collection or deletion. Snapshots are immutable
through BDM operations, not a WORM filesystem or a signed trust record. An
administrator can tamper with or delete the store, and loss of the store loses
the snapshot. Full Windows and power-loss durability are separate acceptance
gates.

Only images, TXT, index and receipts are pinned. The snapshot does not retain
unindexed files, trainer config, bulk export reports, external dependencies,
or synthesize BBox/long-caption sidecar blobs. Its image and TXT hashes can be
used to assemble input to the [offline planner](DATASET_RECIPE_V1.md); it does
not run that planner, copy a plan into the store, generate a complete recipe
manifest, or implement materialized restoration. It does not infer remote,
gallery-wide, scheduled or selective synchronization capability. The
implementation caps each metadata line/document at 4 MiB, each streamed object
at 8 GiB, and each snapshot at 1,000,000 flat media entries.
