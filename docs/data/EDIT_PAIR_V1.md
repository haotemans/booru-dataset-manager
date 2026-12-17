# 关联图片 → 单条与批量编辑训练数据

`bdm edit_pair` 与 stdio MCP 的 `bdm_edit_pair` 调用同一处理器。仅导出明确指定、有权处理且通过独立语义审核的有向对。不会枚举同组组合，不更改原图、当前裁剪、审核、去重和标注；反向操作须倒换 ID、SHA、重新看图并独立写指令。此工具不代替外部视觉判断。

## 自动发现候选组（只读）

`bdm edit_pair ... --input discover.json` 或 `bdm_edit_pair` 接收 `{"action":"discover","source":"indexed","limit":4}`。默认按已建的相似候选复合主键遍历，接受 pending / rejected（驳回的是重复假设）。未建相似索引时可改用 `source:"neighbors"` 检查相邻导入记录，不要求 ID 连续。两种操作都使用键集分页，每次最多消费 128 行，限制实际像素探测次数 1–8。把非空 `next_after` 原样放入同一 source 的下一次请求的 `after`；空组也要看游标。到 null 后本轮结束。并发新增的旧键要在下一轮从头发现。

限定不同 SHA、相同当前尺寸及可用审核状态，要求 pHash 距离 ≤8、有版本的余弦相似度 ≥0.95，或共同画师加共同角色/相近同站作品编号之一，再按下文的两图像素、几何、租约及文件版本条件核验。两图需通过独立局部变化和背景稳定性检查。只有提示信息，不自动执行去重、推理或导出。每页按已验证的边构造无环连通组，`representative_id` 仅是稳定的本页最小 ID；**不能拿本页分组做全局训练划分**。对 `groups[].proposals[].inspect` 逐对取图独立复核，`skipped` 中的失败需解决原因后重查。未建关联且不相邻、图像有明显位移、跨页连续关系等情况不会自动汇成完整作品组。

## 可选：从一组已知关联图中抽取待查看的候选

通过同一命令提交 `{"action":"sample","media_ids":[12,19,25,31],"limit":2}`。首图为代表，其余按变化顺序排列。对 2–256 个不重复 ID，仅检查代表图与每张后续图、相邻图片间已有的相似候选索引（最多 2N−3 次点查）。优先考虑已驳回重复假设的关系及较近的感知哈希；每个目标最多出现一次，总量 1–16 条。这些仅是待核查线索，不代表两图相同、存在语义差分或可以导出。未扫描出对应关系时可直接指定有依据的一对。逐条使用 `proposals[].inspect` 获取真实图像并完成后续审核，不要自动导出。

## 1. 先查看两图和像素差

使用 `list` 取得两张已审核图片的当前 ID 与 SHA。常规模式要求独立保留；结构化 `special_use` 只允许明确获准的编辑用途，不能用于绕过拒绝、回收站、人工改判、标注争议或活动租约。在以下示例中，`--catalog`、`--project-root`、`--library-root` 为原 CLI 的绝对路径参数，省写为 `...`。

```sh
bdm schema edit_pair
bdm edit_pair ... --input inspect.json --output /data/review/comparison.png
```

```json
{
  "action": "inspect",
  "pair": {
    "media_ids": [12, 19],
    "expected_sha256": ["<source SHA256>", "<target SHA256>"],
    "ratio": "1:1"
  }
}
```

`--output` 是一个**不存在**的 PNG。预览和正式包的父目录须预先创建，不能为链接、图库自身、其上级或下级。MCP 直接返回这张图：左为来源，中为目标，右为两张预览的 RGB 绝对差。每格长边至多 1,024，仅用于检查。核对两图主体是否对齐、哪些细节有意改变、其余部分是否稳定。必要时用 `view` 单独查看全图和详情。若缩略图不清楚、配准不准或指令不可靠，停止，不要确认。

`ratio` 可为领域层已有 17 种比例之一或默认 `original`；两图共享同一个训练桶的原生裁剪参数，默认居中。可增加 `pair.origin: [x,y]` 以**当前图原生像素**调整两个相同尺寸的裁剪框，禁止越界和丢失受支持的变化像素。查看 `plan.geometry.native_crop`（x, y, 宽, 高）与 `plan.difference.bbox`（共同裁后图上的候选区域）。预览不会应用到图库。

## 2. 提交经过实际审核的方向和语义

仅在用户要求导出时使用 `bdm edit_pair ... --allow-writes --input export.json`；MCP 的写开关相同。示例中的标签和位置仅为占位，替换为本图真实观察。描述不得编造不可见内容，模型未知时写 `unknown`；该字段仅由宿主声明，不是模型调用证明。

```json
{
  "action": "export",
  "pair": {"media_ids":[12,19], "expected_sha256":["<source SHA256>","<target SHA256>"], "ratio":"1:1"},
  "store": "/data/edit-exports",
  "expected_plan_sha256": "<plan_sha256 from inspect>",
  "expected_preview_sha256": "<preview_sha256 from inspect>",
  "review": {
    "reviewer": "local-review-1",
    "model": "unknown",
    "inspected_and_aligned": true,
    "edit_types": ["outfit_change"],
    "instruction_short": "Replace the blue coat with a white jacket.",
    "instruction_long": "Replace only the blue coat with a white jacket, keeping the pose, hair and background unchanged.",
    "changed_regions": [{"bbox":[300,420,720,820],"description":"The blue coat becomes a white jacket."}],
    "preserve": ["pose","hair","background"]
  }
}
```

