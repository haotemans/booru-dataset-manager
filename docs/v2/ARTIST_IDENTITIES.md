# BDM-16：跨图源画师身份与本地作品索引

**状态：后端及 CLI 已接入，MCP 只读。未完成桌面端联调或 Windows 实机验收。** 基线 `a04bb3328447240d04526cf09120cf06c6d239c6`。本模块不访问网络、不下载原图、不改标签，不授予训练、外发或备份权限。

## 身份规则

- 一位画师拥有一个库内稳定的 `artist_id`，可绑定多个平台及同一平台的多个账号。改名或设置别名不会改变 ID。两位画师同名也不合并，别名不是身份凭据。
- 绑定键必须是下表之一。标识符是 **JSON 字符串**，保留超过 JavaScript 安全整数范围的值。远端键用无符号规范十进制，拒绝 0、负号、加号和前导零。已有图库平台使用正 i64，X 支持正 u64。

| 示例 | 身份来源 | 本地归属依据 |
|---|---|---|
| `{"danbooru_tag_id":"42"}` | Danbooru 画师标签 ID，不是画师资料 ID、帖子 ID 或标签拼写。包括 donmai 的 Safebooru 入口。 | `collections.provider='danbooru'` |
| `{"gelbooru_tag_id":"42"}` | Gelbooru 画师标签 ID | `provider='gelbooru'` |
| `{"pixiv_uid":"42"}` | Pixiv 用户 UID，不是作品编号或页编号 | `provider='pixiv'` |
| `{"x_user_id":"42"}` | 人工提供的 X 用户 ID，不是账号名 | 仅登记元数据，未联网核验 |
| `{"local_id":"studio-01"}` | 用户指定的不变键，1–64 个 ASCII 字母、数字、连字符或下划线，区分大小写 | 仅登记元数据，不按目录或标签猜测 |

前三种仅按平台、`collections.category=1` 和 `source_tag_id` 精确关联。沿用 `catalog.rs::CollectionRepository::add`、`pixiv.rs::artist` 和 `PixivProvider::for_job` 的身份语义。作品键仍由原有 `media_sources(provider,post_id)` 管理。缺少稳定来源 ID 的旧发现标签、普通查询和角色集合不能直接转成账号。旧集合消失后身份仍在，返回 `collection_id:null`，同一个稳定键的集合再次出现时可被查询。成员关系不是作者真实性或使用授权的证明。

## 调用

用 `bdm schema artist` 和 `bdm schema artist_edit` 查精确输入。下列示例用合成数据，需将占位符换成已初始化测试库及目录的绝对路径。每次通过标准输入提供一行 JSON。

```text
bdm artist --catalog ABS_DB --project-root ABS_PROJECT --library-root ABS_LIBRARY --input -
bdm artist_edit --catalog ABS_DB --project-root ABS_PROJECT --library-root ABS_LIBRARY --allow-writes --input -
```

1. 先执行只读 `{"action":"collection","collection_id":7}` 或 `{"action":"lookup","account":{"pixiv_uid":"42"}}`。返回登记人 ID 或 null，以及对应的本地集合 ID 或 null。
2. 人工确认归属后执行 `artist_edit`。以下每行单独调用；示例假设新画师 ID 为 1，实际须使用上一步返回的 ID 和 revision。

```jsonl
{"action":"create","display_name":"示例画师","account":{"pixiv_uid":"42"}}
{"action":"bind","artist_id":1,"expected_revision":1,"account":{"danbooru_tag_id":"42"}}
{"action":"rename","artist_id":1,"expected_revision":2,"display_name":"新名"}
{"action":"set_aliases","artist_id":1,"expected_revision":3,"aliases":["示例画师"]}
```

