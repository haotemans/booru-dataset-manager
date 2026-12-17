# V2：离线视觉验收与守护进程长测

两个 Python 3.10+ 工具仅依赖标准库。不要把测试图、生产图库、路径、租约、凭据或逐图 JSONL 提交到仓库。两者都**不请求模型或网络**。本地分数是输入记录之间的一致性，不是模型身份证明、真实视觉验收或自动删除授权。

## 准备独立人工基准

在项目外建立专用平面目录，仅放有权使用的测试图；不要指向生产图库。必须使用与待测记录完全一致的图片字节。初始构图与最终裁后标注应分别建集，不能把两次 SHA 当成同一画面。命令示例：

```sh
python3 scripts/bdm_visual_eval.py prepare --images /tmp/eval/images --kind authorized_test_images --gold /tmp/eval/template.jsonl
python3 scripts/bdm_visual_eval.py label --images /tmp/eval/images --gold /tmp/eval/template.jsonl --save-as /tmp/eval/gold.jsonl
```

合成测试改用 `--kind synthetic`，不可混评。逐图用本地查看器打开文件，独立于预测填写基准。每次提示后输入一行 JSON 修改标签；回车保留，`q` 保存并结束。输出必须是新文件。也可离线编辑模板副本。示例标签（仅演示结构）：

```json
{"groups":["expression_sheet","edge_watermark"],"decision":"defer","eligible_for":["contact_sheet"],"watermark":true,"instances":[{"character_tag":"hero","variant_tag":"hero_blue","tags":["blue_coat"],"bbox_1000_xyxy":[30,0,420,900]}]}
```

- `prepare` 输出 V2 的 11 个组名和建议数量。每图可属于多组，但不允许相同字节重复计分。不知道则留 `null`，不是负样本。空数组表示确实检查过、没有相应内容。
- `decision` 评主训练集准入（`keep`、`reject`、`defer`），特殊用途由 `eligible_for` 独立记录。水印统计是否存在，含署名、账号等；不表示定位和文字识别正确。
- 每人给出 0–1000 归一化的可见区域（左上原点、右下边界不含）。仅标可靠身份。省略 `variant_tag` 或 `tags` 表示不考核该项；明确无服装变体可写 `variant_tag:null`。标了属性即按完整集合比对，使用库内规范词。
- 裁剪维度：以**裁前**文件为样本。人工检视原图和原生候选后，将可接受的原生 `preview_sha256` 写入 `accepted_crop_sha256` 数组，若接受原图则也列出原图 SHA。预测记录以裁前 `image_sha256` 加选中方案的 `crop_sha256` 表示。仅比对精确选项，工具无法验证人工是否真的看过，不把有损展示 JPEG 的 token 当成原生 SHA。
- 最多 4096 张，单图 ≤2 GiB，检查签名字节、路径与 SHA，不负责完整解码。JSONL 每文件至多 4096 行、单行 ≤4 MiB、一次评分全部输入元数据 ≤64 MiB。使用 UTF-8。原图路径、字节或结果归属不符，重复图片或重复字段时拒绝评分。

## 导入实际结果并评分

```sh
python3 scripts/bdm_visual_eval.py score --images /tmp/eval/images --gold /tmp/eval/gold.jsonl --observations /tmp/eval/assessed.jsonl /tmp/eval/annotations.jsonl > /tmp/eval/report.json
```

一次评估一个批次或 Prompt 版本。每行可直接用一个 V2 最终 `work_assess` 结果、完整成功的 `work_finish` 回执、`list` 的最终 `curation_queue` 响应页、完整当前 `view` 元数据（不含像素）或 flat `annotations.jsonl` 训练标注行。仅导入基准内图片。队列即使某页为空也须继续读取 `next_after_id` 至空。反馈队列比较覆盖前结论，不拿修正后的人工结论当预测。预评估、失败响应、陈旧坐标和无实例的简要保存回执不能冒充最终结果。不要持久保存授权材料或提交请求体。

也可提供最小 JSONL，每行有 `image_sha256` 及若干预测字段 `decision`、`eligible_for`、`watermark`、`instances`、`crop_sha256`。相同 SHA 的不同维度可来自不同文件；相同维度不可重复。保留报告内基准与观察文件的摘要，做 Prompt 对照时仅比较同一基准、相同授权样本和足够覆盖的结果。模型来源与人工标注的真实性须在独立环境核验；报告不会自行判定已验证。

- 报告列出每组样本缺口、混淆计数和每个比率的分子分母。零分母返回 `null`。检查 `coverage`、`unknown_decision` 与 `review_by_image_sha256`，未提交不算通过。精确率只统计有相应人工真值的预测；召回率分母包括未预测的人工正样本。误通过、误拒绝建议以相应已给出结果的金标类为分母，不代表真实误删；待定和缺失按全部样本计。裁剪接受率仅分母含已评选的方案。
- 特殊用途按图和用途的命中对计算微平均，排除 `foundation`、`text_to_image`、`aesthetic`。人物按 IoU ≥ 0.5 建立一对一最大数量匹配，优先更高重叠度和可用空位；不依据名字或服装选配，不承诺最大总 IoU。独立统计定位精确率、召回率、身份正确率和属性绑定准确率。漏检不能得分，身份错误不能得对应属性分。重叠歧义和语义仍须人工复核。

## Linux 守护进程探针

仅运行可信构建。探针自行创建临时 HOME、空库和受管目录，不接受用户库，不开启订阅；结束时按 PID 请求退出、检查锁和 SQLite 完整性。`--bucket` 每周期以同一张合成 1024² PNG 提交一个独立分桶任务并重放相同请求，检查完成与副作用总数。它不是下载、模型或 GUI 压测。

```sh
python3 scripts/bdm_daemon_soak.py --bdm target/debug/bdm --seconds 1800 --interval 5 > /tmp/bdm-idle.jsonl
python3 scripts/bdm_daemon_soak.py --bdm target/debug/bdm --bucket --seconds 7200 --interval 15 > /tmp/bdm-bucket.jsonl
python3 -m unittest discover -s tests -p 'test_bdm_visual_eval.py' -v
BDM_TEST_BIN=target/debug/bdm python3 -m unittest discover -s tests -p 'test_visual_runtime.py' -v
```

`--seconds` 可设 1–86400，`--interval` 可设 1–60 秒。记录真实经过时间、二进制摘要、CPU 亲和（最多 4 个逻辑核）、每进程地址空间上限（最高 8 GiB，非整机内存）、RSS、句柄、DB/WAL 采样字节和状态检测。CPU 使用守护进程自身的用户态及内核态时间差，不含 CLI 或 Python；单核百分比再除以亲和核数为预算比例。CLI 检查本身会带来轻微额外负载。只有退出码 0 且末尾有 `summary` 才算该时长测完。中断日志仅报告已经观测的时间和样本。另行进行真实 Windows、长期混合负载和外部模型验收。
