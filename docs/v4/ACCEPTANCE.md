# 首轮验收范围

下表引用 [PR 登记表](PR_REGISTRY.md) 中的固定版本。VERIFIED 限实测事项；SYNTHETIC_PASS 仅合成样本；PARTIAL 未覆盖完整流程；BLOCKED 需要外部环境；FAILED 有明确失败。代码审查 PASS 不等于产品通过。

| 项目 | 证据 | 判断 |
|---|---|---|
| Python 兼容 | 基线 Linux 3.12.16 16/16、3.15.3 16 项中 11 错误。修后两版各 17/17，含编译后的 CLI；各版另有 28 项备份测试成功、1 项 Windows 专属跳过。17 号独立复跑。 | SYNTHETIC_PASS |
| 云团标题栏 | Linux egui 无窗口 4/4、资源 2/2；17 号复跑。整组桌面在只读环境 183 成功、3 项配方导出失败、4 项忽略；同一二进制在可写隔离目录单跑相关组 5/5。未将局部复跑算作整组全绿。 | PARTIAL |
| GUI 门禁 | actionlint、23 项 Python 和 10 项 PowerShell 日志夹具复核；Linux 渲染器 2/2。离线伪日志只验证判据，必须另核 Windows runner 作业、输入包、截图和适配器。 | PARTIAL |
| 中断删除保护 | 新增 8 项写入、合并和重播复现均先失败。修复后相关组 16/16；基础设施库 458 成功，18 项原有忽略，0 失败。17 号独立复核；双日志冲突保持挂起。 | SYNTHETIC_PASS |
| 实体 GPU、重连、中文输入、已授权外部视觉和真实云服务 | 缺对应设备或授权；不得用日志样本、脚本宿主或 CI 代替。 | BLOCKED |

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
