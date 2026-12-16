# BDM-09 · 虚拟训练数据集

## 能做什么

把已有媒体 ID 关联到任意多个训练集；不复制原图、当前图、缩略图或 TXT。画师、角色、检索词等下载集合仍用原有 `collections` 和 `collection_media`，不改变下载、归档或原始标签的含义。媒体主键沿用本库 `media.id`，不能拿另一图库的数字 ID 直接操作。

共享入口为 `SqliteCatalog::dataset(&mut self, library_root, Command)`。CLI 的 `dataset` 和 MCP 的 `bdm_agent` 均经 `AgentService::execute` 调此入口。不启动服务器、模型、联网请求或文件清理。除明确调用下文的成员文本读取外，调用方只得到集合元数据、ID、计数、版本和变更通知，不返回路径或图片。

### 调用

使用已有绝对路径按仓库说明配置项目、库目录和数据库。以下示例针对**临时测试库**，不指定真实图库。每行是一次独立请求，保存为 UTF-8 的 `request.json`，把示例中的 ID / 版本替换为前序响应值。

```text
bdm schema dataset
bdm dataset --catalog ABS_DB --project-root ABS_PROJECT --library-root ABS_LIBRARY --input request.json
```

只读默认开启；写入需由受信的宿主明确启用 `--allow-writes`。请求体不能开启写权限。**授权范围是整个已配置 catalog 的元数据**，不是按数据集的隔离凭据；尚无细粒度外部 Agent 授权时，不要给不可信代理开启写入。添加已有图片要求文件在宿主配置的图库根内、未进入删除日志。复制只复制已有集合关系，不读取、导出或重新判断图片使用权。移除成员和删除集合不触及媒体文件，有独立文本的成员须先明确恢复继承。删除集合将永久移除该集合自身的说明、触发词、封面引用和成员关系，不提供集合历史快照。

```jsonl
{"action":"create","metadata":{"name":"角色","description":"人物训练","trigger_word":"sample"}}
{"action":"members","dataset_id":1,"expected_revision":1,"add":[7,9]}
{"action":"cover","dataset_id":1,"expected_revision":2,"media_id":7}
{"action":"copy","dataset_id":1,"expected_revision":3,"name":"概念"}
{"action":"update","dataset_id":2,"expected_revision":1,"metadata":{"trigger_word":"concept"}}
{"action":"list","after_id":0}
{"action":"get","dataset_id":2}
{"action":"changes","after_seq":0}
{"action":"clear_cover","dataset_id":2,"expected_revision":2}
{"action":"members","dataset_id":2,"expected_revision":3,"remove":[7]}
{"action":"delete","dataset_id":2,"expected_revision":4}
```

MCP 使用 `bdm_agent`，示例参数：`{"operation":"dataset","input":{"action":"list"}}`。用 `{"operation":"describe","input":{"operation":"dataset"}}` 获取参数结构。

- 成员一次增删合计 1 至 256 个不重复正 ID，交集、无效新增成员、非成员封面都会拒绝整批。删除封面对应的成员时同步清空封面。
- 名称不重复、非空、无首尾空白，最长 256 字节；触发词最长 256 字节，说明最长 2048 字节。更新时省略字段原样保留；用空字符串清除可选内容。触发词仅持久化，不自动改写训练文本。
- 创建与复制得到新 ID、初始版本 1。修改或复制已有数据集需提供当前 `expected_revision`；过时返回 `dataset_conflict`，先重新加载，再由人或获授权的宿主判断是否继续。重复添加已有关联、移除不存在的关联等无变化操作不产生事件或新版本。旧请求超时后先查询，不提供跨请求永久回执。
- `list` 每页最多 32 个集合，用 `next_after_id` 续页；`get` 每页最多 128 个成员，续页传 `after_media_id` 与首页 `dataset.revision` 对应的 `expected_revision`。空游标表示无更多数据。
- 所有变化在同一立即写事务内分配 `seq`。客户端从列表首屏的 `seq` 持续读取 `changes`，每次最多 64 条，按 `next_after_seq` 续读直到 `head_seq`。每条只提供 seq、集合 ID、版本、动作和变动计数，用于失效刷新，不能当成历史或完整审计。只保留最近 512 条；若 `refresh_required=true`，放弃本地缓存并重读列表与成员页。变更流限定当前 catalog，切换或恢复图库后清空游标。
- 名称冲突返回 `dataset_name_taken`，已删除返回 `dataset_not_found`，文件不在库内、缺失或已在删除事务中返回 `media_unavailable`，结构异常返回 `dataset_schema_mismatch`。写事务失败不留部分成员或成功事件。

