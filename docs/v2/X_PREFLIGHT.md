# BDM-15 · X 帖子链接离线预检

**交付范围：**链接识别、批量归并、费用情景试算，已接入 CLI 与 MCP 的同一服务。**X 访问、下载与后续使用均为 BLOCKED**，未接入桌面下载按钮。没有新建下载任务或读取 X 凭据的代码路径。不得将一次成功的预检解释为帖子存在、作者身份已确认、允许访问或取得训练许可。

## 离线复现

在现有测试图库执行（不要传令牌、私人链接或真实作品）。先用 `bdm schema download_x_preflight` 查看输入契约，示例 `links.json` 为人工构造的语法样本：

```json
{
  "links": [
    "https://x.com/example/status/123/photo/2?s=20",
    "https://twitter.com/example/status/123/photo/1",
    "https://x.com/i/web/status/456"
  ],
  "post_read_budget_microusd": 9999
}
```

```text
bdm download_x_preflight --catalog ABS_DB --project-root ABS_DIR --library-root ABS_MEDIA_DIR --input links.json
```

MCP 用现有 `bdm_download`，参数为 `{"operation":"download_x_preflight","input":{"links":["https://x.com/i/status/123"]}}`。无须 `--allow-writes`；即使主机已开启写入权限，预检也不会创建任务。未知的授权字段直接拒绝。任务不持久化，失败后更正链接重跑即可。

- `references` 按输入顺序保留三条记录，链接去掉查询和片段，`photo_hint` 分别为 2、1、null。`post_ids` 按首次出现去重为 `["123","456"]`。同一帖不同路径不增加估计读取数，不根据路径用户名认定作者。
- 按核对日的公开单价，若每个不同帖子都返回一次，仅两条帖子读取的情景值是 10,000 微美元，因此显示 `estimate_exceeds_limit`。无额度输入为 `no_limit_provided`，额度覆盖该情景时仍为 `total_cost_unknown`。三种情况下 `access` 均为 `BLOCKED`。估计不是总报价，不包含作者、其他扩展、重试、流量、折扣及账户差异，既不预留额度也不扣费。
- 每批 1 至 100 条，每条最多 2048 字节，仅接受支持的 HTTPS X/Twitter 帖子路径；不展开短链。不允许主机凭据、端口、路径转义、非正数、前导零、溢出 ID、非图片选择器或额外路径。存在非法链接时整批无效，`next.index` 为首个非法项的零基位置，错误不回显原链接。
- 工作集随输入线性增长，最多处理约 200 KiB 的链接正文；去重使用有序集合，无图片、模型、持久缓存或后台任务。沿用现有目录及数据库初始化流程，本功能不迁移数据库、配置或媒体文件。回退时撤销此补丁即可。

## 能力与使用边界（官方资料核对：2026-12-16）

| 项目 | 已核实内容与开放条件 |
|---|---|
| 访问、身份与时间线 | [Post Lookup](https://docs.x.com/x-api/posts/lookup/introduction) 支持按 ID 读取单帖与至多 100 条的批量读取，需获批开发账号、项目、应用和相应凭据。[作者时间线](https://docs.x.com/x-api/posts/timelines/introduction) 可按用户 ID 获取近期帖子并排除回复与转发，不是完整历史。未验证任何账号、受保护内容或真实可用额度。未接入用户名绑定，跨站身份还需遵守[站外匹配限制](https://docs.x.com/developer-terms/policy)。 |
| 帖子、多图和画质 | [X ID 规范](https://docs.x.com/fundamentals/x-ids) 为 64 位无符号整数，传输用字符串，不强转旧图库有符号键，更不能借用 Pixiv 页号编码。[发图帮助](https://help.x.com/en/using-x/posting-gifs-and-pictures)说明单次可选 1 至 4 张。网址序号只是提示；未来仅以 [attachments.media_keys](https://docs.x.com/x-api/fundamentals/expansions) 的顺序关联 [media_key、类型、尺寸及 URL](https://docs.x.com/x-api/fundamentals/data-dictionary)，保留帖子 ID 与媒体键，不以返回对象数组次序猜测。核对 `author_id`、`created_at`、正文及编辑历史，缺项不猜测。直链不保证未压缩原图，禁止由预览图或修改 URL 推断原画质。 |
| 预算与恢复 | [公开价格](https://docs.x.com/x-api/getting-started/pricing)按用量扣预购额度，普通帖子读取标价 0.005 美元/资源，用户读取 0.010 美元/资源。上线前须重新验证实际价格、单独授权并预留最坏费用，未知价格拒绝。遵守[端点限流](https://docs.x.com/x-api/fundamentals/rate-limits)，401/403 暂停复核授权，429 依重置时间有限退避；恢复以稳定 ID 和已核实的媒体键为准，不盲目重放计费操作。真实请求、限流及断点恢复未验证。 |
| 本地保存 | [开发者政策](https://docs.x.com/developer-terms/policy)要求离线内容跟随平台更新和移除，适用请求须遵守 24 小时等时限。现有长期离线图库尚不能保证这些条件，不能直接保存。需先解决合规变更、撤回及副本管理，不能借此删除独立取得的用户原件。 |
| 训练 | [开发者协议](https://docs.x.com/developer-terms/agreement)明确禁止用 X API 或 X 内容训练、微调基础或前沿模型。其他训练（含特定 LoRA）不能从 API 可读性推定获准；本路径全部阻断。 |
| 图片外发 | [协议的第三方访问限制](https://docs.x.com/developer-terms/agreement)下，不能因能访问就对外部 Agent、标注服务或模型开放图文。须单独核实平台许可、创作者权利、目的地和用户授权。 |
| 魔搭备份 | 同样不推定第三方云端备份获准。即使是私有库，也需覆盖数据库字段、原件、衍生物及所有备份副本的治理，不只过滤图片。未接入。 |
| 再分发 | [开发者政策的再分发条款](https://docs.x.com/developer-terms/policy)一般限制为特定 ID 并有数量限制及条件性例外，不等于可分发图片训练集。跨来源相同哈希不能解除来源限制。 |

本批没有给旧版 `SourceProvider`、`DownloadSource` 或 SQLite 新增可持久化的 X 图源；不会由自动图源回退至另一平台。此边界**只覆盖本预检**，不是对用户手动导入的未知来源图片作授权判断。日后若新增真实接入，身份、来源和用途限制须先贯通入库、编辑、导出、模型外发和备份路径；不得仅将此处的状态字段改为允许。

## 自动化验证

```sh
cargo fmt --all -- --check
cargo test --locked --offline -p bdm-infrastructure --lib providers::x::
cargo test --locked --offline -p bdm-infrastructure --lib agent::x_preflight::tests
cargo test --locked --offline -p bdm-agent --test cli
```

需已缓存依赖。用合成链接验证 URL 边界、超出有符号范围的字符串 ID、重复多图、预算不足与高限额、拒绝伪授权以及真实测试库队列计数不变；CLI 子进程与 stdio MCP 均调用真实服务。没有请求 X API、下载图片、使用生产图库、调用付费服务或验证 Windows 桌面端。
