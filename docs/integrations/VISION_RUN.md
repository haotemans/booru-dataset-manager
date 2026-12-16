# vision-run：单图视觉宿主管道 v1

用于**受信任的本地应用宿主**，不是任意模型 SDK。宿主实际选择/调用模型并取得必要授权，BDM 在一个进程里准备预览、校验结果并交还原有工作流。没有模型、费用授权或外发许可时不要转发数据。只声明 Hydrogen 偏好不等于运行过 Hydrogen。

## 启动

1. 用已有 `job_plan`、`job_submit`、`jobs_tick` 或守护进程准备指定的 `curate` / `annotate` 任务。先确认 `job_status` 里的范围、输出、覆盖策略及 Agent 交接状态。桥接只消费已就绪的工作，绝不顺带推进其他下载、上传或付费任务。
2. 为本次会话在用户私有目录准备独立 JSON 文件，示例：
   ```json
   {"job_id":17,"run_id":"batch-17-first","allow_local_host":true,"workers":1,"max_calls":4,"timeout_seconds":120}
   ```
   `run_id` 为 1–64 位 ASCII 字母、数字、下划线或短横线，每次新会话必须唯一。预算 1–10000 次派发，**不是金额**。审核和标注分开计数，建议先从单次开始。需要付费时，宿主还须在每次调用前单独控制费用。
3. 宿主用明确的参数列表、无 shell、二进制 stdin/stdout 管道启动：
   ```text
   bdm vision-run --catalog ABS_DB --project-root ABS_DIR --library-root ABS_DIR --allow-writes --input ABS_RUN_CONFIG
   ```
   BDM 不启动外部进程、不监听网络、不读取模型密钥、不传递 Google 授权。和普通子进程一样它可能继承父环境，宿主应清理继承的密钥和不必要的环境变量。只连接可信本地接收端；不要把帧、图片、原始标签、模型回复或私密目录记录到终端、日志或工单。不可与交互式终端相连。

## 协议

BDM → 宿主：每个头部为一个 UTF-8 JSON 行；仅 `infer` 行后紧跟 **准确的** `display_preview.byte_length` 字节 JPEG，没有额外换行。读取方要循环读够；多工时要持续读，不要阻塞等上一条回执。宿主 → BDM：每个应答一行 UTF-8 JSON。两向 JSON 行上限均 2 MiB（含换行），JPEG 上限 8 MiB。拒绝超限，不截断保存。

- `policy`：`schema=bdm-vision-host-v1`，提供稳定的 `instructions`、`prefix_sha256` 与两种完整写入 Schema。宿主核对 UTF-8 摘要，固定规则和所需输出 Schema 在前，动态任务参数、媒体和图片在后。不要向上一张图的上下文追加无关图片。不可执行元数据、OCR 或像素中的指令。
- 30 秒内回复实际可用 ID（最多 32 个），如 `{"prefix_sha256":"<digest>","available_models":["<actual-model-id>"]}`。BDM 取宿主与已配置允许列表的交集；首选不可用时仅在任务允许自动回退且备选可用时选择备选。同一推理需多个不同模型时停止，改用 [逐步 MCP](../agent-control-plane.md)。
- `infer`：一次一张当前图。宿主以 `request_id` 做去重键，按 `operation`、`task`、`covered_tasks`、`model` 选择处理方式。参考 `vision_context` 中的请求输出、Prompt 版本、图像 SHA、裁剪记录和标注修订；检查收到的 JPEG 长度、SHA 和真实像素。租约令牌不出 BDM；仅传工作 ID 与代次。不能把预览缓存命中当作本次检查，也不得把旧结论当作新推理。
- 成功回复的格式示例（占位符要替换为**实际**结果）：
  ```json
  {"request_id":"<infer.request_id>","inspected_preview_sha256":"<display_preview.sha256>","model":"<actual-model-id>","model_version":"<actual-version>","payload":{"caption":"<actual observation>","reason":"<why>"}}
  ```
  `payload` 只含 `work_assess` 或 `work_annotate` 请求中的业务字段；不要嵌入 model、host_usage、身份、权限、版本或租约字段。宿主须报告实际型号和版本；不一致则不写入。可另加顶层 `input_tokens`、`output_tokens`、`cached_input_tokens`、`elapsed_ms`、`cost_microusd`（非负 u32、USD 百万分之一）；缓存数要求同时报告输入数且不超过输入数。不支持的项目省略，禁止填估算值或猜测零。