## v7 兼容策略

首次成功的创建事务安装 `virtual_datasets`、`virtual_dataset_members`、`virtual_dataset_changes`、反向引用索引和两个保护触发器；只读及失败创建不安装。运行前核对 v7、外键开启状态与完整扩展定义，发现同名冲突或部分安装则拒绝操作，不自行修复。不改变 `user_version`、历史迁移、校验和或已有表内容。

单有成员到媒体的 RESTRICT 外键不足以保护旧版本：旧删除流程先发布 `deletion_journal` 再操作文件，最后才删除数据库行。故触发器在发布删除意图之前拒绝被引用的媒体；另一方向，待删除媒体不能加入集合。应用层写入使用 SQLite 立即事务序列化版本检查、成员变更和事件。旧客户端阻断时可能只看到通用 SQLite 约束错误；先核对集合指向，不自动移除成员、不重置数据库。**这不是所有旧版文件写入路径的安全保证**，尤其不覆盖未引用原件的旧删除策略、外部手改、损坏库或绕开删除日志的程序。

回退时保留扩展及触发器，不删表、不改 schema 版本。旧版仅能浏览原有下载集合，无法维护虚拟数据集；切回本版即可重新读取。设计成本为每个集合一条元数据、每个成员一条双向索引关系和最多 512 条通知；复制大型集合及统计成员数按相关成员数增长，持久化数据仅由用户操作增长。磁盘不足按事务失败处理，不预留跨卷空间。桌面 UI、导入和成员绑定的同一事务、逐图文本与训练导出的接入、细粒度审批、备份策略、Windows 实机及大库性能需后续联调，均不在本次通过范围。

## 合成回归

```sh
cargo test --locked -p bdm-infrastructure --lib datasets::
cargo test --locked -p bdm-infrastructure --lib virtual_dataset_mcp
cargo test --locked -p bdm-agent --test dataset
```

兼容夹具 `tests/compat/virtual_dataset_legacy.rs` 只加入旧代码的测试模块，业务实现保持原样。旧连接在安装触发器之前打开，由独立新 CLI 创建并添加成员。复验直接删除、人工相似复核、自动去重共用删除例程均拦截已引用图片，原图及原始标签字节不变、来源不被转移；未引用图片仍可按原流程明确删除。重开完整目录和只读连接验证 v7。此测试不调用视觉模型、不访问真实图库。云端 Linux 复现示例（旧 SHA 必须在本地可达）：

```sh
set -eu
candidate="$(mktemp -d)"
cargo build --locked -p bdm-agent --target-dir "$candidate"
export BDM_V2_CLI="$candidate/debug/bdm"
old="$(mktemp -d)"
git archive a04bb3328447240d04526cf09120cf06c6d239c6 | tar -x -C "$old"
printf '\ninclude!("%s");\n' "$PWD/tests/compat/virtual_dataset_legacy.rs" >> "$old/crates/infrastructure/src/workflow_tests.rs"
cargo test --manifest-path "$old/Cargo.toml" --target-dir "$old/target" --locked -p bdm-infrastructure --lib virtual_dataset_v7_legacy_reader_and_deletion_gate
```

## BDM-11 · 集合成员的独立标签和 Caption

入口沿用上面的 `bdm dataset`、MCP `bdm_agent` 和 `SqliteCatalog::dataset`。需要读文本的客户端才能调用 `member_text`，其响应包含当前全局和所选数据集的该字段正文。现有宿主按整个目录授予元数据读权限，写入另外需要受信宿主的 `--allow-writes`；不要把目录或写权限暴露给未授权的 Agent。读写均要求媒体仍属于该集合、位于所配置图库内且没有待删除事务；磁盘断开时先重新连接再操作。

1. 发起只读查询。一次只取一个字段；`kind` 只接受 `tags` 或 `caption`。
2. 用响应中的 `revision` 和 `text_revision` **原样**填写写请求中的两个预期版本。下面示例的字段版本为占位符，不是可用令牌。
3. 写后重新读取。更改另一个字段前也要获取其新版本，不要从前一请求拼接版本号。

