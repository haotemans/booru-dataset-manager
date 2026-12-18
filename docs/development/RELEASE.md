# Release and Windows packaging policy

Windows is the primary target; Linux CI is useful but does not prove Windows correctness. Before a release, record the exact Rust toolchain, target triple, dependency lockfile, build command, artifact checksum and test evidence. Use reproducible version tags and release notes that separate implemented features from known limitations.

## Release gates

- CI format, tests and clippy pass on the release commit.
- Windows build and launch smoke test pass on a documented supported Windows version.
- Test paths containing Unicode, spaces and long directory names.
- Verify sidecar atomic replacement and quarantine behavior on NTFS.
- Verify credential storage, proxy/network error handling and cancellation.
- Verify database migration and backup/restore against a clean test profile.
- Confirm model weights are separately supplied, license reviewed and runtime tested.
- Confirm installer/update/uninstall behavior and that user library files are not removed by uninstall.
- Publish SHA-256 for release artifacts and document upgrade/rollback steps.

Do not claim code signing, installer security, Windows compatibility, provider support, DINOv3 inference or ModelScope restore unless tested in the relevant environment.

## Windows 桌面渲染与独立验收

- `bdm-desktop.exe` 默认 `--renderer auto`。Windows 先通过 wgpu 使用 DirectX 12（可用时由系统提供 Microsoft 软件适配器），只有在应用实例创建前返回 wgpu 初始化错误才回退一次 Glow。不会为图形重试再打开一次图库、重做应用操作或启动后台任务。图形驱动发生 panic 不能安全复用事件循环，查看崩溃日志后可显式指定另一后端重试。
- 可用 `bdm-desktop.exe --renderer dx12` 或 `bdm-desktop.exe --renderer glow` 锁定后端；切换图库保留选项。Linux 仍默认 Glow。无合适适配器时不会安装驱动或在后台循环重启；交互式 Windows 显示原生出错信息，自动截图只写本地日志并以非零状态退出。独立 `bdm.exe`、订阅服务和 MCP 不依赖图形初始化。
- `data/logs/desktop.log`（截图时为输出目录的 `logs/desktop.log`）中检查 `renderer=... phase=ready`、DX12 的实际 adapter/type/backend/driver 与降级原因。`type=Cpu` 表示软件适配器，不能仅凭无独显推断使用了 WARP。
- 使用已解压的 Windows 包执行 `bdm-desktop.exe --renderer auto --capture C:\Temp\bdm-new-test --capture-agent-board`，输出目录使用全新路径。核对退出码、`capture.complete`、`agent-board.png` 和 `agent-review.png`。Rust CI 单独记录这一步的实际结果，检查两图内容及渲染器日志；CI 构建或自动抓图均不代表目标设备长时间交互通过。另在目标远程桌面断开重连、切换 DPI、最小化及还原后验证显示和审核输入。

### V4 独立 Windows 截图门禁

- `build-windows` 负责 Release 编译、包回读、CLI 与批次传输。`windows-gui` 在另一台 Windows runner 按前一作业输出的产物 ID 下载同一份包，按上传前清单摘要、Git checkout、PR head、运行号和尝试号复核。复跑时请重跑整个工作流；只重跑截图、复用上一次尝试的包会因来源不一致被拒绝。
- 截图超时、退出异常、进程或版本不符、缺少渲染器与正常关闭日志、图片空白或重复、证据上传失败均会让截图作业失败。下载 `bdm-windows-gui-smoke`，核对 `gui.json` 中的包 ID、EXE 与图片摘要、后端及适配器，并人工查看工作台、审核图。失败时尽量留存诊断；仅有附件不等于成功。未进入截图作业属于未验收。
- `python scripts/bdm_pr_evidence.py` 的 V4 规则要求两个作业、关键步骤及两份产物均有匹配的成功元数据；它不代替包内核验、画面检查或独立审查。复核 V3 历史结果请使用当时版本的脚本。
- 复现离线防回归：`pwsh -NoProfile -File tests/test_windows_gui.ps1`、`python -m unittest discover -s tests -p 'test_bdm_pr_evidence.py' -v`。合成日志不代表窗口启动；Windows CI 真程序的合成图库抓图也不代表真实图库、硬件加速、中文输入法或 DPI 切换已验收。
