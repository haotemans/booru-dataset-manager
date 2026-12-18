# BDM NEXT V6 · 集成与验收进度

本页固定记录 V6 集成提交 `0abfe4fc0e4b592c49c859a96636f42d95a6f86b` 的阶段快照。开工时 6.3 未能启动，按授权改用 GPT-6.2 Astra（`ultra`）；14 个独立岗位均已启动，最多六路同时运行，不等于 14 项均已验收。继承与复验方法见 [HANDOFF](HANDOFF.md)。

## 已集成，未合入 main

- [#133](https://github.com/haotemans/booru-dataset-manager/pull/133) 固定同一候选 SHA 的按需两小时压测入口；入口已合入，不代表 V6 已跑完两小时。
- [#136](https://github.com/haotemans/booru-dataset-manager/pull/136) 旧库迁移前按卷预留 SQLite 回滚副本空间；不代表双物理卷 Windows 移动托管已验证。
- [集成 CI 50227228095](https://github.com/haotemans/booru-dataset-manager/actions/runs/50227228095) 的 Windows 构建与托管 GUI 冒烟已有成功记录：[正式包 17196102294](https://github.com/haotemans/booru-dataset-manager/actions/runs/50227228095/artifacts/17196102294)、[GUI 证据 17196840519](https://github.com/haotemans/booru-dataset-manager/actions/runs/50227228095/artifacts/17196840519)。不能替代同一冻结候选三次完整 CI、交互验收或真实桌面验收。

## 草稿及证据

功能与修复仍分开审查：[CLI 交接 #134](https://github.com/haotemans/booru-dataset-manager/pull/134)、[编辑草稿 #135](https://github.com/haotemans/booru-dataset-manager/pull/135)、[私人词典 #137](https://github.com/haotemans/booru-dataset-manager/pull/137)、[图库导航 #138](https://github.com/haotemans/booru-dataset-manager/pull/138)、[角色变体 #139](https://github.com/haotemans/booru-dataset-manager/pull/139)、[个人筛选预设 #140](https://github.com/haotemans/booru-dataset-manager/pull/140)、[增量导出索引 #141](https://github.com/haotemans/booru-dataset-manager/pull/141)、[缩略图内存 #142](https://github.com/haotemans/booru-dataset-manager/pull/142)。以各 PR 最新 CI 和复审为准，不能作为已交付功能。

[Windows 来源原图临时预览 #132](https://github.com/haotemans/booru-dataset-manager/pull/132) 仍为草稿。首版 [50224084261](https://github.com/haotemans/booru-dataset-manager/actions/runs/50224084261) 的常规 CI 已通过；与当前基线组合后的 `3ea85ce` 对应 [50227286759](https://github.com/haotemans/booru-dataset-manager/actions/runs/50227286759)，完整 Windows 检查在本次核查时尚未结束。未通过人手操作验证真实来源取图及编辑器内预览，不计入正式交付。

独立证据改动也未合入：[逐轮事件核验 #143](https://github.com/haotemans/booru-dataset-manager/pull/143) 加强压测证据，不是通过记录；[下载后用正式 CLI 复验 #144](https://github.com/haotemans/booru-dataset-manager/pull/144) 的 [Windows 合成图库步骤](https://github.com/haotemans/booru-dataset-manager/actions/runs/50226936804/job/154907589582) 已成功，仅验证复制式导入、跨进程回读及合成原件不变，不验证 Windows 移动、提示词或完整 GUI。

## 目前阻塞

- **独立并发验收 BLOCKED。** 10 个 MCP 进程、1000 项离线任务，第一次在 `work_claim` 返回 `tool_failed`；第二次诊断运行在 `work_annotate` 报 `database_busy`。两次均未完成，不认定为同一根因。修复后需在精确候选上复跑。
- **2048² 正式入库、Windows 移动托管 BLOCKED。** 既有尺寸预检、临时缩放或复制导入都不等于正式 2048² 母版写入，也不证明同卷／跨卷移交及断电恢复已通过。
- **Windows 实机 BLOCKED。** 托管 Release 冒烟只记录合成窗口和截图，不证明普通图库→编辑→返回、实体 GPU、DPI 切换或微软拼音可用。Debug 证据也不顶替 Release。
- **V6 两小时验收未完成。** V5 有两次独立的 Linux 合成长测：旧候选 `39530e1` 的 [50128710424](https://github.com/haotemans/booru-dataset-manager/actions/runs/50128710424)，和 `3f9474f` 的 [50209691360](https://github.com/haotemans/booru-dataset-manager/actions/runs/50209691360) 第 1 次尝试。后者的 [原始证据 17195371190](https://github.com/haotemans/booru-dataset-manager/actions/runs/50209691360/artifacts/17195371190) 复核为连续 7200.00050107 秒、720 项任务及裁剪、180 次导出共 720 张，SQLite 完整性和外键检查通过，终态无遗留租约。两次都不是 V6 冻结候选证据。

没有冻结候选或全部 P0 验收证据，暂不建议合入 main。
