# V4 复验与恢复

1. 从 [PR 与提交](PR_REGISTRY.md) 读取当前版本，先重新核对远端头、PR 目标分支和完整代码树。保留既有工作；未送审或源码变化的结果需重跑。原 `bdm_branch_guard.py` 面向 V2 路由，并非 V4 放行依据。
2. 每项保留开发、调试、独立验收、维护复核和 17 号审查结论。只有全部适用门槛通过才合入集成分支；18 号自身改动由主负责人核对并执行合并。不要推送或合并 main。
3. 汇总后运行 `cargo fmt --all -- --check`、`cargo test --workspace --locked --no-fail-fast`、`cargo clippy --workspace --all-targets --locked -- -D warnings` 和适用的 [专项](ACCEPTANCE.md)。再用 [Rust CI](../../.github/workflows/ci.yml) 的集成分支 push 运行验证 Windows，PR 临时合并提交与 PR 头不可混用。
4. 以准确运行号核对 `BUILD.json` 的 head/commit、运行和尝试号，校验 ZIP 和包内两项 EXE 的 SHA-256，下载后实际启动。将 [历史操作步骤](../development/WINDOWS_DEBUG.md) 中的旧 SHA 与运行号换为当前候选，不共用原有数据目录。单列主窗口、审核页、窄窗、DPI、焦点、实体设备与输入法证据。仅有截图附件不足以通过。
5. 本轮首批补丁无数据库迁移。遇到异常先停止新任务，保留数据库及对应 WAL、原件、文本和编辑/删除日志；不要重置版本、手工删日志或用旧程序打开冲突目录。使用单独的已校验离线副本核对后再决定恢复。撤销代码只回退已审查的专项差异，不回退用户文件。旧程序不能恢复已经提交的不可逆删除。
