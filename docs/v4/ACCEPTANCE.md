# 阶段验收范围

下表引用 [PR 登记表](PR_REGISTRY.md) 中的固定版本。VERIFIED 限实测事项；SYNTHETIC_PASS 仅合成样本；PARTIAL 未覆盖完整流程；BLOCKED 需要外部环境；FAILED 有明确失败。代码审查 PASS 不等于产品通过。

| 项目 | 证据 | 判断 |
|---|---|---|
| Python 兼容 | 基线 Linux 3.12.16 16/16、3.15.3 16 项中 11 错误。修后两版各 17/17，含编译后的 CLI；各版另有 28 项备份测试成功、1 项 Windows 专属跳过。17 号独立复跑；#74 的 Windows 包仍跑 3.12，3.15 Windows 未验。 | SYNTHETIC_PASS |
| 云团标题栏 | Linux egui 无窗口 4/4、资源 2/2；17 号复跑。整组桌面在只读环境 183 成功、3 项配方导出失败、4 项忽略；同一二进制在可写隔离目录单跑相关组 5/5。Windows runner 原生包、截图及图标见下方；不等于实机交互。 | SYNTHETIC_PASS（原生冒烟） |
| GUI 门禁 | Linux actionlint、23 项 Python、10 项 PowerShell 日志夹具；渲染器 2/2。#77 独立 Windows GUI 作业成功；初次全 Windows 检查在图集配方导出超时，定向复跑通过，全量复跑须另核。 | PARTIAL |
| 中断删除保护 | 新增 8 项写入、合并和重播复现均先失败。修复后相关组 16/16；基础设施库 458 成功，18 项原有忽略，0 失败。17 号独立复核；双日志冲突保持挂起。 | SYNTHETIC_PASS |
| 覆盖、还原和重下 | #80 旧版在独立复验触发 4 个 P0，已退回。新版 465 通过、18 既有忽略及与 #78 组合专项 31/31，这是开发复测，不能替代新的独立审查与集成。 | PARTIAL |
| 本地训练素材 | #84 GUI 无窗口确认与保留源文件导入；#87 CLI 1000 项为 850 新增、130 原件复用、20 无效拒绝，旧路径不读 TXT 且不能识别其中 30 项已知文本冲突。百集共享、四套 Caption 及强杀分片恢复已用合成样本验证。 | PARTIAL（无移动托管） |
| Agent 协同 | #85 验证基线和 #82 的 10 个 MCP 进程各处理 1000 个合成任务；包括 30 秒真实租约、人工接管、迟到写入拒绝、十次重放与重启。#90 审核草稿是单独候选，未完成组合 GUI 与真实视觉宿主。 | SYNTHETIC_PASS（局部） |
| V4 混合长测 | 第一轮约 1190 秒取样后导出失败、无终态；独立复跑尚未签收。详见 [性能](PERFORMANCE.md)。 | FAILED（首次） |
| 实体 GPU、重连、中文输入、已授权外部视觉和真实云服务 | 缺对应设备或授权；不得用日志样本、脚本宿主或 CI 代替。 | BLOCKED |

## 原生 Windows 证据（非最终集成包）

| 对应代码 | 确切 Windows 作业 | Windows 双 EXE 便携包 | 原生截图 |
|---|---|---|---|
| #75 · 临时合并 `7d19024e61ca402e8936474a889b8bd6cb809ab6`，树与 PR head 相同 | [50026489204 / 154212974885](https://github.com/haotemans/booru-dataset-manager/actions/runs/50026489204/job/154212974885) 构建内冒烟 | [17102966423](https://github.com/haotemans/booru-dataset-manager/actions/runs/50026489204/artifacts/17102966423) | [17102018818](https://github.com/haotemans/booru-dataset-manager/actions/runs/50026489204/artifacts/17102018818) |
| #77 · 临时合并 `b6a22e52693e7d9e7637e4e8b2f513fe00e86764`，树与 PR head 相同；该包未包含 #75 | [50027116758 / 154217226015](https://github.com/haotemans/booru-dataset-manager/actions/runs/50027116758/job/154217226015) 原始独立冒烟 | [17103006650](https://github.com/haotemans/booru-dataset-manager/actions/runs/50027116758/artifacts/17103006650) | [17102059201](https://github.com/haotemans/booru-dataset-manager/actions/runs/50027116758/artifacts/17102059201) |

A09 独立核对两个包的 14/14 清单、四个 EXE 的 PE x64、ZIP SHA-256 及来源。两份日志均为 Windows DX12、Microsoft Basic Render Driver（CPU），正常关闭；每份证据各含 1024×768 的 Agent 工作台和待复核真实截图。逐页比对仅左上图标区域 471 像素有变化；#75 是云团，#77 是旧图标。未验物理 GPU、Glow、RDP、中文输入、150%/200% DPI 或全部页面操作。

便携 ZIP SHA-256：#75 `08761c6ac744543f58810284ad0bd529dc85772a9c41099c4f0ec04a7a647815`；#77 `254eeaeca460c88a214420d98d9a1dcb039e0e8aa8b27c84ff0344bb936723c6`。旧包不能当作新候选发布。

## 复验入口

在隔离云环境、受控样本和各自对应提交上运行。Python 两个环境均应单独运行，记录跳过原因。

```sh
cargo build --locked -p bdm-agent
export BDM_TEST_BIN="${CARGO_TARGET_DIR:-target}/debug/bdm"
python -m unittest discover -s tests -p 'test_portable_batch.py' -v
python -m unittest discover -s tests -p 'test_modelscope*.py' -v
cargo test --locked -p bdm-desktop window_chrome::
cargo test --locked -p bdm-desktop --test brand_icon
cargo test --locked -p bdm-infrastructure --lib -- deletion_hold held_deletion_safety editing::overwrite::
cargo test --locked -p bdm-infrastructure --lib -- --test-threads=4
```

在 GUI 门禁分支再运行 `pwsh -NoProfile -File tests/test_windows_gui.ps1` 和 `python -m unittest discover -s tests -p test_bdm_pr_evidence.py -v`。最终候选另做工作区全测与安全复核。
