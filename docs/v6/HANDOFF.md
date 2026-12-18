# V6 开工基线与候选复验

V6 从 `integration/bdm-v5` 的 `1351bb444fd7956572ecacfc25f95f046b4102a7` 开发，不从 `main` 重建。该树是 `8154209558aa76d2823af51f8a7ec9d50d671d31`。核查时 `main` 为 `0df3764650ff3812436629d642c99894d9a1c6fc`，V4 集成为 `465a40bf9282097e56752b4b4f20fc144ffdcef7`。**尚无 V6 冻结候选或发布验收。** 已从该 SHA 建立 `integration/bdm-v6`；[基线 CI](https://github.com/haotemans/booru-dataset-manager/actions/runs/50222344650) 不代表本轮新增代码。

| V5 PR | 核查头 | V6 如何继承 |
|---|---|---|
| [#110](https://github.com/haotemans/booru-dataset-manager/pull/110) | `3e14eb8` | 草稿，保留历史证据，不照搬旧状态。 |
| [#124](https://github.com/haotemans/booru-dataset-manager/pull/124) | `80fee39` | 草稿，试验不能替代授权、可恢复的生产发布。 |
| [#129](https://github.com/haotemans/booru-dataset-manager/pull/129) | `01e9fe4` | 草稿，受限 PNG 临时样本；不是 Windows 正式入库。 |
| [#130](https://github.com/haotemans/booru-dataset-manager/pull/130) | `ef2f815` | 草稿，保留 Debug 预检与取消证据；不可计作 Release 流程。 |
| [#131](https://github.com/haotemans/booru-dataset-manager/pull/131) | `73edb37` | 已合入上述 V5 基线，不重做；Linux 部分来源的临时预览不等于 Windows/Pixiv 可用。 |

## 仅对冻结候选运行压测

冻结已审查的 V6 完整 SHA，创建同提交分支 `validation/bdm-v6-soak/<40位SHA>`。从该引用手动派发一次 **Rust CI**；普通 push 或 PR 不启动两小时压测。保留 V5 独立入口。两套入口均校验分支后缀、事件 SHA 与实际 checkout 相符，再构建该提交的 CLI 并运行。

V6 证据包为 `bdm-v6-soak-7200-<sha>-<run_id>-<attempt>`。下载核对 Artifact ID、ZIP 摘要、`provenance.txt`、二进制与脚本摘要；用该提交的 `scripts/bdm_verify_mixed_soak.py` 按 [现有步骤](../v5/CI_ACCEPTANCE.md) 复验单次 7200 秒、有效导出、数据库及终态。守护进程不中断的 Linux 合成负载与另测的中断接力须分开记。

Windows 沿用同一工作流打包、回读和实际 Release EXE 冒烟；三次完整运行必须逐次完成，逐次核对精确 SHA、run、attempt、包和日志。普通托管窗口截图不证明完整鼠键操作、真实桌面 DPI、中文输入法或 Windows 跨卷移动。V4/V5 历史压测和旧包均不计 V6 最终验收。

## Windows 正式包：分开记录 CLI 与桌面证据

`build-windows` 的合成图库检查在下载并校验同一正式包后运行 `python -B scripts/bdm_windows_package.py verify-gallery-cli`。它从空临时目录生成两张字节相同的图片，用随包 `bdm.exe` 做复制式导入，再从新进程回读两个收藏、同一个数据库媒体 ID 和一份受管原件。检查完成时两份合成源文件和受管原件的摘要不变；校验数据库完整性、外键及试验包本身。通过收据在该次运行的摘要内，含 SHA、run、attempt、Artifact ID、ZIP 摘要和 CLI 摘要；只有实际跑过才算 `SYNTHETIC_PASS`。不上传临时图库。该检查不是 Windows 移动托管、提示词导入或 GUI 路径测试。

**普通图库 → 打开已知图片 → 编辑 → 返回：目前在托管 Windows 自动验收中仍为 BLOCKED。** 现用的 `windows-gui` 启动正式包截图入口，仅证明工作台和审核采样窗口正常输出；#130 另从 Debug 诊断设置焦点并执行预检取消，不是正式包普通入口。当前 eframe 未启用 Windows 无障碍桥，图库图片没有可核验的无障碍名称；不能用盲发 Tab、预置应用状态或截图存在替代路径验证。待独立 Windows 会话按普通用户入口跑完并记录精确包和交互结果，或启用经审查的无障碍名称与激活模式后，再改此结论。