`changed_regions` 为共同裁剪结果上归一化到 0–1000 的半开 xyxy，起点向下、终点向上取整。允许 1–16 个互异区域，每个应有变化支持，并共同覆盖所有受支持变化。可声明 1–8 个变化类型（20 种候选，见 schema）。构图与语义是否正确仍须人工或视觉宿主核对。

导出写入 `store/edit-<摘要>/source.png`、`target.png` 和 `edit_pairs.jsonl`，输入重读且比对版本，原生裁后像素无放大。检查回执 `manifest_sha256` 与清单中两个输出 SHA；清单还记录来源图哈希、批注和审核摘要、几何、变化指标、区域及宿主声明。先预留磁盘、同步暂存文件，再用不可覆盖的目录提升；同名包不会改写。若异常中断，仅采用清单和两图校验全部通过的正式包，不要把 `.bdm-pair-*` 暂存目录当成数据。明确的版本冲突请重新检查，不能复用旧审核。分割训练/验证集时把源、目标和其他关联图作为同一组。

## 批量发布与恢复

同一命令/工具，需启用写入。把上面各条通过审核的 `export` 输入去掉 `action` 和 `store` 放入 `items`，外层为 `{"action":"export_batch","store":"/data/edit-exports","items":[…]}`。每次 1–8 个不同方向，逐对串行处理。重复有向 ID、缺少明确审核等结构错误会拒绝整批。运行期逐项复查图片、审核、预览及计划；部分失败退出 2（MCP isError），读取 `completed`、`failed` 和原始 `index`，已成功项不会回滚。`completed[].instruction_grounded` 是把审核过的区域 `<box>…</box>` 和长指令组合而成，只在批量回执里返回，不改变原有 `edit_pairs.jsonl` 格式，不新增未经核实的描述。

原请求重放会重新计算证据，按当前原图再编码，逐个校验已存在的两图和清单，匹配才记为 `reused` 并审计；`published` 只计新增包。需要重新编码所需的临时空间。损坏、缺件、附加文件、链接及证据冲突均不覆盖；改动来源或审核后先重新查看，不可将旧指令自动套用到新版本。普通单条 `export` 仍拒绝重名。训练集划分要全局关联所有来源和已导出的有向对。

### 本地送审收件箱（可选，无网络及模型调用）

使用可信 `bdm`，另建一个空的私有送审目录和一个独立的导出父目录；全部路径均为绝对路径。下例中两步之间**必须实际看图并独立复核语义**。

```sh
python scripts/bdm_edit_review.py prepare --bdm /opt/bdm --catalog /data/catalog.sqlite3 --project-root /data --library-root /data/library --queue /data/review-01 --source indexed --limit 4
# 人工或获准宿主完成 /data/review-01/review.json 中的审核，再执行：
python scripts/bdm_edit_review.py publish --bdm /opt/bdm --catalog /data/catalog.sqlite3 --project-root /data --library-root /data/library --queue /data/review-01 --store /data/edit-exports --allow-writes
```

`prepare` 只读图库，自动发现一页并逐对保存三联 PNG 和 `review.json`。按每行 `preview` 文件实际查看；不适合或无法确认的设 `decision:"skip"`。通过的设 `decision:"approved"`，并按单条示例填写 `review`，不要更改其余证据。存在 pending 项会拒绝发布。预览损坏请在新的空目录重做；发布中断可复用原送审目录。下一页在新目录加 `--after A B`，A、B 来自 `next_after`。反向需用相同页起点、新目录和 `--reverse` 重新出图。脚本不发送素材、不会自行批准任何候选；外部调用需要另行授权。

## 边界与复验

- 仅原始几何一致、静态、无旋转、无 ICC、无透明像素、8 位 RGB/RGBA/灰度的 PNG/JPEG/WebP；每边 ≤8,192，每图 ≤12 Mi 像素且压缩数据 ≤32 MiB。尺寸过小不放大。不会自动变形配准。
- 稀疏检查水平/垂直 ±2 px 偏移；每个 8×8 块内至少 8 个最大通道变化 ≥40 的像素才作为信号。需 ≥64 个支持像素，≤裁后面积的 45%；稀疏孤点、全局弱差异等受额外阈值控制。仅为保守提案，不保证识别所有压缩噪声、错位或语义。差图不是精确 Mask，清单中的 `mask` 始终为空。大范围重绘和全局颜色变化可能被拒绝。
- `cargo test --locked -p bdm-infrastructure --lib agent::edit_pair::`；构建 CLI 后 `BDM_TEST_BIN=target/debug/bdm python3 -m unittest discover -s tests -p 'test_edit_pair_runtime.py' -v`。用隔离图库与合成图测业务接入、联动和实际导出，不表示真实服装/表情/草稿识别已通过。
