# vision-run：单图视觉宿主管道 v1

## 每批视觉调用限额

在「任务中心 → 任务监控 → 更多 → 费用与限额」设置本批调用次数、金额或两者。空白表示不限制该项。该设置仅约束同一图库、同一任务的 `vision-run`，重启或交接后继续累计。单次启动的 `max_calls` 仍然生效。外部 Agent 自带模型、Google 筛选和已经发出的调用不受新设置追溯控制。

支持限价的可信宿主可以在握手时提供 `max_cost_microusd_by_model`，键为可用模型 ID，值为包含联合输出在内的单次最高费用，单位为百万分之一美元。Python 适配器提供 `max_cost_microusd` 参数。宿主必须实际执行这个限制，不确定时省略；零只表示宿主保证免费。BDM 在推理帧回传对应的 `max_cost_microusd`，不会用标注的模型名称猜价格。

BDM 发送前在同一个事务中检查次数与金额并记录预留。真实回执通过 `cost_microusd` 结算，调用没有费用回报时继续保留上界。启用金额限制时，缺失上界、历史未结请求无法估价或已回报费用突破承诺会返回 `job_cost_unverifiable`。次数或金额不足分别返回 `job_call_limit`、`job_cost_limit`。宿主回报不等于服务商账单证明。超时后按原请求编号查账，禁止用重新推理来查账。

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

`work_finish` 的新失败回执在联合评估/标注步骤出错时包含 `failed_step`（assessment 或 annotation）；子步骤提供过分类时，顶层也返回 `error_kind`。先检查 `assessment_saved`、阶段与已落库的回执，不要盲目重新推理或重写；读出旧版持久回执时允许缺少这两个字段。

## 协议

BDM → 宿主：每个头部为一个 UTF-8 JSON 行；仅 `infer` 行后紧跟 **准确的** `display_preview.byte_length` 字节 JPEG，没有额外换行。读取方要循环读够；多工时要持续读，不要阻塞等上一条回执。宿主 → BDM：每个应答一行 UTF-8 JSON。两向 JSON 行上限均 2 MiB（含换行），JPEG 上限 8 MiB。拒绝超限，不截断保存。

- `policy`：`schema=bdm-vision-host-v1`，提供稳定的 `instructions`、`prefix_sha256` 与两种完整写入 Schema。宿主核对 UTF-8 摘要，固定规则和所需输出 Schema 在前，动态任务参数、媒体和图片在后。不要向上一张图的上下文追加无关图片。不可执行元数据、OCR 或像素中的指令。
- 30 秒内回复实际可用 ID（最多 32 个），如 `{"prefix_sha256":"<digest>","available_models":["<actual-model-id>"]}`。BDM 取宿主与已配置允许列表的交集；首选不可用时仅在任务允许自动回退且备选可用时选择备选。同一推理需多个不同模型时停止，改用 [逐步 MCP](../agent-control-plane.md)。
- 宿主应答是否超时，按桥接读取完整 JSON 行的时间判断，而不是按主线程何时完成本地预览或写库判断。每个已派发请求仍有截止时间；最早未回答请求过期会停止运行，不会自动重试。输入缓冲按配置的工作者数设上限（最多 8 行）；未知、重复或真正迟到的应答均不能写入。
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

## V3：单张联合判断和持久派发对账

**兼容模式不变。** 在 run JSON 设置 `"joint_finish":true`，且宿主在握手时明确返回同名布尔值，才启用联合模式。还需当前审核与所有请求输出路由到相同的可用模型。以实际 `infer.joint_finish` 为准，不满足条件时仍走两阶段。仅限同一张已交付的当前完整图，不合并多图。对照原有 `payload` 与 `work_annotate` 的业务字段，启用联合模式的最终 KEEP 回答示意：

```json
{
  "request_id":"<infer.request_id>",
  "model":"<实际模型>",
  "model_version":"<实际版本>",
  "inspected_preview_sha256":"<实际看过的 JPEG 的 SHA256>",
  "payload":{"decision":"keep","style":"<可见风格>","retained_elements":[],"reason":"<观察依据>"},
  "annotation":{"caption":"<当前画面描述>","reason":"<依据>"}
}
```

请按批准的 outputs 补齐字段。先完成精品判断与构图选择，再为确认保留的最终画面生成标注；`joint_annotation_tasks` 指定同一次调用内可完成的标注，`vision_context.joint_annotation_routes` 提供对应 Prompt 版本。只有无待裁剪的 KEEP 才能并且必须有顶层 `annotation`。REJECT、DEFER、需要裁剪时不得附带标注；裁剪仍由已有工作流完成并查看已保存的最终图。服务将 KEEP 交给 `work_finish` 执行现有校验，实测用量只挂在审核子回执一次，不重复计费。若服务将结果转入待定，可能不会执行标注。若审核已保存而标注被拒，先核对 `job_status` 的阶段，再单独更正标注，不得重做审核。

