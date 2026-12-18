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
does not launch an exporter or verify dataset replay on its own. Save both
input files together with the plan and verify blob digests at any future point
of use.

## Desktop: export and freeze a selection

The separate **图库 → 配方导出** workflow builds the planner input directly
from the live catalog. Select local, kept images (including across pages), or **全部已保留** for the whole library,
choose an existing empty absolute destination outside the library, and use
**预检配方**. Edit the name/version, seed, validation share, aesthetic floor
and six caption weights. The optional aesthetic floor uses the current
image’s final premium curation aesthetic score (0–100), falling back to an
image-bound validated annotation aesthetic rating ×10, rounded down. Zero
disables the filter. Unknown scores are not zeroes: exclude (default), count
for later analysis, waive for human-reviewed Tag text, or ignore the missing
metric. A known low score still fails in every mode.
Tag TXT must be current, complete, on disk and either human-reviewed or pinned
to the current image and text. A missing/stale image, pending deletion or
unresolved review blocks the selection. Specialty caption modes use validated
training fields, not arbitrary unbound prose.

The default is all train. Connected components are calculated over the whole
catalog *before* filtering and batching, linking matching working/source/parent
digests, duplicate candidates, audited edit pairs and supplied links. This includes paths through
unselected, rejected and otherwise excluded bridge images. Enter other known relations
(editing, variations, derivations) under **补充同组 ID**, for example
`10,11,12;20,21`. Unknown relationships cannot be inferred. Review the
resulting counts, IDs, modes, exclusions and disk estimate. **确认导出并冻结**
confirms the reviewed selection. Preview, copying, pinning and verification
run off the render thread. Changing the selection invalidates the preview.

For up to 256 explicitly selected images without a floor or **分批续传**,
the original single-package workflow is preserved:

- `images/` is a normal flat export with native-size images, Tag sidecars,
  provenance receipts and `annotations.jsonl`. Training directly on all TXT
  files ignores split and sampling choices.
- `snapshot/` is an independently verified [offline snapshot](OFFLINE_SNAPSHOT_V1.md).
  The final `snapshot/recipe-<sha256>.json` receipt contains the recipe,
  algorithms, snapshot ID, exclusions, per-image split and actual sampled
  `text`. Resolve each sample's `image` relative to the **images** directory.
  Keep the recipe receipt with the snapshot; verify its filename digest
  separately. The offline snapshot ID covers the flat export, not the recipe.
- Missing recipe receipt means the package was **not** confirmed. A flat
  export workflow may have succeeded even if later pinning or verification
  failed. Keep interrupted output for inspection, retry in a fresh destination,
  and never use a partial package for training. This bounded path does not
  incrementally update or resume a previously frozen package.

### Whole-catalog and resumable packages

Select **分批续传** or use a larger selection, a nonzero floor, or **全部已保留**.
The last option ignores the current screen and selection; only kept images are
candidates. Missing, incomplete or unreviewed/unbound tags and unresolved
reviews are counted separately. Inconsistent bytes or stale annotations
abort export rather than silently changing the population. The preflight
reads the actual gallery and validates source files. It can take substantial
time on large disks. Pixel copies, metadata and annotation validation are
bounded by the part size (1–256, default 128); the compact global graph is
linear in catalog size. Allow for the flat images **and** the independently
pinned snapshot contents plus text, indices, and temporary space.

Confirm with **确认分批导出并冻结**. A planned package contains `plan.json`,
an exclusive writer lock, and a series of `part-000000/`, `part-000001/` …
directories; completely excluded parts have no directory. Each committed
part contains `part.json`, `images/`, and `snapshot/` as above. Treat only
the root **manifest.json** as a completion marker. Follow its `parts` array,
using `ordinal` to find each directory and `receipt_sha256` to find each
recipe receipt. Use the sample's frozen assignment and text, never a new
per-directory split. Do not discover training files by wildcard; use the
receipt's exact list. A completed root cannot be overwritten or resumed.