```jsonl
{"action":"member_text","dataset_id":1,"media_id":7,"kind":"caption"}
{"action":"set_member_text","dataset_id":1,"media_id":7,"kind":"caption","expected_revision":3,"expected_text_revision":"<刚读到的 text_revision>","text":{"mode":"custom","content":"蓝色背景下的侧面肖像。"}}
```

| 请求 text | 查询 mode | effective_text |
|---|---|---|
| `{"mode":"inherit"}` | inherit | 撤销此集合此图此字段的覆盖，跟随图库当前值。无全局记录时为 JSON null |
| `{"mode":"blank"}` | blank | 明确为空字符串；不随以后新增的全局值改变 |
| `{"mode":"custom","content":"文本"}` | custom | 原样保留 UTF-8，不折叠空格或换行；拒绝纯空白、NUL 和超过 65536 字节的输入 |

`global` 提供当前 `text_artifacts` 的 ID、正文、状态和复核标记，缺失时为 null。选定的全局文本或图库记录中的图像 SHA-256 变化后，自定义和显式空值仍保留，查询的 `source_changed` 为 true；人应复核后再重新设置或恢复继承。字段版本与集合、成员、文本类型、集合版本、全局条目及当前覆盖绑定。集合有新变更时返回 `dataset_conflict`；即使集合版本没变，来源变化或串用其他字段的版本也返回 `dataset_text_conflict`。二者都应重新读并展示差异，不能自动重试覆盖。活动工作租约阻止独立写入（`media_leased`）。同值同来源重复设置无事件；实际写入和集合版本递增、变更通知在同一事务中完成。通知不含正文；全局编辑不产生集合事件，提交前需重读。

**复制和移除**：复制集合只复制元数据和引用，不复制独立文本。删除集合、移除带任一覆盖的成员均返回 `dataset_text_in_use`，整批回滚。请先核对并在需要时自行保存正文，逐项显式改回 `inherit`。这是删除该项覆盖，不可从事件流恢复；其他字段、其他集合、全局记录及原图不变。

**存储和回退**：不改 v7 或旧对象。首次非空操作（包括明确设为空白）在成功写事务中安装可选表 `virtual_dataset_text`，后续读写核对完整定义；无操作、失败、只读不创建表。每个被覆盖的成员最多两行，以 `(dataset_id,media_id,kind)` 为主键，存正文和一个来源摘要。外键指向成员，开启外键的 A09 老客户端移除相关成员或删除集合时会收到约束错误。回退时保留该表；旧客户端看不到独立文本，不要用旧导出替代。切回新客户端后重新读取。没有图片副本、全库修复、模型调用或网络开销；备份整个数据库时须将这些文本视为用户数据。

**范围**：这里只提供数据库中的逐图文本预览与编辑。继承的是数据库的当前记录，不会探测、导入或改写外部 TXT，不覆写原始标签或审核结论。预览不是训练审批，不自动应用触发词；训练导出仍使用原流程，不消费此覆盖。外部侧车变更检测、规则与批量编辑、专用桌面界面、审批细分和 Windows 实机验证尚未覆盖。

### 复验

```sh
cargo test --locked -p bdm-infrastructure --lib -- member_text virtual_dataset_mcp
cargo test --locked -p bdm-infrastructure -p bdm-agent
cargo clippy --locked -p bdm-infrastructure -p bdm-agent --all-targets -- -D warnings
```

跨进程复验从旧版 A09 源码构建测试宿主，合成图片由旧导入业务创建；只给宿主引入测试夹具，不接入新版业务代码。新 CLI 写入后旧宿主的移除及删除必须失败；新 CLI 明确恢复继承后旧宿主可以再次移除。将 `base` 指向包含 A09、不包含 A11 的提交；如远端迁移导致提交号改变，请先核对树内容。

```sh
set -eu
base=a1ee2d2d85c9236ed09824ef69214e90769f2924
candidate="$(mktemp -d)"
cargo build --locked -p bdm-agent --target-dir "$candidate"
export BDM_V2_CLI="$candidate/debug/bdm"
old="$(mktemp -d)"
git archive "$base" | tar -x -C "$old"
printf '\ninclude!("%s");\n' "$PWD/tests/compat/virtual_dataset_text.rs" >> "$old/crates/infrastructure/src/workflow_tests.rs"
cargo test --manifest-path "$old/Cargo.toml" --locked --target-dir "$old/target" -p bdm-infrastructure --lib a09_and_member_text_cli_share
```
