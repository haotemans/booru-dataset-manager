# BDM NEXT V5 工程进度与交接

## 基线

- 主分支：`0df3764650ff3812436629d642c99894d9a1c6fc`。
- V4 集成树：`465a40bf9282097e56752b4b4f20fc144ffdcef7` / `af5e97342b4739c946ef34ef5b0ee6995768a702`。从此树新建 `integration/bdm-v5`，未改 main。
- #105 仍未合并；#98 和 #106 是独立历史证据，不向 V4 推送、不重启旧工作流。#107 继承 #106 的有效诊断。
- [V4 对账](../v4/PROGRESS.md) · [原有 Agent 协议](../agent-control-plane.md) · [训练配方](../data/DATASET_RECIPE_V1.md)。不重复建设旧能力。

## 已验证基线和发布门槛

| 项目 | 目前证据 | 缺口 / 下一步 |
|---|---|---|
| Windows 历史问题 | #105 一次成功运行与失败日志并存。失败涉及 watch 错误帧、宿主管道超时、桌面导出/导入。 | 原断言不降级；合入经审查的修复后，同一冻结候选的 Windows 完整 CI 连续三次通过。 |
| 两小时历史运行 | 旧 #98 一次在约 991 秒导出无最终清单；另一次在约 501 秒 work_finish 失败。不能将两次相加或推断同根因。 | #107 的严检候选与 #108 的可复核通道必须先合并。单次 7200 秒需要完整终态；短测仅证明工具链。 |
| 用户数据安全 | 核对原图移动、备份及替换入口：旧 MCP 复制保源仍须保留；Windows 移动没有按 Linux 实现推定通过。 | 未核对用户真实数据前只用合成夹具。禁止覆盖历史母版、未获授权清源或外发。 |
| 物理 Windows | 以前版本的 Windows runner 截图与产物不是 V5 实机证据。 | 对齐最终包 Commit、运行与尝试 ID、Artifact、SHA-256；另验 DPI、中文输入、任务栏及 Explorer。 |
| 模型、图源、云端 | 公共契约与合成测试不代表真实服务可用。 | 未授权的调用、付费、图库外发保持停用。 |

## 首轮交付