**本批结束后暂停** stops at a part boundary. After a pause or crash, reselect
the same scope and original recipe, including links, seed, batch size, score
policy, and output path. Re-run preflight and **确认续传并冻结**. Committed
parts are verified before reuse; changed sources, evidence, cohort assignments
or outputs block completion. A concurrent catalog commit during final
verification may require a fresh confirmation of the same unchanged plan.
After a crash, an unpublished `.bdm-part-*`
directory may remain. It is never included or deleted automatically. Inspect
unexpected files rather than treating them as export data. To abandon an
interrupted export, retain it for inspection and use a new empty directory.

### 预检训练桶分布（只读）

在 CLI 的 `gallery_recipe` 或 MCP 的 `bdm_gallery_recipe` 调用中使用
`action: "inspect"`，并在请求顶层添加 `"include_training_buckets": true`。
`bdm schema gallery_recipe` 可查看请求 Schema。该字段默认为 `false`，默认预检
响应不变，导出会忽略该字段。可选的响应 `training_bucket_projection` 对
768、1024、1536、2048
四个**备选**训练分辨率分别统计。它使用通过预检的工作图在图库登记的当前尺寸
（已编辑时取编辑尺寸），套用现有 no-upscale、32 像素对齐的训练器算法，
不解码、裁剪、缩放、复制图片，也不重新选择构图。

- `bins` 按实际计算的 `width`、`height` 排序，每桶的 `train`、`validation` 沿用全库关系图冻结的划分。
- `unbucketed` 是该档位下因尺寸、最低短边、最低像素数或二次分桶复核等约束不能投桶的已入选图片数。它不是导出失败数，不会过滤原尺寸导出。
- `trainer_trimmed` 是几何计算中训练器还需要裁去边缘像素的图片数；它是已入桶图片的子集，不代表允许执行裁剪。
- 每档的桶内总数加 `unbucketed` 等于 `planned`。不要将四档相加，也不要将预测当作实际训练批次利用率或性能。结果不改变 V1 冻结摘要、分片、重启回执或文件布局。

### 按已保存数据集修订冻结训练文本

在 CLI `gallery_recipe` 或 MCP `bdm_gallery_recipe` 中，先读取 `dataset get` 返回的数据集 ID 和修订号，再用以下范围代替 `all_kept` 或 `media_ids`：

```json
{"dataset":{"id":12,"expected_revision":4}}
```

其余请求仍声明 `action`、独立输出目录、训练配方等；先 `inspect`，确认后才传回同一设置与 `expected_selection_sha256` 执行 `export`。范围三选一。只处理这个数据集的已保留成员；发现待处理/失效成员或活动租约时停止，不挪用其他数据集的文字。数据集或成员文字变化、与源不再一致的文字覆盖、预检后的媒体变化均须重新检查，不覆盖已经冻结的目录。先写入分片、最终 `manifest.json` 成功才算交付。

`Custom` Tag 用于采样 Tag；`Custom` Caption 作为一条手工描述使用 `short_caption` 槽，不悄悄混入全局长文。`Blank` 总是显式排除该成员字段。只有 `Inherit` 才使用现有全局已验证字段。全局保留审批、Tag 证明、区域校验和分组不放宽。没有合格文本的权重模式不可参与采样。

训练器通过各分片配方回执的 `samples[].text` 获取实际冻结采样文字；现有 `images/*.txt` 仍是全局 Tag 与离线快照的来源证据，不代表数据集文字。回执提供数据集版本及每个样本的文字修订。这个选项不修改图库原件、全局 Caption/Tag 或侧车文件，不为每种文字复制图库原件，也不是自动中英文识别或双语采样。不同训练包依然是用户明确请求生成的独立输出副本。

带 `dataset` 的 CLI 通过只读核验现有图库身份，不启动其他文件恢复；现有 MCP 会话也在执行这项操作时禁用隐式恢复。这个保证不改变独立启动已有写权限 MCP 宿主或不带 `dataset` 的旧命令的初始化行为。待恢复的图片操作应先在原流程显式处理。

