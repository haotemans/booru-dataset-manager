# BDM-14：Pixiv 跨页恢复与原图复核

## 已接入的路径

- 已有桌面和 Agent 队列都通过 `PixivProvider::for_job` 调用 `bdm_application::ingest::run`。复用 v7 的 `provider='pixiv'`、`post_id = 作品 ID × 10000 + 从 0 开始的页号`、`ingest_outcomes` 以及任务中的 `before_id`。不改数据库，不重写旧图库。
- 本次修复：画师发布了新作品，原本的三页作品被挤出 `max_works=1`。若中断前已处理 p2，恢复时通过同任务、同集合、同平台的持久化处理记录核对游标，并要求作品仍在该画师当前列表中。仅继续 p1、p0，不请求 p2 正文，也不开始下载新作或扩大窗口。没有记录的越界游标、列表中已消失的作品、无效的页数均停止处理。未将整个画师索引持久化为历史快照。
- 旧任务重试从 `failed_posts` 开始，早于首次 `posts()`。因此在真正的 `download` 入口复核当前作品元数据，不把落盘的 URL 当作授权。常规队列复核画师 UID；桌面手动找回原图保留原有的无 UID 模式，须经相同作品页、完整 URL、尺寸及公开状态复核，继续走 `redownload_original` 的文件校验。
- 同一批内仅保留最近一部作品的页地址及尺寸，单页只能使用一次且最多 60 秒；进程重启、过期或再次请求须重查。拒绝非公开、仅登录可见、未列出、遮蔽、年龄受限及动图作品；公开状态关键字段缺失则返回无效响应。保留原有 HTTPS、主机/路径/文件名检查、禁重定向与取消机制。文件写入只允许创建新暂存文件。
- 单次元数据响应上限 4 MiB，标签按页展开后总量上限 4 MiB，单页原图仍限 64 MiB。额外开销主要是重启、重试和手动找回时的作品元数据请求，多页还需页清单；不引入原图副本、模型、后台扫描或持久化缓存。

## 复验

在获准的隔离云环境使用锁定依赖，离线执行：

```sh
cargo fmt --all -- --check
cargo test --locked --offline -p bdm-infrastructure --lib pixiv -- --test-threads=2
cargo clippy --locked --offline -p bdm-infrastructure --lib --tests -- -D warnings
```

`crates/infrastructure/src/pixiv/offline.rs` 只替换 HTTP 请求的返回值；未登记路径使测试失败。合成输入覆盖三页中断后 SQLite 重开、越界游标、画师清单变化、单次凭据过期、URL 替换、当前作者或可见性变化、失败记录恢复及桌面找回。核对实际请求序列、已保存内容和任务游标。这里的拒绝、资源不存在和网络错误由传输层注入，不是第三方服务实测。没有使用真实账号、图库、付费服务或上传操作。

## 边界与未验证项

- [Pixiv 可见范围](https://www.pixiv.help/hc/en-us/articles/235645927-Can-I-set-the-privacy-settings-for-my-work)：标题、说明及标签可见不代表图片对访客可见。[作品重投](https://www.pixiv.help/hc/en-us/articles/235584308-Can-I-repost-contents-submitted-to-pixiv)：作品可换图和调序，因此不能只依赖作品号与页码。[收藏不可见的原因](https://www.pixiv.help/hc/en-us/articles/235646967-What-are-Bookmarks)：资源消失不等于已证实作者删除。404 或列表消失只报未找到，不伪造删除原因，不能因此删除本地原件。
- 沿用仓库已有站点适配器，以上帮助页不是开放下载 API 契约。JSON 字段及公开状态映射只经过合成样本验证；不可将网站可见性当成批量下载、训练、再分发、备份或其他外发许可。真实站点授权及联网验证 **BLOCKED**；授权不明只处理用户有权使用的本地素材，不读取浏览器会话。
- 未实现完整作品链接批量导入、翻译标签/完整标题/描述/日期的独立持久化及画师全量快照；当前修复不提供对同一 URL 静默替换内容的完整防护。已完成页不是全套作品历史版本锁。Windows 构建及实机运行须另验。
- 回退：撤回本 PR 的提供器与测试文件即可，无需降级数据库。旧实现恢复前应暂停待重试队列，避免再次直接使用旧地址。
