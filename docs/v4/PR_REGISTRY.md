# V4 首批提交与审查

登记时目标分支均为 `integration/bdm-v4`。以下为单项证据快照，运行链接不是合并许可。更新代码后重新按 head SHA 查询，不能沿用先前绿灯。

| 岗位与分支 | 远端提交与 PR | 确认的证据和边界 |
|---|---|---|
| 08 · `feature/bdm-v4-python-path` | [#74](https://github.com/haotemans/booru-dataset-manager/pull/74) · `3a95992f9e106268f26d2c8d3ac33b78b656618e` | [运行 50026447827](https://github.com/haotemans/booru-dataset-manager/actions/runs/50026447827)；双解释器离线复验，不含新 Windows 包 |
| 01 · `feature/bdm-v4-titlebar` | [#75](https://github.com/haotemans/booru-dataset-manager/pull/75) · `88f0dd7d2f91ce521f4d3dcf3c05a69e6261e337` | [运行 50026489204](https://github.com/haotemans/booru-dataset-manager/actions/runs/50026489204)；代码树 `f90f54447b41765ca4a4f0b0e7dc72789350326c`，未作目标机视觉签收 |
| 08 · `feature/bdm-v4-backup-journal` | [#76](https://github.com/haotemans/booru-dataset-manager/pull/76) · `cbc3aa1097f87bce9cbec40a1f010d88e7d2aae2` | 初审要求补上迁移前未决修复日志保护；修后对应 `5e4e81d56e74759c7380df0e8b79b0a5da8efd74`，不证明云端实传 |
| 05 · `feature/bdm-v4-windows-smoke` | [#77](https://github.com/haotemans/booru-dataset-manager/pull/77) · `24e682057f2e38a2047063e2e444d49b5951487a` | [运行 50027116758](https://github.com/haotemans/booru-dataset-manager/actions/runs/50027116758)；独立截图作业须单独检查 |
| 06 · `feature/bdm-v4-06-journal-holds` | [#78](https://github.com/haotemans/booru-dataset-manager/pull/78) · `aa659d9a1f2f55f2d6ab539f82ef59bb49f8649b` | 红测提交 `a2ae2dd6b716d97d67e5e15f8d08ade3bf1af4d9` → 修复树 `61b85da8f3ee24e12f258fb9048c51b4e5cbcc89`；双日志仍须停写核对 |

对应测试见 [专项复验](ACCEPTANCE.md)。远端 Git 提交的作者时间等元数据可以与隔离检查环境不同；交付时须核对完整树，运行和包必须另绑定远程实际 SHA。