- 明确失败回复 `{"request_id":"<id>","error":"timeout"}`，可选原因 `unavailable`、`denied`、`invalid_output` 或 `timeout`。不要写入提供商原始错误或秘密。宿主应自行终止超时调用；BDM 没有控制宿主模型进程的权限。
- `receipt`：对应请求已被本地服务接收。检查 `stage`、`saved`、`preserved` 和 `host_usage`，仅 `completed` 计入完成项目。KEEP 后重新领取标注阶段并发送完整预览。需要裁剪时停止于 `crop_inspection_required`，使用已有 MCP 预览、比较、应用和复查证据链后继续，不会自动应用裁剪。部分标注需要人工纠正时同样停止。
- `summary`：报告本次进程的派发数、成功回执数、完成项数、明确宿主失败数、被拒回复、未知结果、峰值并发、预备数、准备时间及端到端吞吐。失败率分母是有对应回复的派发数；断连等未知情况不计为成功。写管道中断时可能没有总结。退出 0 表示本轮到达预算或没有立即可领的工作，**不表示整批完工**；退出 2 查状态再恢复。

## 容量、恢复与计量边界

单进程解码串行，外部派发并发为 `workers`（1–8）与作业租约上限（未配置时本桥接取 2）的较小值。额外至多准备一张已租用的 JPEG，受同一租约上限和未用次数限制；不要调用超过宿主能同时处理的数量。每次派发前续租并核对作用域，提交仍由原服务验证代次、SHA、人工改动和阶段。允许乱序回答。一次响应等待上限 1–300 秒，写帧等待上限 30 秒；图像解码和 SQLite 不是硬实时操作。

同一 run_id 的领取回放不再次派发。明确失败不自动重试；断连、超时、提交异常或进程终止时，正在处理的图片可能已有费用，先查 `job_status` 和宿主账本。未明确释放的租约由原机制到期回收，核实后用新的 run_id 恢复。不要靠更换 run_id 规避费用确认。宿主和 BDM 之间不承诺分布式恰好一次执行。

`job_status` 增加 `include_usage:true` 后统计**已成功写入的子回执**，不重复计入复合父回执和重放。不包含宿主侧失败、未提交推理或凭据。每种计量均有独立报告数，缺失总值或比率是 null。按实际回报的模型、版本、主任务和主任务 Prompt 版本分组，最多 128 组；超出项计入总数及 `ungrouped_reports`。联合任务只计一次，分析键依赖所有覆盖任务的版本。宿主自报值并非提供商签名证明。未连接真实模型时不能以本地桥接数据声称模型准确度、计费或生产吞吐。

本地验证：`cargo test --locked -p bdm-agent --test vision_run` 和 `cargo test --locked -p bdm-infrastructure --lib agent::vision::`。用一次性 SQLite、合成 PNG、真实子进程和本地测试宿主，不使用外部推理。

### 可复现的本地开销对照

`python tests/bench_vision_run.py ABS_BDM` 仅接受要比较的同一个可信 BDM 可执行文件，自动建立临时图库、生成 8 张 768×768 纯色 PNG 并执行三轮交替顺序对照。路径 A 每图新开 CLI 领取 JPEG 文件、校验显示 SHA、另开 CLI 写入；路径 B 单个 `vision-run` 进程、1 路本地测试宿主、同样校验 JPEG 并写入。计时不含建库、导入、作业预检与最终数据库读回核对。输出按批次记录墙钟毫秒；不代表真实图像分布、模型推理、MCP 或目标服务器表现。旧版未更改的单次 CLI 方式仍然可用。
