# Windows 调试交接

## 接手时先看这里

2026-12-17 在 Windows Server 2022 Datacenter 上复测了 [#72 合并提交 f702a40](https://github.com/haotemans/booru-dataset-manager/commit/f702a40bcd476f27d67d6ec4d03eeeb5369dd614)。优先处理 **Python 3.15 批次传输失败**。日常复测先用 Python 3.12。图形问题先看日志里实际启用的后端。

| 项目 | 实测结果 |
| --- | --- |
| [Rust CI 49995564533](https://github.com/haotemans/booru-dataset-manager/actions/runs/49995564533) | Windows 构建、Windows 检查、Ubuntu 检查、ModelScope 检查均通过。单独核对了可容错的 Windows GUI capture 步骤，也通过了 |
| [合并版 x64 便携包](https://github.com/haotemans/booru-dataset-manager/actions/runs/49995564533/artifacts/17088592766) | 两个 EXE 的 x64 格式、清单、构建来源和 CLI schema 均通过。GitHub 记录的 ZIP SHA-256 为 `b374e28c31bf9c789c4ec750ac58506fec5bccc05130e967ff6a5e8afa5b5ebb` |
| 本机合并版截图 | auto 选用 DX12，适配器为 Microsoft Basic Render Driver，`type=Cpu`。工作台、审核、画师、角色四张截图均为 2544×1336。显式 Glow 另通过工作台和审核截图。三次进程均正常退出 |
| 交互抽查 | 在与合并版代码树相同的 [PR 包](https://github.com/haotemans/booru-dataset-manager/actions/runs/49964698246) 打开总览、Agent 工作台、下载订阅，建立空图库目录，展开标签合集里的虚拟训练集，正常关闭。未发起下载 |
| 合并版 Python 3.12 | 批次传输 16/16。真实 BDM 进程测试 6 通过、3 跳过。跳过项为 Linux 专用的配方中断恢复、守护进程采样和混合长测 |

仅使用隔离图库、合成图片和模拟推理。实体 GPU、真实模型、个人图库、远端账号和长期交互仍待单独验收。发布前按[发布检查表](RELEASE.md)继续。

## 在 Windows 上复测

在仓库根目录打开新的 PowerShell 7 会话，准备已登录的 GitHub CLI、uv 和 Python 3.12。无需在本机安装 Rust。以下命令固定到上述基线，建议用与基线相同的源码运行。复测新版本时同步更新提交、运行号和源码。若历史产物过期，改用对应提交的新构建并记录新运行号和摘要。

### 1. 下载并核对来源

```powershell
$ErrorActionPreference = 'Stop'
$sha = 'f702a40bcd476f27d67d6ec4d03eeeb5369dd614'
$run = '49995564533'
$py = uv python find 3.12
if ($LASTEXITCODE) { throw '找不到 Python 3.12' }
$root = Join-Path $env:TEMP ("bdm-test-" + [guid]::NewGuid())
$pkg = Join-Path $root 'package'
gh run download $run -R haotemans/booru-dataset-manager -n bdm-desktop-windows -D $pkg
if ($LASTEXITCODE) { throw '下载失败' }
$build = Get-Content "$pkg/BUILD.json" -Raw | ConvertFrom-Json
if ($build.repository -ne 'haotemans/booru-dataset-manager' -or
    $build.commit -ne $sha -or $build.head -ne $sha -or
    $build.run_id -ne $run -or $build.event -ne 'push') { throw '构建来源不符' }
& $py -B -c "from scripts.bdm_windows_package import checksums; from pathlib import Path; import sys; p=Path(sys.argv[1]); sys.exit(0 if checksums(p).encode('ascii')==(p/'SHA256SUMS').read_bytes() else 1)" $pkg
if ($LASTEXITCODE) { throw '包内文件、x64 格式或校验和异常' }
$env:BDM_TEST_BIN = Join-Path $pkg 'bdm.exe'
$env:BDM_TEST_SCRIPTS = Join-Path $pkg 'scripts'
$schema = & $env:BDM_TEST_BIN schema | ConvertFrom-Json
if ($LASTEXITCODE -or $schema.operations -notcontains 'work_claim') { throw '缺少 work_claim' }
Write-Output $root
```

保留便携包内的 `portable.flag`。普通桌面按程序所在目录定位数据，不能靠切换工作目录隔离。不要替换日用 `dist`。CLI 或 MCP 手工调试时显式指定 `--catalog "$root/catalog.sqlite3" --project-root "$root" --library-root "$root/library"`，不要指向生产目录。上述清单核对针对解压后的文件，ZIP 摘要仅供原始压缩包比对。

### 2. 比较两个渲染后端

```powershell
foreach ($case in 'auto agent-board', 'auto collections', 'glow agent-board') {
    $backend, $page = $case.Split(' ')
    $out = Join-Path $root "$backend-$page"
    if (Test-Path $out) { throw "请使用新的截图目录 $out" }
    $argsLine = '--renderer {0} --capture "{1}" --capture-{2}' -f $backend,$out,$page
    $app = Start-Process -FilePath "$pkg/bdm-desktop.exe" -WorkingDirectory $pkg -ArgumentList $argsLine -PassThru
    if (!$app.WaitForExit(90000)) { throw "截图超时，检查本次进程 $($app.Id)" }
    $log = Get-Content "$out/logs/desktop.log"
    $log | Select-String 'renderer=|adapter=|shutdown result='
    if ($app.ExitCode -ne 0 -or !(Test-Path "$out/capture.complete") -or
        !($log -match 'renderer=(dx12|glow) phase=ready')) { throw "截图失败 $case" }
    $names = if ($page -eq 'collections') { 'artists.png','characters.png' } else { 'agent-board.png','agent-review.png' }
    $hashes = foreach ($name in $names) { (Get-FileHash "$out/$name").Hash }
    if ($hashes[0] -eq $hashes[1]) { throw "两张截图相同 $case" }
}
```

打开输出 PNG 检查空白、遮挡、文字和布局。需要复现交互时，从同一临时包启动 `Start-Process "$pkg/bdm-desktop.exe" -WorkingDirectory $pkg -ArgumentList '--compact --renderer auto'`，按上表走一遍。普通启动日志位于 `$pkg/data/logs/desktop.log`。复测结束后关闭测试窗口，只清理本次生成的临时目录。

### 3. 跑离线测试

```powershell
foreach ($pattern in 'test_portable_batch.py', 'test_*runtime.py') {
    & $py -B -m unittest discover -s tests -p $pattern -v
    if ($LASTEXITCODE) { throw "失败 $pattern" }
}
```

## 已知问题与下一步

1. **Python 3.15**。在上述 PR 包上把第 3 步的解释器换成 `uv python find 3.15`，仅跑 `test_portable_batch.py`，16 项中 11 项报错。首个排查点为 [modelscope_backup.py 的 validated_entries](../../scripts/modelscope_backup.py#L507)，异常为 `AttributeError: 'PureWindowsPath' object has no attribute 'is_reserved'`。建议补齐跨平台 Windows 保留名检查，保留对设备名、末尾空格和点的拒绝。修复后同时跑 3.12 和 3.15 的批次传输及备份测试，再从新 CI 包复验。此问题尚未修复。
2. **图形启动**。[V2 运行](https://github.com/haotemans/booru-dataset-manager/actions/runs/49993384172) 的 Windows runner 曾报 `egui_glow requires opengl 2.0+`。V3 的 [auto 策略](../../apps/desktop/src/renderer.rs) 先尝试 DX12。检查 `phase=ready`、`backend=Dx12`、适配器类型和 `fallback`。需要区分后端时分别指定 `--renderer dx12` 和 `--renderer glow`。本次未触发自动回退。后续优先在实体 GPU 和远程桌面重连、DPI 切换、最小化恢复场景验证。
3. **交接记录**。记录 SHA、CI 运行号、Windows 版本、Python 版本、渲染后端、适配器类型、失败用例和最短复现步骤。只摘录脱敏错误，不上传本地图、数据库、密钥、个人路径或完整运行日志。

## 配方线程超时（云端测试，不是实机渲染故障）

「gallery_recipe_checks_selection_and_freezes_real_gallery_exports」[Windows 首次 CI](https://github.com/haotemans/booru-dataset-manager/actions/runs/50027116758/job/154215106534) 的错误只有 `dataset worker stalled`，未记录触发按钮或当时正在执行的步骤。工作树基线为 `0df3764650ff3812436629d642c99894d9a1c6fc`，该 PR 没有修改 Rust 源码。[同一合并树复跑](https://github.com/haotemans/booru-dataset-manager/actions/runs/50027116758/job/154223432700) 中该测试通过，不能据此识别首轮根因。遇到相同错误，保留相同提交与 Windows runner OS 记录，先看诊断里的操作、耗时、任务和阶段；5 秒上限未调整。`executing` 仅表示进入逻辑，不等同于数据库等待；`result_sent` 则要求检查 UI 是否继续接收。诊断不记录图像、图库绝对路径或文本。

排查时可在**隔离云端 Windows 环境**仅给该次测试设临时 `LOCALAPPDATA`，再用相同提交对照正常 Windows runner 的共享状态。不要将已有真实用户目录带入压力测试，也不要只复跑单测来替代全量 CI。

```powershell
$original = $env:LOCALAPPDATA
try {
    $env:LOCALAPPDATA = Join-Path $env:TEMP ("bdm-test-volume-" + [guid]::NewGuid())
    New-Item -ItemType Directory -Path $env:LOCALAPPDATA -Force | Out-Null
    cargo test --locked -p bdm-desktop --bin bdm-desktop -- --exact gallery::datasets::tests::gallery_recipe_checks_selection_and_freezes_real_gallery_exports --nocapture
    if ($LASTEXITCODE -ne 0) { throw "配方测试失败：$LASTEXITCODE" }
} finally {
    $env:LOCALAPPDATA = $original
}
```

同一 Linux 测试源码（无诊断修改）在固定两核、六个并发进程的诊断对照中，共享可写 HOME 时 24 轮有 5 轮失败，每个进程用单独可写 HOME 时 24/24 通过。对合成卷账本持有 `BEGIN IMMEDIATE` 也可使目标测试报「文件 Other，系统码 None」，释放写锁后同一命令通过。这是不同于 Windows 5 秒超时的存储错误，不能由此认定 Windows 根因，不能作为增加时限或跳测的依据。


### V5 本地导入只读预检：独立 Debug 原生窗口诊断

Windows CI 的 `check (windows-latest)` 用 Debug 桌面程序执行：
`python scripts/bdm_import_capture.py target/debug/bdm-desktop.exe <全新输出目录> <完整构建SHA>`。
测试新建临时图库和一张非对称、带 EXIF 方向 6 的合成 PNG。真实组件在视口内绘出文件像素 4096 × 1100 和等比参考 3951 × 1061 后抓取帧；再向已聚焦的“取消”控件发送 Enter（无模拟鼠标），截取返回训练集的帧。源文件逐字节不变、同一只读连接观察到的 SQLite 版本不变、受管文件数不变且训练集仍为空，才写入回执。
单独的 `bdm-windows-debug-import-preflight` 产物包含两张截图、可供手动重放的合成原件及带 SHA-256、Git SHA、运行编号的验证记录。方向标签不等于文件像素尺寸，测试不证明显示方向、ICC 保真或母版转码。留待正式便携包实机检查：手动打开临时图库，在训练集中选择“本地导入”，预检所附 PNG，然后取消。Debug 诊断不替代正式包验证，也不支持在 Release 中打开该测试入口。
