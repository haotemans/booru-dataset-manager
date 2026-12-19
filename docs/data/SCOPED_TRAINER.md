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
