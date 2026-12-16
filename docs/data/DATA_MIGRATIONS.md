# SQLite schema migration policy

已发布链：v1 收藏 → v2 媒体及导入 → v3 工作流 → v4 发现画师 → v5 下载查询 → v6 多图源 → v7 Pixiv。本次不提升正式库版本，不更改已发布 SQL，不移动任何图片。早期交付记录：[工作流交付](../planning/WORKFLOW_DELIVERY.md)。

Migration 004 rebuilds collections with paired nullable source identity/count, preserving local IDs, the autoincrement high-water mark and dependent media/job references. Foreign-key enforcement is temporarily disabled before the immediate migration transaction; foreign_key_check and quick_check must pass before commit, and enforcement is restored before returning a repository. Existing v1–v3 catalogs receive a consistent pre-version SQLite backup. Reverse media association/source indexes support batch loading and deletion. Artist backfill runs after file/deletion recovery, in one transaction over all surviving source records; raw source metadata, current edits and text artifacts are preserved. Earlier boundary notes below describe v1 history.

Every schema change is a numbered, immutable migration with a checksum. Never edit a migration already shipped; add a forward migration. Store schema version and migration history in the database. Enable foreign keys on every connection and configure a documented busy timeout. Transactions must be explicit for multi-row state changes.

## Upgrade protocol

1. Detect current schema version before opening normal repositories.
2. Create a consistent database backup/snapshot using SQLite-supported mechanisms; do not copy a live WAL database file alone.
3. Apply each migration transactionally where SQLite permits.
4. Run integrity checks and required data invariants.
5. Commit the new schema version only after successful migration.
6. If migration fails, preserve the original database and report a recovery path; never continue with a partially upgraded schema.

## Data integrity

Use foreign keys for ownership relations, explicit unique indexes for provider identity and exact duplicate keys, and check constraints for enumerated states where practical. Define whether nullable fields mean unknown, not applicable, or not yet fetched. Avoid storing derived counts as authoritative data. Use UTC timestamps in a documented format and never rely on local display strings for ordering.

## Migration tests

- Fresh database from an empty directory
- Upgrade from every supported previous schema fixture
- Interrupted migration and reopen
- Duplicate provider IDs and MD5 conflict handling
- Foreign-key integrity and orphan detection
- Unicode paths and malformed/legacy text metadata
- Backup/restore across schema versions

Migration fixtures must contain synthetic test data, not user media or credentials.

## 当前启动和恢复流程

- 入口：`SqliteCatalog::open` 在申请写锁前拒绝未知版本，在同一 `BEGIN IMMEDIATE` 内重新读取版本并核验历史；`connect_existing` 只接受当前版本，同样检查完整迁移链，不迁移或备份。未编号但已有用户对象的库不会被当作空库。
- 注册：新脚本追加至 `crates/infrastructure/src/catalog/migration.rs` 的 `SCRIPTS` 末尾，序号从 1 开始。脚本只负责该版本 DDL/DML 并在末尾设置自身的 `PRAGMA user_version`；不得自行提交、重置版本或预填迁移日志。运行器只执行尚未应用的后缀，逐步核对版本并登记 UTF-8 SQL 统一 CRLF→LF 后的 SHA-256。旧日志缺失、超前或摘要不符时停止。
- 备份：迁移旧库前，升级进程保持写保留锁，通过独立只读连接调用 SQLite Backup API，包含已提交但尚未 checkpoint 的 WAL 内容，不改变源库日志模式。临时副本经版本、校验链和 `quick_check` 核验后同目录发布，通常为 `catalog.pre-vN.sqlite3`。已存在同名旧文件或旁挂日志时，不覆盖、不删除；按需使用 `catalog.pre-vN.<SHA-256>.sqlite3`，可复用无旁挂日志且摘要相同的副本。备份只是数据库恢复点，不含外部图片。预留数据库副本、迁移日志、改表和临时空间；低空间或无法安全发布时中止，保留原库。
- 提交：为允许重建旧表，初始化连接在事务外临时关闭外键执行，提交前运行 `foreign_key_check` 和 `quick_check`，失败回滚，成功后恢复外键。数据库等待上限 3 秒；升级时宜关闭其他写入端。动态 Agent 附表尚未纳入编号迁移，历史校验不能替代全表结构与业务数据校验。
- 恢复：停止所有写入，保留故障库、与其对应的 WAL/SHM 或回滚日志及所有备份。将确认的恢复点复制到独立目录，先以匹配版本检查 `integrity_check`、外键、媒体路径和人工文本，确认无新增写入需要保留后再切换。禁止直接覆盖现用数据库、单独清理 WAL 或手工降级 `user_version`。
- 复测：在隔离云端执行 `cargo test --locked -p bdm-infrastructure --lib catalog::`。夹具使用已发布 001–007 校验值；v8 只作为测试事务，验证追加脚本不会重放 v7、错误步会回滚，不表示已有正式 v8。

## BDM Next：v7 变更通知扩展（独立版本 v1）

**何时安装。** 桌面初始化或授权的 `bdm init --allow-writes` 通过
`SqliteCatalog::open` 安装 [变更扩展 v1](../../crates/infrastructure/src/catalog/changes_v1.sql)。
主库 `user_version=7`，不改写 001–007 和历史校验值。旧版能继续访问主表，使用旧版写入也会触发同一组通知。
单纯访问 `connect_existing` 不升级旧库；未安装时订阅读取会返回 `catalog_events_unavailable`，
不能将其当成“没有变化”。旧版便携批次脚本不了解扩展，应随新版程序一起升级。

**回滚点。** 旧 v7 在保留写锁、校验完整主库历史后，先按上述 SQLite Backup API
流程生成并验证 `catalog.pre-events-v1.sqlite3`（同名异内容仍须使用摘要后缀）。
v1–v6 复用原升级前备份；全新空库无需备份。所有 DDL、约束检查和快速检查共用一次事务。
扩展按对象类型、名称、所属表、LF 规范化 SQL 的 SHA-256 整体识别，缺对象、对象被改或加入
未知同命名空间对象则拒绝启动，不在损坏的扩展上增量修补。首次安装需要副本空间、
建立待分析/待审核部分索引的时间和写锁；大库宜先关闭其他写入端并安排维护窗口。
故障时按前述独立副本恢复流程操作；备份不包括媒体文件，不可直接覆盖当前图库。

**提交和重放。** `changes_since(after, limit)` 按本库事件 ID 升序返回严格大于
`after` 的已提交失效通知（1–256 条）。写入回滚不会发布通知。头尾与分页使用同一次只读快照。
每满 64 条修剪，保留最近 8192–8255 条，不保存图片、路径、任务文本、凭据、租约内容。
事件不是历史审计，也不是文件就绪或删除授权。客户端应按 ID 去重，合并相同对象，重新查询权威状态；
成功刷新后再保存 `next_cursor`。发现缺口、过期或超前时 `snapshot_required=true`，
应先按权威查询重建快照，再从本次返回的 `head` 补齐并发变化。切换或恢复图库后应放弃旧游标；
不同图库的序号不可比较。便携批次只在隔离的暂存副本中清空事件及计数器，不携带其他批次的事件。

- `media`、`review`、`quality`、`annotation`、`membership`、`source`：媒体 ID。
- `collection`：收藏 ID；`tag_rules`：规则记录 ID。
- `download`：下载任务 ID；`job`、`handoff`、`work`：工作流 ID。仅续期不发布。
- 这是主表变更通知，不替代已有虚拟数据集专属 changes 接口，不覆盖独立的画师身份扩展、
  文件系统侧改、外部模型状态或远程传输协议。
