# V5 冻结候选：Windows 复验和单次连续压测

普通 push、PR 不启动两小时压测。Windows 正式包沿用 `.github/workflows/ci.yml` 原有编译、上传、按 Artifact ID 下载、校验、Python 3.12/3.15 离线传输及窗口截图检查。

1. 冻结 `integration/bdm-v5` 上**已审查**的完整 40 位候选 SHA（含压测器和完整性验证器）；不改源码。用 GitHub 从这一 SHA 创建临时验证分支 `validation/bdm-v5-soak/<40位SHA>`。不强推、不复用旧验证分支。该分支名必须与 checkout 的 SHA 精确一致。
2. 在该分支**手动运行一次**已注册的 **Rust CI**（`gh workflow run ci.yml --ref "validation/bdm-v5-soak/$SHA"`）。此运行同时包含完整 Windows 作业和独立的 Linux 7200 秒混合压测；单次、同一候选的源码和 harness，无 V4 分支依赖。其他 CI 运行中压测 job 跳过属于预期，而非压测通过。
3. 下载该次尝试的 `bdm-v5-soak-7200-<sha>-<run_id>-<attempt>`，保存 GitHub 的 Artifact ID、哈希和链接。按 `provenance.txt` 核对提交、树、脚本哈希和运行环境；按 `binary.sha256` 中的摘要重跑 `python3 scripts/bdm_verify_mixed_soak.py run.jsonl --seconds 7200 --export-every 4 --require-integrity --binary-sha256 <摘要>`。没有成功终态、完整性检查、正常退出、零残留租约和有效导出，就不能记通过。不得拼接多次运行的日志。失败时保留 JSONL 和失败步骤；上传的不是用户图库，也不是完整可执行文件备份。
4. 冻结提交不变，顺序在 `integration/bdm-v5` 上补足同一 SHA 的三次连续全套 Windows CI（一次完成再触发下一次，避免取消前次）。验证分支上的那一次可计入，前提是 SHA 完全一致且三项 Windows 作业均成功。记录每次的 run/attempt、实际构建 commit、GUI job/步骤和截图、包 ID、包 SHA-256 以及 EXE 哈希。PR 的临时合并 commit 与候选不一致时，不能拿它充数。失败应记录并排查，不得从多个运行里挑选绿色作业拼成一次通过。
5. 该 Windows GUI job 在托管 runner 使用合成图库打开实际 EXE、校验渲染及两张截图；不代表实体 GPU、任务栏、Alt+Tab、中文输入法或多档 DPI 已通过。这些另记真实环境、步骤与截图；缺失则为 BLOCKED。源码、构建配置或工作流改变后，之前的候选证据不属于新版本。
