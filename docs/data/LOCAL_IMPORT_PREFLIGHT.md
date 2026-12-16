# BDM-07：本地图片预检与核对后复制

基线：`a04bb3328447240d04526cf09120cf06c6d239c6`。当前为**预览和受校验的复制入库，不是移动**。所有模式都保留外部源图和 TXT；未新增表、迁移、依赖或联网请求。复用现有集合，不把集合等同于未来的训练数据集。

## 接口

CLI 的 `import_local` 和 MCP 的 `bdm_import_local` 共享入口，仍须由可信宿主开启写权限。这是因为读取库外绝对路径本身就有权限边界；不能给不受信任的模型开放。预览不创建集合、不登记媒体、不写入导入日志；打开可写服务时原有的数据库初始化与维护逻辑仍可能运行。

使用已存在的集合 ID 和 1–64 个不同、位于媒体库外的 PNG、JPEG 或 WebP 静态文件；以下均为示例值：

```json
{
  "collection_id": 7,
  "paths": ["D:\\示例\\图一.png", "D:\\示例\\图二.jpg"],
  "minimum_short_side": 800,
  "model": "offline",
  "reason": "核对所选两张图",
  "dry_run": true
}
```

1. CLI 在初始化过的测试库上执行 `bdm import_local --catalog ABS_DB --project-root ABS_DIR --library-root ABS_LIB --input preview.json --allow-writes`。MCP 可直接传同一 JSON 对象。
2. 看 `plan.items`（输入顺序）；`new` 是新文件，`managed_duplicate` 引用核验通过的媒体 ID，`batch_duplicate` 的 `duplicate_of_index` 指向本批首次出现的索引（从 0 开始）。`invalid_image` 是解码、尺寸或大小不合规，`unverified_original` 表示无法验证原件或存在占用、冲突。两种阻断项均使 `can_import=false`，不签发可用摘要。路径或 I/O 错误也可能导致整次请求失败。
3. 只有确认无误且 `can_import=true` 时，移除 `dry_run`，新增 `expected_plan_sha256`，值取此次 `plan_sha256`，其余业务参数不变，再调用同一命令或工具。入口先重算整批；源内容、顺序、目标集合、参数或去重结果变化时，返回 `stale_import_plan` 或相应错误，不开始该批写入。每个文件正式导入时还核对送入导入器的实际字节。**该摘要是变更检测，不是权限凭证或数据库快照**。旧调用不传二者时仍能按原方式直接复制，含按名称创建集合。
4. 核对 `imported_count`、`duplicate_count` 与逐项状态。逐文件提交，不是整批原子事务；应用中途出错时，已提交的媒体可能保留。重新预检并核对结果，不要依据旧摘要重试或删除源文件。

## 数据及资源边界

- 仅探测同目录同 stem 的 `.txt` 普通文件；`txt_present=null` 表示检查失败。既不读文本，也不导入、移动或删除文本。响应明确标记 `source_cleanup="disabled"` 和 `txt_imported=false`。响应可能含用户选择的路径和图库信息，应留在本机。
- 预检逐文件解码，每个源文件上限 64 MiB，沿用现有尺寸和解码限制。预检、核对、复制会增加本机读取和解码成本；不缓存整批解码图。仅统计去重后新增源文件大小 `new_source_bytes`，不代表磁盘峰值、预留或实际分配，未计工作图、缩略图、暂存和 SQLite。
- 旧 MD5 仅作候选索引。复用时核对受管路径、删除日志、工作图及对应原件，不能用裁剪版或压平版代替原件；相同 SHA-256 的候选还须字节一致。该检查也保护新图源带入同一字节的合并路径；已绑定图源的提前返回走另外的验证路径，不宣称在此覆盖。
- 尚未接通目录扫描、GUI、训练数据集联动、同卷或跨卷移动、持久断点及源删除。**不得**用复制成功或摘要相等替代用户授权、目标持久化、卷预算、源身份复核与恢复日志。未实测 Windows 路径、文件占用和故障恢复。

## 复验

在隔离云端环境执行，不使用真实图库。Python 脚本只向临时目录写合成图片，用于复验指定的可信 CLI，不需要第三方包。

```sh
cargo test --locked -p bdm-infrastructure --lib ingest::local_preflight::tests
cargo build --locked -p bdm-agent
python3 scripts/check_local_import.py target/debug/bdm
```

若另设 Cargo 输出目录，替换可执行文件路径。脚本核对预览、旧计划失败时库内受管文件字节及五张业务表不变，输入复原后新增 1 份、复用 2 次，三份外部源图和同名 TXT 均未修改。Rust 用例另核对第二图源遇到缺失原件不会绑定，恢复原字节后两来源仍共享一份媒体。回退时还原本补丁即可，无数据库回迁；已经复制进库的资产应保留。