3. `artist` 查 `{"action":"get","artist_id":1}` 或 `{"action":"list","after_id":0}`。查作品用 `{"action":"works","artist_id":1,"expected_revision":4,"after_media_id":0}`；可附加已绑定的 `account` 限定单个账号。返回去重的 `media_id` 及所有命中集合 ID，不返回路径、文件或原始文本。列表和作品页上限 64 项，下页使用对应 `next_after_id` 或 `next_after_media_id`，null 表示结束。每页一个读事务；revision 只覆盖身份，旧客户端并行改变集合成员后应从首页重新查，不能当作冻结快照。
4. 错误关联可用 `{"action":"unbind","artist_id":1,"expected_revision":4,"account":{"pixiv_uid":"42"}}`。若已有另一位画师，要纠正、拆分或归并绑定，用以下单次写入**代替**先解绑再绑定。两个版本号和每项归属必须全部吻合，否则整批回滚。新建目标可先用不冲突的本地键。原画师档案、别名和未选择的绑定不会被删除或复制。

```json
{"action":"transfer","artist_id":1,"expected_revision":4,"to_artist_id":2,"to_revision":1,
 "accounts":[{"pixiv_uid":"42"},{"danbooru_tag_id":"42"}]}
```

写入只能由可信宿主显式开启。JSON 不能提升权限；MCP 仅提供 `bdm_artist` 查询，开写服务的旧 `bdm_agent` 入口也不放行 `artist_edit`。应用内入口为 `SqliteCatalog::{artist,artist_edit}`。未实现每位外部操作者的细粒度授权，不应将本地可写 CLI 或整个图库开放给非可信 Agent。不要把私密备注、图片链接或凭据写进名称；向有权访问本地元数据的客户端提供这些名称，完整库备份也会包含这些关联。

## 数据、成本与恢复

- 第一次成功的 `create` 在同一 `BEGIN IMMEDIATE` 事务中安装 `bdm_artist_profiles`、`bdm_artist_accounts`、`bdm_artist_by_profile` 并写入首项。每个平台键只有一个所有者；同名档案可以并存。保持 SQLite v7，不改共享迁移、原始来源与文件。拒绝未知版本、关闭外键和不完整或定义不符的扩展。不从历史同名条目猜测账号。
- 单档案至多 64 项绑定和 16 个不同别名，每个名称最多 256 个 UTF-8 字节。作品页最多检查 64 × 65 条成员索引记录，按媒体 ID 合并，无全库载入、缩略图、GPU 推理或新缓存。档案及关系随用户主动登记增长。
- `read_only`：缺少可信写入权限。`account_bound`：查询当前归属，不抢占。`artist_conflict`：重读全部涉及档案后确认，不自动重试。`artist_source_unavailable`：旧集合没有稳定画师键。`artist_schema_mismatch`：停止写入并核实备份和版本，禁止重置版本号。中断后用 lookup/get 核对状态；相同已绑定键重试创建不会产生第二份档案。回退程序即可使用旧功能，**不要删表**，旧程序不展示新绑定，也不维护这些新数据。
- 未接入桌面画师页、头像、封面、私密备注、订阅、外部实名验证、历史绑定审计或按用户备份隔离。X 和本地身份目前没有关联媒体映射。旧下载任务仍按原平台及原集合执行。

## 隔离复验

依赖已缓存，旧二进制从上述基线独立构建；仅使用隔离云环境及合成数据。

```sh
cargo fmt --all -- --check
cargo test --offline --locked -p bdm-infrastructure -p bdm-agent --no-fail-fast -- --test-threads=2
cargo clippy --offline --locked -p bdm-infrastructure -p bdm-agent --all-targets -- -D warnings
cargo build --offline --locked -p bdm-agent
python3 tests/compat/artist_v7.py PATH_TO_OLD_BDM PATH_TO_CANDIDATE_BDM
```

兼容性脚本用旧 CLI 创建临时库并真实导入合成 PNG，新程序登记画师，旧程序读写重开，重新核对原有集合和图片列表，新程序再改名并读回，检查 SQLite 版本、外键和完整性。Rust 测试覆盖真实导入、相同媒体跨集合去重、原图及原始标签字节、分页、过期写入、竞争绑定、批量转移回滚、CLI 和 MCP 权限。没有真实账号、私人图库、在线接口或 Windows 实机测试。
