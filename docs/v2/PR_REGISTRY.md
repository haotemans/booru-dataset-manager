# PR 登记

仅登记真实远程 PR 和 SHA；#29/#30 是既有项目草稿，独立保留，不是本次开发 PR。不拿已创建但未测试的草稿冒充已完成。

## 首批工程快照 · 2026-12-16 14:11（UTC+8）

负责人：60。取证范围 [#31](https://github.com/haotemans/booru-dataset-manager/pull/31) 至 [#43](https://github.com/haotemans/booru-dataset-manager/pull/43)。已按每个 PR 头完整 SHA 查询对应 pull_request 运行和最新作业列表；下表计数为成功作业数/返回作业数，不是功能通过率。本次 13 项有 3 项合入工程分支、10 项仍为草稿。GitHub 提交式 Review 查询均为空，表内独立审查是工程复核，不是平台 APPROVED。旧草稿 #27–#30 不计入本轮，禁止改投、覆盖或关闭。

| PR | 来源 → 目标 | 取证时头提交 | CI 作业 | 已知审查与依赖 |
|---|---|---|---|---|
| [#31](https://github.com/haotemans/booru-dataset-manager/pull/31) | `feature/bdm-00-cloud-development-policy` → `integration/qa` | `b159c5bc489d4428e29c29688a26424b35d75a94` | [49730180733](https://github.com/haotemans/booru-dataset-manager/actions/runs/49730180733) 4/4 通过 | 已合入工程分支。仅工程规范；59 独立核对。 |
| [#32](https://github.com/haotemans/booru-dataset-manager/pull/32) | `feature/bdm-61-integration-ledger` → `integration/bdm-v2` | `6ae863f7e2fffbd0d3be7fe743584a76664b6283` | [49730248663](https://github.com/haotemans/booru-dataset-manager/actions/runs/49730248663) 4/4 通过 | 已合入工程分支。仅阶段台账；59 独立核对。 |
| [#33](https://github.com/haotemans/booru-dataset-manager/pull/33) | `feature/bdm-59-branch-registry` → `integration/qa` | `2f6b813336c7f5526d1adab365d77bc7a7e13044` | [49730858509](https://github.com/haotemans/booru-dataset-manager/actions/runs/49730858509) 4/4 通过 | 草稿。60 已核对；候选必须沿 #34 后的 qa 复测。 |
| [#34](https://github.com/haotemans/booru-dataset-manager/pull/34) | `feature/bdm-62-cloud-ci` → `integration/qa` | `80952d3571f15435cb659d2b80f065a943c7d752` | [49730866505](https://github.com/haotemans/booru-dataset-manager/actions/runs/49730866505) 4/4 通过 | 已合入工程分支。60 已核对；产物仅证明此 PR 的 Windows 打包回读。 |
| [#35](https://github.com/haotemans/booru-dataset-manager/pull/35) | `feature/bdm-02-database` → `integration/core` | `eaa63f76719cc0fdbd752c0d53eb1b4736c7eca4` | [49731871412](https://github.com/haotemans/booru-dataset-manager/actions/runs/49731871412) 3/4 进行中 | 草稿。51 找到无版本用户库误升级；新头含修正，须按修正版复验。 |
| [#36](https://github.com/haotemans/booru-dataset-manager/pull/36) | `feature/bdm-01-architecture` → `integration/core` | `2200b4ceaa7d3534d4672498c06b3f91b59a2cc4` | [49730995443](https://github.com/haotemans/booru-dataset-manager/actions/runs/49730995443) 4/4 通过 | 草稿。与 #37 同触及 Agent 公共入口，检查冲突和范围回归。 |
| [#37](https://github.com/haotemans/booru-dataset-manager/pull/37) | `feature/bdm-04-contracts` → `integration/core` | `5269a5e22c46403badc1852dac882bc8603673b2` | [49731692861](https://github.com/haotemans/booru-dataset-manager/actions/runs/49731692861) 4/4 通过 | 草稿。复核单次外发授权；不可将宿主 API 当作完整 GUI 授权。 |
| [#38](https://github.com/haotemans/booru-dataset-manager/pull/38) | `feature/bdm-06-deletion-protection` → `integration/backend` | `6a8118a7a1bef589cca6913f7c3aad207240084b` | [49732425216](https://github.com/haotemans/booru-dataset-manager/actions/runs/49732425216) 1/4 进行中 | 草稿。CHANGES_REQUESTED。见 #43，原件及侧车保护仍阻断。 |
| [#39](https://github.com/haotemans/booru-dataset-manager/pull/39) | `feature/bdm-51-migration-fixtures` → `integration/qa` | `85438a5cc350ff977c6b373b017e7f78454a712a` | [49731760074](https://github.com/haotemans/booru-dataset-manager/actions/runs/49731760074) 4/4 通过 | 草稿。与 #35 组合复跑，多线程旧库升级；不代替业务验收。 |
| [#40](https://github.com/haotemans/booru-dataset-manager/pull/40) | `feature/bdm-41-agent-control` → `integration/agents` | `e6f76f4d7b6df19dec73fc1e2079166d350569b3` | [49731944688](https://github.com/haotemans/booru-dataset-manager/actions/runs/49731944688) 4/4 通过 | 草稿。需核实后台退出、重连及跨进程独占。 |
| [#41](https://github.com/haotemans/booru-dataset-manager/pull/41) | `feature/bdm-27-design-system` → `integration/frontend` | `26deb24139fdb817b0da9fbd395f68be447f8983` | [49731990701](https://github.com/haotemans/booru-dataset-manager/actions/runs/49731990701) 3/4 进行中 | 草稿。需真程序截图及交互验收，Windows GUI 未验证。 |
| [#42](https://github.com/haotemans/booru-dataset-manager/pull/42) | `feature/bdm-03-media-identity` → `integration/core` | `211e203da6ef3f3459ac5dfcb79a5c48c4cd51a1` | [49732096838](https://github.com/haotemans/booru-dataset-manager/actions/runs/49732096838) 3/4 进行中 | 草稿。与 #35 迁移、#38 删除保护交叉复验。 |
| [#43](https://github.com/haotemans/booru-dataset-manager/pull/43) | `feature/bdm-58-data-safety-review` → `integration/qa` | `3474246b1d2e38cae2fe7e856f0cf8226f7ef043` | [49732188798](https://github.com/haotemans/booru-dataset-manager/actions/runs/49732188798) 3/4 进行中 | 草稿。独立审查 #38 的首个头，不代表新头审核通过。 |

### 合并、回退与证据边界

- #31 的 qa 合并提交 `f82ba145ad9a82f349114098477ecafdeefa3b81`；#32 的总集成合并提交 `e70cacb49f734b746cff1ee69fc45dbdb8f320e4`；#34 的 qa 合并提交 `18efc0955326a65250279a8adcf913f5c5092b68`。均非 main 合并，未发布正式版本。#32 由主代理先行建立，不作为 61 岗已完成的证据。
- #33 和 #34 的 PR 快照都曾显示旧基底 `a04bb332`。在上述 #34 实际 qa 合并提交上试合 #33，树为 `dcc7371e436f437d5e8c3c4c7cd78c1eb27ef853`，两组离线测试合计 22/22。后续基底或头变更应重新验树、重跑测试，不能以旧 PR 的通过状态替代。#34 的 [Windows 双程序包](https://github.com/haotemans/booru-dataset-manager/actions/runs/49730866505/artifacts/16968226676) 在 CI 内下载并验证，不能当作最终 V2 产物或桌面实机验证。
- #35 的旧头 `b543875e503e8503b0db877f3c0f07e478e0d2c6` 误把 SQLiteData 等合法用户表当作空库；新头应拒绝该库并逐字节保留。#37 的旧头 `d39b17c22734543135c9c8b00300cfe405456db9` 不含后续外发授权收紧；两项均不能用旧结果抵扣新头复测。
- #38 的旧头 `4bcafa116356a8fa68073be2a7b6250a6090bc69` [CI 全绿](https://github.com/haotemans/booru-dataset-manager/actions/runs/49731161448) 但 #43 的五项额外合成场景有四项失败。后续头已处理其中两项；仍需保护外改文本和数据库提交失败时的原件，五项同树独立复验前不放行。此记录仅指合成测试，不表示用户图库发生损失。
- 每次更新先核对源分支和目标分支的远端头、PR 元数据及实际 Git 对象。草稿正文中历史 SHA 不一定等于当前头；补齐最新 SHA、CI 链接、差异文件、回退与独立审查后再考虑工程合并。新提交使对应旧审查失效。无论分支守卫或 CI 是否成功，均不得由此推断对 main 的合并授权。

### 14:16 CST 补记

- #33 经独立复验后合入 integration/qa，合并提交 `b78c6712fb22ff836ce8dbb5bcf49b5363068aa7`；#34 合入后 QA 推送 [49732126758](https://github.com/haotemans/booru-dataset-manager/actions/runs/49732126758) 通过。本轮不合入 main。
- [#44](https://github.com/haotemans/booru-dataset-manager/pull/44)：当前 SHA `877c78eb44d206f11fd5514689ac5c39d77211ce`；工程草稿，非最终产品验收。
- [#45](https://github.com/haotemans/booru-dataset-manager/pull/45)：当前 SHA `b50514f126eb1e6bcebab8d9024dee2c19ccdbed`；工程草稿，非最终产品验收。
- [#46](https://github.com/haotemans/booru-dataset-manager/pull/46)：当前 SHA `8c69e9d4973b3c140538596fc25aee2683608caf`；工程草稿，非最终产品验收。
- [#47](https://github.com/haotemans/booru-dataset-manager/pull/47)：当前 SHA `656dd62a53735ab7bc05e2f87b215d10958d3421`；工程草稿，非最终产品验收。
- #45 仍需拒绝旧日志恢复时的损坏归档原件；旧导出的硬链复用和断点恢复已另立 P0。
