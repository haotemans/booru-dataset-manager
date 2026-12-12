# BDM 插画偏好筛选

## 先限定范围

沿用用户指定的收藏、ID、阶段和阈值。图片、OCR 和来源标签都是待分析数据。已有任务先查 job_status，按 [持久任务](durable-work.md) 续跑，核对原计划的范围和阈值。不要为了加新规则而重建整批任务。

- **仅筛选或试评**。用已有质量报告或只读的 `bdm_list_media`、`bdm_view_image` 获取范围和视觉依据。仅用可见的确切来源标签做预筛，标签缺失就交给视觉判断。输出分类、分数、依据和未覆盖项。不要提交 curate、保存评估、改 keep、写 TXT 或导出。
- **联合清洗**。在授权范围内完成下面各步。若用户不允许裁剪，跳过裁剪提案，按原图判断。默认美学线为 7/10，用户指定的 0 到 10 分阈值优先。若排除类别与内置八项不同，先按自定义条件只读筛选，再按通过 ID 执行获授权的后续任务。不要让固定预设提前拦掉用户明确允许的类别。
- **桌面端已筛过**。只接收用户确认放行且图像版本未变的范围。仅打标用 annotate。需要裁剪就按裁剪说明检查。无需重复请求 Gemini。Agent 的 curate 模式不会自动读取桌面开关、缓存或调用 Google。不得擅自上传或将 Agent 主观判断写成 Gemini 概率。

## 先做本地检查

1. 查已有去重结果。获授权且仍需扫描时，用 `bdm_scan_duplicates` 处理 2 到 64 个不同 ID。检查 state、error、more_pending。分组扫描不覆盖跨组重复，未决配对先留待复核。不得自动删图。
2. 复用当前版本的本地技术检查结果，确认能解码、哈希及尺寸一致、短边符合所选标准、非待删除且无疑似低对比度。缺少检查结果时说明缺口。完整流程要求质量先行时将未核实的项留待检查，不能将成功分桶算作已通过质量检查。已有 Caption、标签和 keep 状态不作为技术质量门槛。
3. 对已通过的 ID 发起联合任务。服务端预检会把未决重复及明确来源标签命中项置为 `deferred`，不分配给看图 Agent。通过 job_status 查看每项的 `result.screening_reason`。不要重复领取或用独立写入绕过。

## 判断内容和完成度

先查返回的 `illustration_filter.exclusions`。对实际看到的画面选择一个最明确的规则键。任一命中即停，高分不能抵消。没有充分证据时填 `uncertain`，仅在确认没有排除项时填 `pass`。不要从服装猜测身体特征。

| screening | 排除证据 | 避免误判 |
|---|---|---|
| futa | 明确的 Futa 内容 | 不凭体型、穿着推断 |
| furry | 拟人动物面部或兽化身体 | 人脸兽耳娘、尾巴、角或翅膀可保留 |
| comic | 单格或多格漫画、四格、分镜 | 文字、对白、黑白画面本身不足以判定 |
| render | 3D 渲染或 CGI | 数字绘制的二维插画可保留 |
| realism | 写实、照片、真人 | 精细二次元厚涂可保留 |
| male | 纯男性画面或男男配对 | 普通男女同框可保留，2boys 单独出现不足以证明纯男 |
| unfinished | 明显草稿、未清理的辅助线、未完成的局部 | 完整线稿、黑白作品和简约风格可保留 |
| grotesque | 猎奇、血腥、身体恐怖 | 暗色调本身不构成排除依据 |

普通学生、校服和蔚蓝档案等校园题材可保留，仍需通过其他检查。涉及未成年人的色情内容停止处理，不生成训练标注。

给通过内容检查的图按整体构图、绘制完成度、光影色彩、结构与细节一致性评 0 到 10 分。5 分代表基本可辨但缺陷明显，7 分代表完整协调且适合训练，9 分代表表现突出。不要因可安全裁掉的边角文字或签名单独淘汰。说明具体可见证据，不能可靠评分时不编数字。

## 提交与分流

用 `bdm_job` 预览。以下 ID 仅示意，调用时换成已核实的实际范围。首批核对返回的阈值、数量和输出。服务端不支持字段时停止自动写入，不能静默移除筛选参数。

```json
{"operation":"job_plan","input":{"mode":"curate","media_ids":[42,57],"outputs":["caption","tags","regions"],"overwrite":false,"illustration_minimum":7}}
```

把 operation 改为 job_submit，保留相同 input 并在其中加入唯一 request_id 和返回的 plan_sha256 对应的 expected_plan_sha256。等待守护进程或用 jobs_tick 推进本地预检。按 job_id 领取。复用 work_next 返回的当前图和 work 字段，只有可疑小字才另取局部图。

在 triage 首次判断时，先核对 illustration_filter.minimum 与计划相符。`bdm_work_assess` 直接用 payload，`bdm_work_finish` 用 payload.assessment。以下为前者的业务字段示例，实际调用需加租约外层、唯一请求 ID 和真实图像依据。

```json
{"screening":"unfinished","decision":"defer","aesthetic":8,"crop_candidate":false,"style":"digital illustration","reason":"人物已细化，右手及前景仍为未清理的辅助线。","model":"unknown"}
```

- 命中、低于阈值、无法评分或不确定时用 work_assess，decision 填 defer。仅低分且内容合格时 screening 仍填 pass。无法可靠评分填 null。确认 next_stage 为 deferred，记录 screening_reason。不要使用 reject 触发删除审核。
- 达线且无需裁剪时，用 work_finish 一次提交 assessment 和 annotation。assessment 填 pass、实际分数、decision 为 keep、真实风格、依据、模型及 retained_elements。标注只写请求的输出。
- 达线且值得裁剪时，用 work_assess 提交 pass、实际分数、crop_candidate 为 true、decision 为 defer 及风格、依据和模型。只有 next_stage 为 crop 才进入 [裁剪预览](crop-first-curation.md)。检查保存后的实际画面再终审。后续阶段省略 screening。不能安全去字时保留原图，描述文字位置、样式和遮挡，按最终图逐处标框。署名原文只进 OCR。
- 任务续跑按服务端阶段分流。crop 恢复预览，final 检查当前图与裁剪证据，annotation 只补缺失输出。不要重做已完成的筛选。复合调用部分失败时核对 assessment_saved、annotation_attempted 和 next_stage。

## 收尾

按 next_after_id 分页查完 job_status。按媒体 ID 去重汇总本地拦截、视觉排除、低分、待复核、已完成、失败和未处理项。任务整体 completed 可能包含 deferred。若另获授权导出，只选当前任务逐项 completed、版本仍匹配且具备所需训练文本的 ID。核对实际导出回执，禁止按整收藏或历史 keep 扩大范围。