### 为 Anima 导出 sd-scripts 元数据（可选，离线）

已完成的**数据集修订冻结包**可以转换成 Anima LoRA 的本地
[sd-scripts metadata](https://github.com/kohya-ss/sd-scripts/blob/88ff6b5391e89822d0463df8769591273d0d28b1/docs/dataset_metadata.md)。
转换不训练、不启动模型、不联网，不创建图片副本，也不改原图库或现有平铺 Tag TXT。

```text
bdm anima-metadata --frozen-export ABS_PACKAGE_DIR --manifest-sha256 VERIFIED_SHA256 --partition train --output ABS_EMPTY_OUTPUT_DIR/train.json
```

`VERIFIED_SHA256` 是从可信交付记录取得的已完成包 `manifest.json` 的 SHA-256，
不是选区令牌、快照 SHA 或随意重算未知文件后的值。转换检查所有分片及快照，
验证实际训练图片、侧车、索引、身份、分组和选定划分。每个媒体只输出一个
`caption` 字符串与经文件验证的 `image_size`；不另加 `tags`，不会套写训练 TXT。
被冻结配方排除的留空或缺失标注不会回来，也不会回落到全局 Tag。
校验发现缺失或歧义就拒绝发布。Linux 在已核验的目录句柄下排他创建最终文件，不靠重命名或删除暂存路径。只有序列化计划的字节、实际文件身份和读回的 SHA 一致后，命令才报告成功。写入阶段中断可能留下本次新建的不完整 JSON；未收到成功回执时不要用于训练，也不会自动删除可能已被替换的路径。输出只能是已存在的独立空目录中新建的一个
`.json` 文件；不要选择任意命名的受管图库目录（离线转换器不读取其他图库来猜测归属）。
补做 `--partition validation` 应使用另一个独立空目录，且只在实际存在验证样本时执行；
不要把验证元数据登记为训练子集。

在 sd-scripts 的 fine-tuning subset 中，`metadata_file` 指向生成的 JSON，
`image_dir` 必须指向成功回执的**完整冻结包根目录**（不是 JSON 所在目录，也不是某个
`images/` 分片）。键为带扩展名的精确相对路径，按运行系统使用原生分隔符（例如 Linux 上的 `part-000000/images/media_ID.png`）。跨操作系统时重新运行转换，不直接沿用旧路径键。本版本仅开放已验证的 Linux 路径。Windows 扩展长度路径和官方 loader 的实机验收仍为 BLOCKED，Windows 及其他非 Linux 平台会明确拒绝且不写文件。
使用 JSON 前保持冻结包不变，不移动、不替换、不追加图像；上游 loader 在文件消失时可能
按名称回退查找，这不是 BDM 容许的输入恢复方式。只需要固定一条文字时，不启用上游
多候选、通配或其他改写 Caption 的配置。

核对路径以 [Anima 指南](https://github.com/kohya-ss/sd-scripts/blob/88ff6b5391e89822d0463df8769591273d0d28b1/docs/anima_train_network.md)、
[pinned FineTuningDataset loader](https://github.com/kohya-ss/sd-scripts/blob/88ff6b5391e89822d0463df8769591273d0d28b1/library/finetuning_dataset.py) 为准。
可对已生成的 JSON 离线运行
`python3 scripts/verify_anima_loader_contract.py PINNED_FINETUNING_DATASET.py --metadata FILE --image-dir PACKAGE_DIR`。
验证器只执行固定上游版本的 JSON、路径及 Caption 解析语句，无模型依赖；不代表完整训练、
分桶产能、每步语言采样、Windows 实机或训练质量验收。当前转换限制为全包最多十万成员，
单份文档和保守估算的元数据输出各为 64 MiB；大包转换会读盘复核全部既有输入，未做性能承诺。