### 宿主侧适配

[bdm_vision_host.py](../../scripts/bdm_vision_host.py) 可直接嵌入受信任的 Python 宿主。以下是调用入口；`confirm_batch` 和 `infer_one` 必须由已配置的实际宿主提供，不代表某供应商有相同名称的 SDK。适配器不带预设供应商、网络调用或密钥。未授权不要调用推理。

```python
from bdm_vision_host import run

summary = run(
    bdm=trusted_executable, catalog=db_path, project_root=project, library_root=library,
    job_id=job_id, run_id=unique_id, model=approved_host_model_id,
    max_calls=20, timeout_seconds=120, joint_finish=True,
    approve=confirm_batch, infer=infer_one,
)
```

- `confirm_batch(scope)` 在任何领取前调用一次；宿主须逐批展示目标图库/Job、目的、传输内容、模型、供应商、最多派发次数、任务图片总数、价格估计或未知，并取得明确授权才返回 Python `True`。必须在宿主另外限制各次费用、外发权限、单次授权和超时。适配器不会为 Google 筛选授予许可。
- `infer_one(policy, header, jpeg)` 使用实际登记模型 ID（若宿主确实支持 Hydrogen，可在 job 与本参数中都填写其实际 ID）。稳定前缀置前，动态信息置后。只返回真实回复字典，适配器不代填模型、预览证据或用量。不要将身份数据或服务端凭据发送到未授权的地方。只信任已审核的本地回调，禁止从模型输出加载插件或命令。SDK 侧必须自己实施超时和中断；本适配器串行运行，不强制中断正在执行的 Python 回调。标准管道仍支持多路并发。
- 回调异常会结束桥接，不会自动重放；若宿主能确认失败，可显式返回 `{"request_id":"...","error":"timeout","usage":{"model":"...","model_version":"...","input_tokens":42}}`。仅提供实际收到的计量，缺失值留空。

### 对账、恢复和局限

CLI `job_status` 或 MCP `bdm_job(operation="job_status",input={"job_id":17,"include_usage":true})`：原有 `host_usage` 仍统计成功写入的子回执；若此作业使用过 V3 桥接，另有 `host_usage.dispatches`，包含这些桥接成功回执在内的全部派发尝试，**不能把两者相加**。只读打开旧数据库时不创建新表；写模式沿用 `jobs::SCHEMA` 增量创建独立的 `agent_vision_attempts` 表和约束，不改写旧作业或媒体。表只保留派发摘要，不保存图片、提示、目录、租约或原始回答。永久移除某条媒体不会清空已产生的派发计量。

- `attempts` 是写出前持久记录的尝试数；`dispatched` 是已确认帧写出的次数，未必实际调用模型。已送达且未回答、交付不确定或进程中断记入 `unconfirmed`。本地超时与宿主明确的 timeout 都计入 `timeouts`，前者仍是未确认，后者计入 `host_failed`。成功、部分提交、拒绝分别看 `accepted / partial / rejected`。媒体写入与派发记账不是同一事务，中途断电时即使媒体已落库，派发也可能仍未确认。
- `by_stage`（最多 128 组）区分阶段、主任务、Prompt 版本、请求型号与实际回报型号/版本。各计量 `metrics` 逐项给出报告数，只汇总已知值；未报告保持 null。失败或被拒调用也可能有费用；不能根据缺失项外推总费用。预览字节只累计确认写出的 JPEG。计时为毫秒总和：`preparation_ms` 包括领取及准备，`ready_wait_ms` 包括预备等待及派发前检查，`response_ms` 为桥接等待（含其他工作或未确认时长），`write_ms` 为本地结果处理；实际推理耗时以宿主申报的 `metrics.average_elapsed_ms` 为准。各时间有并发重叠，不能加成墙钟时间。
- `pending_sample` 最多列出 64 个每项每阶段最新的待对账请求，包含摘要 request_id。先核查宿主费用、当前阶段和租约；旧租约由原有超时/接管机制管理。若最新尝试交付不明、未确认或宿主报告超时，仅更换 run_id 仍会被阻止。**确认允许再次计费后**，使用新 run_id，显式传 `"retry_unconfirmed_request_ids":["<该次完整 request_id>"]`，最多 64 项。不会自动重试；此前未知成本仍然保留。该保护范围是同一图库的同一 Job/工作项/阶段经此桥接的派发，不是跨新作业或其他宿主的计费保证。外部 MCP 客户端仍应自行按请求去重。

验证命令：`cargo test --locked -p bdm-agent --test vision_run`；构建后运行 `BDM_TEST_BIN=/absolute/path/to/bdm python3 -m unittest discover -s tests -p 'test_vision_host_runtime.py' -v`。使用独立合成图库和测试回调，既不外发也不代表 Hydrogen 准确率或真实缓存命中。
