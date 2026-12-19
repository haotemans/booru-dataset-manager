# 数据集专用训练文字：从图库到 CPU 小批量

**编辑**：图库 → 虚拟训练集 → 选一个成员 → 编辑本集成员 Caption。
「继承」「留空」「本集独立文字」含义不同。独立文字不改图片、原始提示词、全局 TXT、OCR、BBox，或同图在其他集合里的 Caption。换库、版本变化或保存未回执时不得丢弃草稿。请按 [数据集版本冻结](DATASET_RECIPE_V1.md) 在已有空目录预检、确认；选单个 short_caption 模式即可用独立描述。空白不能复活为训练样本。冻结的平铺 TXT 仍是全局 Tag 的证据，本训练器不把它当训练文字。

**验证、读取**：从受信任的导出获取最终 manifest.json SHA-256；仅凭同一不受信数据附带的 SHA 不能证明来源可信。

    bdm trainer-records --frozen-export ABS_DIR --manifest-sha256 SHA256 --partition train --resolution 768

命令不打开图库、写文件或下载模型。成功才在 stdout 输出 JSON。它核对根/计划/分片/快照/索引摘要及样本与坐标所指向的实际图像，按固定 ID 顺序出具文字、原字 OCR、主体/视觉区域、分桶几何；拒绝混乱分区及未经验证的变换。分辨率可选 768、1024、1536、2048，不能分桶的记录为 null，不偷偷升采样。100,000 条、64 MiB 结果上限是保护门限，不是吞吐承诺。

**语言**：独立 JSON 补充文件绑定一个已冻结数据集、修订、manifest、具体图像和原文字节。用 UTF-8，不去空格或标准化字符。对本次训练分区的每个 ID 明确声明原文语言（zh 或 en）；可另提供人工确认的另一语种译文。每个数据集各有独立文件，不读其他集合，不自动翻译。示例（摘要请替换为实际 SHA-256）：

    {"schema":"bdm-language-supplement-v1","manifest_sha256":"…","dataset":{"id":7,"expected_revision":4},"members":[{"id":51,"image_sha256":"…","caption_sha256":"…","source_language":"zh","translation":"A cat sits on the sill."}]}

**训练（可选）**：脚本是单独的、离线 CPU 验证训练器；依赖不会由应用自动安装。使用 Pin 版本 PyTorch 2.8.0 CPU、Diffusers 0.35.2、NumPy、Pillow。无需预训练权重、GPU、令牌或第三方请求。从仓库及自己的受信任环境运行：

    python scripts/bdm_train_cpu.py --bdm ABS_BDM --package ABS_DIR --manifest-sha256 SHA256 --languages LANG.json --seed 42 --zh-bps 5000 --fallback error --batch-size 2 --steps 1

--zh-bps 是逐样本确定性抽签概率（0~10000），不是强制每个小批恰好 50:50。缺失译文默认失败；显式 --fallback source 只能退回同一成员已冻结的原文。--steps 是单遍最多批次数；只训练 train，不混入 validation。PyTorch DataLoader 逐项复核 SHA、解码 RGB，按 BDM 输出尺寸和偏移裁切，再等比例近似投影到约 32 px 的小模型网格。裁掉 OCR/BBox、EXIF 非正方向或动图均拒绝，避免错误绑定。CPU 使用真实 Diffusers 条件 U-Net 和 DDPM 加噪目标、可训练的 UTF-8 字节嵌入，区域文字按投影后的掩码输入空间条件，再经 AdamW 反传更新。没有运行 Anima、预训练微调、LoRA 或 GPU；不把实验损失当生成质量。

stdout 输出训练日志（loss、模型参数前后摘要、语言、区域文字摘要/投影、分桶、CPU 和依赖版本），不写模型文件。需留存只重定向至自己的全新日志，不覆盖图库文件。相同依赖、CPU、输入、种子与参数可重复核对；不承诺跨平台数值完全相同。

## 旧 PR 与验证边界

