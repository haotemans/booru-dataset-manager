# BDM-61：首批核心模块的集成检查

## 检查对象

这里验证的是临时合成候选树，**不是已经合入的团队分支，也不是 Windows 交付包**。本次 QA 提交基于 `a04bb3328447240d04526cf09120cf06c6d239c6`，只含本报告和独立脚本。它不修改生产代码、数据库迁移、运行时依赖或默认 CI 门槛。

按下列顺序合成候选。下表为云端检出时的 Git 对象，远程提交可能因作者与提交信息不同而有不同 SHA；应逐项比对树对象，不能凭分支名认定版本相同。

| 顺序 | 岗位 | 本次检出的提交 | 对应树 |
|---|---|---|---|
| 1 | 02 数据库 | `31ebd61f916567735dfcf49c5b789cdcb8ed4163` | `2cbac817d07d297ea26e6d3c98e8b90566634eb8` |
| 2 | 01 作用域 | `7d72f7924274a8be9652dc9e98aff17393b67bab` | `7897e0d3c93723cf879952c0e7ff70899dadb79f` |
| 3 | 04 契约 | `ccfdf3e5b375b5d42c285d5192413daab1db5732` | `6752590bef8c3e9bcf199674684b4a550e1d64dd` |
| 4 | 03 媒体身份 | `13ada1029840a37cce4ea5fb42fda13184435ff1` | `5e1a61ce4d3ba3ffb240ac8eb1b92be972276a1c` |

- 合成本地提交：`938335bd3aba3ed5c2e4949046ac3ec76aa4a796`，树 `a903e7f844fa972dcc226dc19350c1b700fee830`。
- 01 和 04 在 `crates/infrastructure/src/agent/tools.rs` 仅有一处文本冲突。保留 04 的 `pub(super) fn guidance_error`、静态错误码和信息类型，以及 `super::contract::feedback(code, message, Some(next))`；保留 01 的 `collection_scope` 接线。不要整文件选取任意一侧。
- 02 和 03 的变更与上述组合自动合并。没有引入 06 的删除逻辑候选。
- 这是一次合成验证，不批准任何独立 PR，也没有合并 main。新提交产生后要基于新树重验。

## 执行方法

在已具备这四组能力的候选工作树内执行下列命令。使用独立、干净的 target 目录，禁止复用另一份源码正在写入或曾写入的同名二进制。脚本是集成后的显式门槛，不在尚未具备这些接口的旧基线或默认测试发现器里挂载。

```sh
cargo fmt --all -- --check
cargo test --locked --offline -p bdm-domain -p bdm-infrastructure -p bdm-agent --no-fail-fast -- --test-threads=2
cargo clippy --all-targets --locked --offline -p bdm-domain -p bdm-infrastructure -p bdm-agent -- -D warnings
cargo build --locked --offline -p bdm-agent
python3 -B scripts/bdm_core_smoke.py target/debug/bdm
```

也可以从 QA 检出目录运行脚本，把最后的参数替换为另一份可信候选构建的绝对路径；Windows 例：`python -B scripts/bdm_core_smoke.py C:\BDM-Candidate\bdm.exe`。不要传入生产图库或用户配置。脚本只接受一个可执行文件路径，自建临时根目录，生成两份同内容测试 PNG 和两个独立的 SQLite 场景；不调用下载、推理、外发和删除工具。未向子进程传递用户凭据。脚本打印被测可执行文件的 SHA-256，失败返回非零；需另外核对实际构建时的 Git SHA、平台和 CI 记录。该哈希只用于识别本次输入，不代表跨平台可复现二进制。

| 检查 | 实际入口与预期 |
|---|---|
| v0 拒绝 | 创建合法但不属于 BDM 的 `SQLiteData` 表，再调用 `bdm init`。必须返回拒绝，数据库哈希不变。 |
| 单份原图 | 新建空库，用两个含中文和空格的文件名分别调用 `import_local`。第二次只增加集合关联；托管 PNG 与原始字节一致。 |
| 作用域 | 两个集合均只列出同一条媒体；显式 null 集合 ID 拒绝，不回落至全库。 |
| 预览与写入 | 两集合成员相同，预览摘要仍不同。使用 A 的摘要向 B 提交必须报 `plan_changed`；只读进程写入报 `permission_denied`，两次均不登记任务。 |
| 跨进程回放 | 两次启动独立进程提交同一请求，第二次只返回原任务 ID。最终只有一张图、两条成员关系、一项任务和一项工作记录。 |
| 一致性 | 只读检查没有虚构图源或遗留导入意图，外键和快速完整性检查通过，原图哈希不变。 |

## 本轮结果

云端 Linux x86_64，Rust/Cargo 1.100.1，Python 3.12.16；非增量 debug，`CARGO_PROFILE_DEV_DEBUG=0`，编译并行度 2。不是 Windows 实机或性能测量。

- 格式、三包全目标 Clippy 均通过。三包测试共 **252 通过、0 失败、7 项原有忽略**：Domain 28、Infrastructure 217 加公开迁移回归 1、CLI 6。忽略项为在线图源 3、外部合成素材 1、长笔刷基准 1、真实 LaMa 1、真实 DINOv3 1；均不计通过。
- 旧基线对照二进制 `b77f420458540c3e21584019880b40a11e7c5d655c4d673aa104cb200dbe864a` 在第一项失败：`init: exit 0, expected 2`。这是隔离合成库，后续场景在该轮未执行。
- 合成候选二进制 `2b991f8007191add83cff7902a4f33b0c67bc2d070b267487fff2e53c3220fec` 首次及重新构建后均通过，脚本结果为 originals=1、collections=2、media=1、jobs=1、work=1。清理后另行复测 3 条集合场景及 1 条未编号库回归，均通过，不重复累计。
- 特别记录：负对照后在同一个 target 上切回候选，Cargo 的快速构建曾保留旧二进制，脚本再次发现 v0 检查失败。清理该隔离 target 的六个工作区包并重新构建后，哈希才与首次候选吻合。因此不同树的写入目录必须隔离，不能只看构建命令退出码。

## 未覆盖和回退

- 不覆盖 Windows 启动、桌面截图、真实图源、授权上传、模型推理、跨卷事务、人工删除保护或最终集成分支 CI。当前单次授权不代表全局权限已完成。
- 需继续复核 `agent/jobs.rs` 提交预览与写事务间的成员变更，以及外发授权与来源元数据完整性的联动。
- 本 QA 变更可单独撤销，不涉及任何产品数据库写回。异常退出若留下测试目录，仅检查临时目录中本次运行创建的内容；不要清理用户路径。
