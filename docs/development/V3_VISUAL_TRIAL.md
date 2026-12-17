# V3：隔离试生产与独立盲评

使用可信 BDM 和 Python 3.10+。只用专用平面测试目录，严禁指向生产库。先预留每批的新库、文件副本和预览空间。脚本不启动模型、不上传数据。不要提交逐图结果、样本、路径、凭据或试验库。

## 1. 建立批次

以项目外 /tmp/eval 为例。实际应使用受限私有目录。最多 4096 个不同字节的 PNG、JPEG 或 WebP；合成素材改为 `--kind synthetic`。

```sh
python3 scripts/bdm_visual_trial.py start --bdm target/debug/bdm --images /tmp/eval/images --kind authorized_test_images --size 20 --trial /tmp/eval/t20 --template /tmp/eval/blank20.jsonl
```

对文件 SHA 排序取样，不代表分层随机样本。先按目标用途组织合法素材，实际层次由独立人工标注，查看报告 `v3_groups` 的覆盖和缺口。脚本用 init、分批 import_local、核对 SHA 及计划范围、job_submit 和 jobs_tick 建立独立 curate 作业。只接受字节不变的导入，不做透明扁平化或源文件清理。失败时保留临时库，检查后再处理；有 trial.json 的预检中断可用 BDM 本地任务机制继续，不要重复付费。不能复用已有目标目录。

确认本批授权、结果、费用和故障后，下一批重复上述命令，更换 size、trial、template：
- 100：t100、blank100.jsonl，附加 `--prior /tmp/eval/t20`，仅新增 80 张。
- 1000：t1000、blank1000.jsonl，附加 `--prior /tmp/eval/t20 /tmp/eval/t100`，仅新增 900 张。

每次仍需保留前序样本。前序仅排除相同字节，不验证前批通过、近重复或关联组独立性。省略 prior 表示独立全量新试验，会重复纳入原样本。每批报告只计本次，不自动汇总，也不自动进阶。

## 2. 执行和取证

按 [vision-run](../integrations/VISION_RUN.md) 由已授权宿主启动，或通过 [MCP](../agent-control-plane.md) 消费。使用上一步 job_id、trial 下的 catalog.sqlite3、项目根 trial、库根 trial/library。默认 Hydrogen 仅是路由偏好，必要时用 `--preferred-model` 指定实际允许的模型 ID。控制费用和外发许可，先从一次派发开始。遇到裁剪需继续走原生候选预览、选择、应用和最终图复核；不得依据旧图做最终标注。停止写入后：

```sh
python3 scripts/bdm_visual_trial.py report --bdm target/debug/bdm --trial /tmp/eval/t20 --observations /tmp/eval/results20.jsonl
python3 scripts/bdm_visual_eval.py label --images /tmp/eval/images --gold /tmp/eval/blank20.jsonl --save-as /tmp/eval/gold20.jsonl
python3 scripts/bdm_visual_eval.py score --images /tmp/eval/images --gold /tmp/eval/gold20.jsonl --observations /tmp/eval/results20.jsonl
```

盲评者只能拿到原图、空白模板和无模型标识的候选，独立完成并封存 gold 后才可接触预测。报告核对计划、成员和当前版本，只取成功子回执，舍弃过期画面，不把人工改判当模型预测。原图裁剪可评估，已变画面的最终判断不能混入原图；对最终图另建独立金标，按 [V2](V2_VISUAL_QA.md) 加入同一 SHA、人工修正前的实例结果。短长描述及实例存在计数不表示正确。桥接派发、宿主自报与已持久化回执有重叠，不相加；未取得的模型、成本、运行资源等指标留空。结合宿主账本及独立资源探针审核，脚本不签署生产通过结论。

## 3. 质量判断

沿用 [标注格式和分母定义](V2_VISUAL_QA.md)。可增加 improved_crop_sha256，列出人工确认优于原图的候选，必须是接受列表的子集且不能包含原图。variant_tag 省略表示不评、null 为明确无变体。属性遗漏按可见实例金标 Tag 计，疑似串绑仅在多人都有真值时统计额外出现在另一实例真值中的标签，不等于视觉定案。置信度分桶比较最终建议与金标的一致性，不是自动淘汰阈值。Wilson 95% 区间按对应观察单位计算，零分母为空；关联样本未必独立，不能据此外推整库。

[正式编辑包](../data/EDIT_PAIR_V1.md) 另评：只把新模板和包内 source.png、target.png 交给独立审核者，不交付清单、模型或原审核信息。核对正向变化、保留项和长短指令，填 instruction_correct 为 true、false 或未审 null。反向独立。评分重验包成员、两图和清单摘要，分母仅已审对。

```sh
python3 scripts/bdm_visual_eval.py edit-blind --packages /tmp/eval/exports --kind synthetic --gold /tmp/eval/edits.jsonl
python3 scripts/bdm_visual_eval.py edit-score --packages /tmp/eval/exports --kind synthetic --gold /tmp/eval/edits.jsonl
```

复验：`python3 -m unittest discover -s tests -p 'test_bdm_visual_eval.py' -v`；`BDM_TEST_BIN=target/debug/bdm BDM_TRIAL_SYNTHETIC_SIZE=20 python3 -m unittest discover -s tests -p 'test_trial_runtime.py' -v`。将 20 换成 100 或 1000 可跑递增批次。后者运行真实 CLI、生成的纯色 PNG 与本地假宿主，只检验导入、预览传输、特殊用途分流、回执和取证，不代表视觉生产通过。
