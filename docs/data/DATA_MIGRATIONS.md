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
