# 图库健康统计

`bdm catalog_health --catalog <SQLite 绝对路径> --project-root <绝对路径> --library-root <绝对路径>`
与 MCP `bdm_catalog_health`（参数 `{}`）返回同样的版本化 JSON。该操作始终只读，即使 CLI 带有
`--allow-writes`。可用 `bdm schema catalog_health` 查看参数；不会启动后台任务或模型。

- `media` 是媒体行数。保留标记、逻辑回收站、待恢复的删除日志分别计数，可能重叠。当前审核只表示记录 SHA 和目录里的当前图片 SHA 相同；陈旧审核及缺失当前 SHA 单独计数。
- `source_links` 统计来源关联，不是唯一图片计数。同一图片可关联多个来源；Safebooru 与 Danbooru 在 SQLite 中共用命名空间。没有关联的媒体行单独列出，不推断其来源。
- `annotation_artifacts` 统计非空的当前 Tags 与通用 Caption 记录，也列出其中设置数据库 reviewed 标记的数量；不读取 TXT 文件，也不把 reviewed 标记视作视觉正确性。
- `structured_annotation_presence` 区分与当前媒体 SHA 匹配的结构化记录、短 Caption、长 Caption、人物实例数组及区域数组，以及陈旧或未绑定的训练记录。数组非空不表示坐标、身份、服装绑定已经验证。
- `jobs` 分开展示本地图像分析、下载、Agent Job、Agent 图片工作项。工作项阶段计数不是可领取任务数；暂停 Job 也可能包含未租用的待处理阶段。旧目录缺少 Agent 任务表时，相应统计为 `null` 而非假报零。

这是**按需全量元数据扫描**。所有计数来自同一个 SQLite 读事务，返回固定数量的字段，不把媒体表装进内存，不扫描原图或缩略图，不自动由桌面刷新。大库宜在空闲时执行；SQLite 计算预算约 30 秒，超限返回 `catalog_health_timeout`，不返回部分计数。数据库等待和底层 I/O 延迟不保证受该计算预算约束。此报告不是文件完整性、视觉语义、导出准入或数据泄漏验收。
