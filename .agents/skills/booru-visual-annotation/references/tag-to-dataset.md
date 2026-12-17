# 从一个 tag 连续处理到标注完成

## 筛选阈值的保存与恢复

在 policy.capabilities 包含 `pipeline_screening_recipe_v1` 时，先用 `bdm_pipeline({"action":"preview_recipe"})` 查看默认值；把返回的 `recipe` 对象保存为自己的 JSON 即可复制、编辑、复用。例如 `{"version":1,"minimum_short_side":1024,"illustration_minimum":8.5}`；将它作为 `preview_recipe` 或 `submit` 的 `recipe` 字段。不要同时传顶层同名阈值。配方只保存筛选阈值，不包含图库、查询、覆盖许可、上传许可或费用。当前批次恢复用原 download_id 查询 status，不因修改配方而重跑下载。

## 识别意图

- “下载 blue_archive 开干”“下这个 tag 然后开始干活”“下载并清洗打标”均启动默认流程。提取用户实际给出的查询，保留下划线、括号及多标签的空格 AND 关系。示例 tag 不作为缺省值。
- 对刚下载的批次说“开工”“继续干活”，复用对应下载或处理任务，先查状态，不重复提交。仅说“下载 X”且没有后续处理意图时只下载。用户指定的阈值、范围、禁裁剪等优先。只有目标缺失或存在多个无法区分的批次时，才问一句目标 tag。
- 默认处理本次新增到目标收藏的图片，保留原图和既有标注。默认不删除、不覆盖、不独立调用付费接口、不导出。用户明确要求处理整个收藏或导出时才扩展。已授权流程连续运行，逐图检查，无需逐图确认。

## 首选流水线

读一次 bdm_policy。具备 pipeline 能力且用户要求默认联合处理时，用 bdm_pipeline 直接传参。换成实际查询与新请求号。

```json
{"action":"submit","query":"blue_archive","request_id":"example-001"}
```

- 默认使用自动来源、短边 800、八项偏好和美学线 7。只有明确获准向 Google 发送原图并有数量预算，才同时传 allow_google_upload=true 与 max_uploads。普通“开干”使用本地检查和 Agent 视觉判断。
- 保存 download_id。同一提交重试用原参数和原请求号。守护进程运行时按需用 action=status 查看，不忙轮询。无守护进程时用 action=advance 和 download_id 分段推进。检查 download_state，暂停、下载失败时用原 bdm_download 下载控制。准备阶段 failed 时先排查原因。若 unconfirmed_upload 有值，先核实可能已计费的请求，在确认允许再次尝试后才用 action=retry。重试不会恢复已预留的预算。empty 时汇报拦截原因并结束。不要重复下载、遍历收藏、手动再扫、再建任务。
- stage=curate 后沿用 job_id。work_counts.local 未清空且无守护进程时继续 advance。已有 triage 工作可直接 bdm_work_next。若 illustration_filter.screened_score 有值，沿用该分数，检查实际画面和排除项，不再调用 Google。有 `finish_next` 能力时按 [连续处理](durable-work.md) 在终审时带 next_owner，直接检查返回的下一张。按 [插画筛选](illustration-screening.md) 的首次判断规则处理，随后沿用裁剪、合并标注与核对流程。按 job_status 统计完成项，不能把预检 passed 当成已标注。
- 任一步中断先按已知 ID 查状态，不能因超时改走旧路径。只下载、非默认类别或服务端缺少 pipeline 能力时才用下面的手动路径。

## 手动下载与锁定范围

1. 读取一次 `bdm_policy`。确认可写及支持下载查询、持久任务和插画预设。用 `bdm_collections` 找完整匹配的 query 收藏，按 next_after_id 翻页。已有收藏先用 `bdm_list_media` 按准确的 collection 标签分页记录原 ID 集合和 SHA。新收藏的基线为空。不要把同名画师或角色收藏当成目标。
2. 用 `bdm_download` 提交。将下例的 query 和 request_id 换成实际查询与本次唯一请求号。指定来源或短边时采用用户值。

```json
{"operation":"download_query_submit","input":{"request_id":"example-run-001","query":"blue_archive","source":"automatic","minimum_short_side":800}}
```

3. 记下 download_id、collection_id 和请求号。用同一工具的 download_status 查询，input 只传 download_id。有守护进程则等待状态推进，否则按需用 `bdm_job` 的 jobs_tick 推进本地队列。queued 只代表排队。遇到暂停尊重暂停，失败保留游标并报告。超时先查原任务，相同提交重试复用原请求号。
4. 下载成功后用返回的 collection_id 核对收藏 tag，再分页取 ID。取下载后集合减下载前集合，已有完成标注、历史拒绝、来源不明或并发变动的项单列复核。不要用下载计数、最大 ID 或整个收藏代替差集。若无基线，优先用已记录的批次 ID 清单，不能还原范围时仅确认范围。新增为零则如实结束。
5. 保存续跑所需的查询、下载 ID、目标媒体 ID、处理任务 ID 和阶段，避免记录凭据或租约令牌。跨会话先查原任务，不把续跑当作一次新下载。

## 自动衔接

1. 仅对实际目标按 [插画筛选](illustration-screening.md) 的去重和质量规则处理。单张无需批内配对。复用已验证的导入解码、短边校验及当前版本报告。没有桌面报告时可按导入校验、当前尺寸、预检哈希和首次完整看图检查清晰度、对比度及明显损坏。可疑项延后，说明实际检查范围，不能声称跑过桌面质量中心。
2. 对合格 ID 用 [持久任务](durable-work.md) 计划和提交 curate，默认 `illustration_minimum=7`、`overwrite=false`，输出 caption、tags、regions。按 ID 分批，每个计划最多 10000 项。先由本地标签预筛，再在首次看图时判断八项偏好和美学。未通过或拿不准就 defer，不生成裁剪方案或训练文本。
3. 通过后仅在能保全构图时按 [裁剪规则](crop-first-curation.md) 预览和应用。不能安全移除的水印保留，在最终画面描述并标框。普通图直接联合标注。按实际回执核对保存和保留项。只修正失败阶段。
4. 完成时简报查询、实际新增、排除、复核、裁剪、标注完成及失败数量，附未处理原因和可续跑的任务 ID。无需逐张贴标注。仅在已有导出授权时导出本批核实通过的 ID。
