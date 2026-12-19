# Danbooru 标准词库（可选，首次需联网）

标签页 → **Danbooru 标准词库**。查询已发布版本只读且离线，查不到保留输入；不会查询未知词的网络拼写，不改图片、训练标签、现有角色审核或画师收藏。程序目录下的 `danbooru-standard-v1.sqlite3` 为独立公共词库，跨图库复用。图库文件中的人工译名按 **Danbooru tag ID** 独立保存（不是画师资料 ID 或本地收藏 ID）。同一译名可指多项；不会合并同名画师或把推导关系认定为角色亲属。同步不读图库，不会发送图片、TagRules、译名、搜索词或凭据。切换安装目录不会自动搬运旧词库；人工译名随图库数据库，不随公共词库。

在标准词库框内输入至少两个字符，可实时看到最多 8 条**官方**前缀建议。精确拼写优先，别名标明规范名，已弃用条目标明状态；只有点选时才替换输入并打开详情。人工译名仍用当前图库的「离线查词」，不混入跨图库建议。建议不会启用联网、写入标签或读取未发布的暂存代。

## 数据来源与同步语义

- 唯一远端是 `https://danbooru.donmai.us` 的 `tags.json`、`tag_aliases.json`、`tag_implications.json`，仅选所需字段。标签显示站点分类、稳定 ID、规范名、帖数、弃用状态。只使用活动别名及活动推导。上游公开依据：[标签模型](https://github.com/danbooru/danbooru/blob/master/app/models/tag.rb)、[关系模型](https://github.com/danbooru/danbooru/blob/master/app/models/tag_relationship.rb)、[ID 分页](https://github.com/danbooru/danbooru/blob/master/app/logical/pagination_extension.rb)、[标签搜索字段](https://github.com/danbooru/danbooru/blob/master/app/policies/tag_policy.rb)、[关系搜索字段](https://github.com/danbooru/danbooru/blob/master/app/policies/tag_relationship_policy.rb)。不使用镜像、请求者付费导出、爬图、付费云查询或手工 CSV 冒充同步。
- 首次/全量：按严格递减的 ID 分页，分别要求三个流出现明确空尾页，空的整个流视为错误。记录及其 ID 检查点同一事务落盘。读取程序仅看此前完整发布的一代，未发布的暂存数据重启可续。站点在数小时的扫描中可能变化；不是源站事务快照。
- 增量：以首个成功响应的源站 HTTP Date 为时间水位，至少重叠 5 分钟；每个流按 `search[updated_at]` + ID 游标读取，校验每条返回值。按稳定 ID 替换，撤销关系不再参与查询；三流完整时才原子发布。网络失败、冲突、格式不符不发布。硬删除没有通用时间事件；**全量重校**移除缺失 ID，同时刷新可能没有更新 updated_at 的 post_count。若拒绝增量中过大批次或名称冲突，可放弃暂存后重校。
- 每个请求最多 100 条、256 KiB 响应体、12 秒超时；无并发抓取、无重定向、无自动重试。数据库上限 2 GiB，SQLite 事务日志需额外空间；全量期间同时保留新旧两代，清理旧代时逐批回收，可复用空闲页，不保证立即缩小文件。增量暂存上限 100,000 条。

## CLI

```text
bdm standard-tags sync --root ABS_APP_DIR --pages 8 --allow-writes
bdm standard-tags status --root ABS_APP_DIR
bdm standard-tags lookup --root ABS_APP_DIR --name hatsune_miku
bdm standard-tags sync --root ABS_APP_DIR --full --allow-writes
bdm standard-tags abandon --root ABS_APP_DIR --allow-writes
```

`--pages` 为CLI 单次最大步数（1–32，默认 1），清理旧代也消耗步数。若中断，继续同一目录；`abandon` 仅放弃暂存，不删除已发布词库。不可将文件冒名指向图库或其它 SQLite。未建立库时，查询和状态不会自行建库。

**验证边界：** 本轮在开发环境尝试不带凭据的一条官方标签元数据请求，连接超时（HTTP 000，0 字节）。此前 V6 单条请求得到 403。上游实现核对、夹具重放和本地 SQLite 验证不是实际官方全量下载、兼容性保证或 Windows 实机验收。不同网络/来源权限下必须单独验证；不得因超时或拒绝而绕过限制。

桌面默认每次 8 页（最多 2 MiB 响应体）；可明确选中连续模式，每次至多 1,024 页（256 MiB 响应体，不含 HTTP 头）。窗口保持可用，当前页完成或超时后可暂停；关闭进程后已提交检查点仍在。

## Agent 离线词汇预检（只读）

CLI `bdm validate_visual_tags --catalog ABS_DB --project-root ABS_APP_DIR --library-root ABS_LIBRARY --input FILE`，或现有 MCP `bdm_agent` 的 `validate_visual_tags`，输入如 `{"media_id":13,"tags":["rim lighting"]}`。使用与桌面词库相同的应用目录，最多 64 个词，每个 256 字节。既有图库证据沿用原规则；对于没有本地证据的词，只报告已发布版本中确切、未弃用、没有别名历史的通用词。别名及其退役记录、未发布或缺失条目、不确定词分别报告，不自动重写。人工译名和私人词不作为官方词条返回；结果按输入序号对应。不会读取、传输图片内容、联网查词或写图库。**这是预检，不改变保存标注的既有授权、词汇、人工保护或覆盖规则。** 现有图库批量解析和联网来源筛选尚未切换到该词库。