- [#141](https://github.com/haotemans/booru-dataset-manager/pull/141) 优化已有相同标注索引的重复导出，不是训练器，本次没有合入或依赖该优化。
- [#147](https://github.com/haotemans/booru-dataset-manager/pull/147) 的成员编辑器在现行的折叠导航上重新接线，测试按真实导航控件标识操作，不假设第六个 Tab 恒为 Agent。旧 [Windows job 154944424927](https://github.com/haotemans/booru-dataset-manager/actions/runs/50238277703/job/154944424927) 可见：两个同版本写者有一位成功，但另一位返回 tool_failed 而非 dataset_conflict。那次没有 error_kind 或耗时，不能推断当时是否锁超时。保留严格断言，补上错误类型和耗时诊断，另用真实 SQLite 排他锁确认 busy 不伪装成修订冲突。Linux 通过不能取代 Windows 复验。
- [#151](https://github.com/haotemans/booru-dataset-manager/pull/151) 的 Linux 文件发布及 sd-scripts AST 抽取试验不作为本轮训练证据。trainer-records 复用冻结数据校验而不发布外部文件；Python 直接读取该命令的 JSON。测试要求真实 Diffusers 训练步骤、训练后参数摘要变化；不下载任何第三方样本或模型权重。

## 不手填语言 JSON：配对两个明确冻结的集合

同一图库的相同成员建两个临时训练集，在各自的 **本集成员 Caption** 写入经过用户确认的中文、英文描述。分别用相同配方冻结到不同目录：相同 seed、分区比例和全选短 Caption（`short_caption: 10000`），两边均须为本集独立 Caption；不得把继承文字、Tag、OCR 或自动翻译冒充另一语言。必须用支持 `dataset_caption` 标记的新版本重新冻结，旧包仍可用原先的 `--languages` 模式。只配对同一图库的两个数据集；两份包均是用户明确指定的信任输入，程序无法仅凭本地整数 ID 证明同库。

    python scripts/bdm_train_cpu.py --bdm ABS_BDM --package ABS_ZH --manifest-sha256 ZH_SHA --source-language zh --counterpart-package ABS_EN --counterpart-manifest-sha256 EN_SHA --seed 42 --zh-bps 5000 --epochs 2 --steps 4 --workers 2

这里两份实际 Caption 都来自受校验的 BDM 冻结包，读取图像只走主包。两边 train 成员必须完全一致；逐条校验 ID、图像 SHA、尺寸、cohort、区域和分桶。OCR 原文照旧保留，只对全局 Caption 抽语言，机器不猜测语言；同一个数据集里面独立编辑两种语言仍待后续 UI/存储支持。当前双冻会多占一个导出目录，不隐藏磁盘成本；完成后人工审查再清理，不自动删除任何导出。

每个 epoch 根据 seed、epoch、成员 ID 与图 SHA 重新抽签、在同形状桶内排序，然后确定性排列批次。多进程只解码各自票据，0/1/2 个 worker 不改变采样。末尾记录 `next_cursor` 和 `sampler_plan_sha256`；要从该位置继续采样，带同样配置和 `--epoch E --batch-offset B --resume-plan-sha256 SHA`。输入或配方不同拒绝继续。**只恢复样本游标**，CPU 参考训练器仍重新初始化权重和优化器，不是参数/优化器断点续训。

## 对接真实 sd-scripts Anima

使用同一双冻命令，把 `--epochs 2` 改成默认的一轮、附 `--format anima-sd-scripts --epoch 0`；将 stdout 保存为一个**新建**的 `captions.json`（不要覆盖既有包里的文件）。有 OCR/BBox 时默认拒绝，只有主动增加 `--allow-global-only` 才输出全局文字；区域依然保留在冻结包，未送进原生 Anima。适配器为每张图复验、解码，输出绝对路径→caption/image_size 的 JSON 映射。为避免上游默认只读第一行，拒绝多行、意外前后空白或候选分隔符。stderr 输出两个包、配方、语言策略、epoch 与 stdout 元数据的 SHA-256 收据。移动文件后须重新生成元数据。

在 [sd-scripts 固定 Anima 指南及训练接口](https://github.com/kohya-ss/sd-scripts/blob/88ff6b5391e89822d0463df8769591273d0d28b1/docs/anima_train_network.md) 中使用 `--dataset_config ABS_TOML`：

```toml
[[datasets]]
resolution = [1024, 1024]
batch_size = 1
enable_bucket = true
bucket_no_upscale = true
bucket_reso_steps = 32
  [[datasets.subsets]]
  metadata_file = '/absolute/new/captions.json'
  num_repeats = 1
  shuffle_caption = false
  enable_multiline_caption = false
  enable_wildcard = false
```

在具有固定上游依赖的独立环境中，`python scripts/check_pinned_anima_metadata.py ABS_SD_SCRIPTS/library/finetuning_dataset.py ABS_CAPTIONS_JSON` 核查真实 Blueprints、FineTuningDataset、字面 Caption、解码及桶裁切。不是 tokenizer 前向或实际 Anima 训练。每次导出固定一个 epoch 的语言；原生 Anima 自己负责批次顺序和分桶，不声称使用 BDM CPU 的裁切/恢复语义。更换 epoch 的 JSON 后不得复用上轮文本编码缓存；首次验证不要启用文本/latent 磁盘缓存。要在实际 GPU 上训练，仍须用户自备经授权的 Anima、文本编码、VAE 权重和完整运行环境，本流程不获取这些权重。