| PR | 证据 | 状态 |
|---|---|---|
| [#107](https://github.com/haotemans/booru-dataset-manager/pull/107) | 细分父/子回执及首次/重放，验证分片、图文哈希及完整 SQLite 校验；独立复跑 5 项。 | 草稿，短测，不是两小时 PASS。 |
| [#108](https://github.com/haotemans/booru-dataset-manager/pull/108) | 冻结 SHA 的按需长测通道及可复核证据，保留五项原有 CI；29 项离线验证、独立复跑 11 项。 | 草稿，依赖 #107。 |

## 14 个岗位登记

首波实际使用 `gpt-6.2-astra / ultra`，总并发最多 6 个独立子代理。下表仅为记录，不将启动计为完成。

| 岗位 | 当前状态 |
|---|---|
| 01 品牌与 UI | 已定位构建 SHA 陈旧；已实现候选，等待独立复验修正。 |
| 02 图库与编辑 | 排队。 |
| 03 存储母版 | 开工，先防错误来源恢复及误导性备份提示。 |
| 04 自动化与人机协同 | 排队，保留现有 Pipeline 与 Skill。 |
| 05 标签与多语标注 | 排队。 |
| 06 数据集与资源 | 排队。 |
| 07 Agent 并发调试 | 开工，已拿到可复现的数据库锁和宿主截止问题。 |
| 08 文件与 SQLite 调试 | 开工，核对 Windows 原始日志和磁盘预算。 |
| 09 桌面性能 | 已定位过期预览仍解码，局部修复待证据复审。 |
| 10 Windows 独立验收 | 排队，未实机完成。 |
| 11 数据独立验收 | 排队。 |
| 12 系统独立验收 | 排队，未完成连续两小时验收。 |
| 13 独立审查 | 已复审 #107、#108 的范围和非通过边界。 |
| 14 集成与交付 | 已建立 V5 基线证据和 #108 候选。 |

后续先检查当前远端及草稿，核对 SHA、差异、实测与审查再合入 V5。不同候选和旧产物不得混算。当前不能推荐合入 main 或在生产图库使用。

## 第二轮进展和首轮负载结果

14 路岗位已经分别实际接单，模型均为 Astra 6.2 Ultra，按最多 6 路并发滚动，未将启动计为验收。

| PR | 增量状态 |
|---|---|
| [#109](https://github.com/haotemans/booru-dataset-manager/pull/109) | A01 桌面构建 SHA 修复，Git/Cargo 合成 4/4，Windows 实机待验。 |
| [#111](https://github.com/haotemans/booru-dataset-manager/pull/111) | A09 过期预览 8 次解码减至 1 次，独立复核；worker 时间非 GUI 帧时间。 |
| [#112](https://github.com/haotemans/booru-dataset-manager/pull/112) | A07 观察器、MCP 页与宿主截止修复，复现 SQLite 忙被错误标为普通存储错误；未知 Schema 继续拒绝。读路径修复不代表审核写失败已修。 |
| [#113](https://github.com/haotemans/booru-dataset-manager/pull/113) | A03 原图 SHA 和确认身份防线，12/12 Linux；独立审查要求保留同图未提交草稿，补丁依赖 #114，组合 6/6 尚未合并。 |
| [#114](https://github.com/haotemans/booru-dataset-manager/pull/114) | A02 编辑草稿确认与 Ctrl 多选。首次整包因只读存储失败，使用合成可写 HOME 的同树复跑 200 项通过、6 项既有跳过。 |
| [#115](https://github.com/haotemans/booru-dataset-manager/pull/115) | A10 两份实际 Windows 包逐字节 PE 图标验证；1024×768 100% 托管 runner 截图不是实体 Windows 高 DPI、输入法或 shell。 |
| [#116](https://github.com/haotemans/booru-dataset-manager/pull/116) | A08 过期卷账本发布保护、桌面繁忙后显式重预检；Linux 真实跨文件系统 4/4、合成桌面 196 项通过、6 项既有跳过。不能结案 Windows 历史失败。 |
| [#117](https://github.com/haotemans/booru-dataset-manager/pull/117) | A04 可复用 JSON 配方预检和任务绑定；本地 CLI/MCP 互通，无图像外发。Windows 待验。 |

**两小时门槛未通过。** [首轮原始回执](evidence/soak-01.jsonl) 来自 `bf3cfeeae17a6d9b437e74c6c86fc88a29429304`（树 `956569dc97790699390217daf340a16de24aaf37`，Linux Python 3.12.16，二进制 SHA-256 `281a11bbadb8732b8d8b82cdc0a1b16633200925bbabd439126787dd604f390d`）。命令 `python3 scripts/bdm_mixed_soak.py --bdm <合成验收用 CLI> --seconds 7200 --interval 10 --export-every 4`。在 532.0487 秒、第 54 轮 `work_assess` 返回 `database_busy`，之前 53 次裁剪、13 批导出（52 张）。进程返回 1；守护进程 -9 为验收工具清理所致，不能认定守护进程自身崩溃。未生成成功终态，因此不报告完整性或恢复通过。不使用硬重试掩盖可能已发生的写入。

以上是工程中间版，不是最终候选。不得据此合并 main。

## 集成核查 · 2026-12-18 02:51（UTC+8）

- `integration/bdm-v5` 推进到 `b76009f0d2ba04681b81fe96241db2ad06c0e1a4`；仅合并 V5。自基线起已合入 #107/#108/#109/#111/#114/#116/#117/#122/#112/#118/#125/#113/#123，未触碰 main。
- #125 Windows 并发夹具以释放信号而非独立供应商倒计时同步，保留真实去重、来源和一致性断言，[CI](https://github.com/haotemans/booru-dataset-manager/actions/runs/50122233912)。#113 核对远端原图身份并保护当前编辑状态，[CI](https://github.com/haotemans/booru-dataset-manager/actions/runs/50128125034)。#123 是只读配方预览，不启动任务，[CI](https://github.com/haotemans/booru-dataset-manager/actions/runs/50128137765)。
- 先前集成提交 `a92891e` 的 Linux Workspace：796 通过，0 失败，28 跳过。既不是最新提交的证明，也不是物理 Windows 验收。
- 第二次诊断 `55e1691`：最后记录 2661.4219 秒、266 次裁剪、66 批导出；进程已不存在，无退出码/终态验证。结果为中断，不推测中断原因，不累计时长，不标通过。
- 已迁移至 [GitHub Actions 诊断 50128710424](https://github.com/haotemans/booru-dataset-manager/actions/runs/50128710424)，绑定 `39530e16efc07b8750d7dff1a395cd3997abeea8`，7200 秒作业运行中。它不是最终冻结候选；最终须顺序核验 Windows 三连、实际 Windows 包和独立长测证据。
- #115/#119/#120/#121 同步集成基线后正在验证精确新提交。#124 仅隔离合成试验，禁止合入或判作训练母版正式功能。

## 第二批集成核查 · 2026-12-18 03:06（UTC+8）

- V5 集成推进至 `98f9c41e708993260b38b3546fed6011ec584e85`，合入 #119（配方预检可选展示桶分布）、#121（人工确认的私人视觉词及外发隔离）、#115（Windows PE 图标验收工具）、#120（独立千项并发证据）。逐个核对最新提交的五个常规作业均成功：[119](https://github.com/haotemans/booru-dataset-manager/actions/runs/50128405365)、[121](https://github.com/haotemans/booru-dataset-manager/actions/runs/50128285841)、[115](https://github.com/haotemans/booru-dataset-manager/actions/runs/50128579136)、[120](https://github.com/haotemans/booru-dataset-manager/actions/runs/50128147233)。另有长测作业例行跳过，不计验证通过。main 未动。
- 诊断运行 [50128710424](https://github.com/haotemans/booru-dataset-manager/actions/runs/50128710424) 的 Windows 工作区、打包和托管窗口均成功；长测仍运行。这是 `39530e1`，不挪作最新集成提交或实机 Windows 证据。
- `#124` 尚未合入。其隔离试验的 [旧树 Windows 检查](https://github.com/haotemans/booru-dataset-manager/actions/runs/50121387497/job/154544408514) 有一条并发 `work_finish` 回执返回 `recovery_required`；不可推定是缩图引起，也不能视为新集成复现。长期母版策略仍缺正式入口、格式保真和实际 Windows 文件语义验证，不标 P0 通过。

## Windows 集成包复验 · 2026-12-18 03:32（UTC+8）

- [Rust CI 推送运行 50134098641](https://github.com/haotemans/booru-dataset-manager/actions/runs/50134098641)，第 1 次尝试，已核对分支 `integration/bdm-v5`、提交 `98f9c41e708993260b38b3546fed6011ec584e85`。完整 Windows/Linux 常规检查、正式编译及托管 GUI 作业均成功。对应 Windows 作业重新下载上传包、在干净目录校验、启动 CLI，并通过 Python 3.12/3.15 离线批次传输测试；本运行长测作业按规则跳过。
- [Windows x64 便携包 17154356240](https://github.com/haotemans/booru-dataset-manager/actions/runs/50134098641/artifacts/17154356240) 独立下载、解包核对 BUILD.json 及全部文件校验清单。外层 ZIP SHA-256：`b542d01b724c642eb8a6c4740f50295d6186a8cf65c7d52701035d4a651d0f9e`。桌面 EXE：`a9ac49d4cd17de12b777017817b72640caec17e5621a0b6a7b5d91c2b5a72683`；CLI EXE：`70b3bcc6223418f42565dff702193f66c7c9ca29780a6cb467fe25b4dba535d3`。两个 EXE 均为 Windows x64 PE；桌面二进制的六档关联云团图标与该提交品牌资源逐字节一致。
- [Windows 真实进程的合成图库截图 17153369043](https://github.com/haotemans/booru-dataset-manager/actions/runs/50134098641/artifacts/17153369043)：核对截图与桌面 EXE 的哈希和构建身份，DX12 软件渲染，1024×768、100% 缩放。此结果不覆盖实体 GPU、多档 DPI、中文 IME、Explorer/任务栏/Alt+Tab。仅为一次当前集成构建，不是最终冻结 SHA 三连或正式发布。

## 托管连续两小时诊断 · 2026-12-18

- [运行 50128710424，第 1 次尝试](https://github.com/haotemans/booru-dataset-manager/actions/runs/50128710424)，Linux 作业 154569913801；确切诊断提交 `39530e16efc07b8750d7dff1a395cd3997abeea8`，树 `b6e68a7a5bfc4ec607432c41b53ab401dfd9ad4b`。本次不是最新集成 `98f9c41` 的压测，不作为最终冻结候选证据。
- [原始产物 17160628687](https://github.com/haotemans/booru-dataset-manager/actions/runs/50128710424/artifacts/17160628687) 下载后校验外层 ZIP SHA-256 `962481fc7ccb3626660d6850043787f20673ffa827c437055e4d3e735c79bde0`；对照源树复核 Cargo.lock 和三个脚本哈希，以该提交的 verifier 独立复跑，二进制摘要 `53de9c6cfec9883e639e340e55c32d4b69bdcac97c5b762e4fcee014aa0663ab` 匹配运行摘要。
- 单次连续 7200.000548 秒；720 次裁剪、720 个任务验证、180 批导出共 720 张、720 页事件。SQLite quick_check/integrity_check 均为 ok，外键错误 0、残留租约 0，daemon 退出码 0。
- 此合成负载基线：每轮处理 P50 1.563 秒、P95 2.004 秒；daemon RSS 峰值 26,464 KiB、首尾增加 4,552 KiB。不是 Windows、真实模型、生产图库或百万条性能指标。之前失败及中断的两次不计入本次时长。
