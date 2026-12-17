# BDM 分支、PR 与 Windows 构建导航

快照：2026-12-17 23:05（UTC+8），整理分支创建前。核对了 **34 个远程分支、20 个开放 PR**；开放项均为草稿。以下是当前入口和历史快照，不是发布声明。

## 先选对分支

| 用途 | 分支 / PR | 当前边界 |
| --- | --- | --- |
| 默认基线 | `main` · `0df3764` | 不包含下面两条开发线。 |
| 桌面全库统计 | `fix/dashboard-coverage-summary` · [#99](https://github.com/haotemans/booru-dataset-manager/pull/99) · `7689732` | 全库待审核与文本覆盖缓存；#102 以它为基底。 |
| 桌面云团与首批 UI | `fix/implicit-desktop-ui` · [#102](https://github.com/haotemans/booru-dataset-manager/pull/102) · `ebc07de` | 保留 #99 全库统计；当前不是 V4 合包。 |
| V4 开发集成 | `integration/bdm-v4` · `e8c3347` | 含原件保全及 Agent 租约修复；**不含 #99/#102**。 |
| V4 两小时压测 | [#98](https://github.com/haotemans/booru-dataset-manager/pull/98) · [第二次长测](https://github.com/haotemans/booru-dataset-manager/actions/runs/50074968245) | 只验诊断候选，不代表已集成或发布。 |

两条开发线的共同祖先是 `0df3764`。先分别验收；如需一个同时包含统计/UI 和 V4 原件保护的 Windows 包，要在独立组合分支上重跑统计、文件安全和 Windows 测试，不能互相覆盖。

## Windows 下载与安装方式

- 桌面 #102：[对应 Rust CI](https://github.com/haotemans/booru-dataset-manager/actions/runs/50081389342) · [包](https://github.com/haotemans/booru-dataset-manager/actions/runs/50081389342/artifacts/17129039616) · [Windows 原生截图](https://github.com/haotemans/booru-dataset-manager/actions/runs/50081389342/artifacts/17130525455)。快照时已验 ZIP、EXE 图标和原生冒烟；完整 Windows 套件当时仍在运行。
- V4 集成：[对应 Rust CI](https://github.com/haotemans/booru-dataset-manager/actions/runs/50072266171)。由该次运行获取同版本产物，不要拿 #102 代替 V4。
- 独立便携运行：解压完整发布包，保留随包 `portable.flag`。仓库内 `dist/` 更新：只替换 `bdm-desktop.exe`、`bdm.exe`、`WEBP-NOTICE.txt`、`BUILD.json`，**不得把随包的 `portable.flag` 复制到仓库内的 `dist/`**。否则会打开 `dist/data` 而不是仓库根的 `data`。
- 看构建对应的 `BUILD.json` 和 `SHA256SUMS`。截图、GitHub Windows 测试和目标电脑实机验收不能互相替代。

## 开放 PR 清单

| PR | 分支 | 目标 | 提交 |
| --- | --- | --- | --- |
| [#102](https://github.com/haotemans/booru-dataset-manager/pull/102) | `fix/implicit-desktop-ui` | `fix/dashboard-coverage-summary` | `ebc07de` |
| [#101](https://github.com/haotemans/booru-dataset-manager/pull/101) | `feature/bdm-v4-02-export-final-reinspect` | `integration/bdm-v4` | `226901e` |
| [#100](https://github.com/haotemans/booru-dataset-manager/pull/100) | `feature/bdm-v4-volume-error-kind` | `integration/bdm-v4` | `0d24caf` |
| [#99](https://github.com/haotemans/booru-dataset-manager/pull/99) | `fix/dashboard-coverage-summary` | `main` | `7689732` |
| [#98](https://github.com/haotemans/booru-dataset-manager/pull/98) | `feature/bdm-v4-hosted-soak` | `integration/bdm-v4` | `e680489` |
| [#97](https://github.com/haotemans/booru-dataset-manager/pull/97) | `feature/bdm-v4-gui-dpi-evidence` | `integration/bdm-v4` | `07e6300` |
| [#96](https://github.com/haotemans/booru-dataset-manager/pull/96) | `feature/bdm-v4-10-verified-handoff` | `feature/bdm-v4-02-recoverable-move` | `2551885` |
| [#95](https://github.com/haotemans/booru-dataset-manager/pull/95) | `feature/bdm-v4-02-recoverable-move` | `feature/bdm-v4-02-dataset-intake` | `f2a00e6` |
| [#94](https://github.com/haotemans/booru-dataset-manager/pull/94) | `feature/bdm-v4-02-dataset-worker-diagnostics` | `integration/bdm-v4` | `5234a8a` |
| [#92](https://github.com/haotemans/booru-dataset-manager/pull/92) | `feature/bdm-v4-ledger-update` | `integration/bdm-v4` | `c4bebbe` |
| [#91](https://github.com/haotemans/booru-dataset-manager/pull/91) | `feature/bdm-v4-15-list-batch` | `integration/bdm-v4` | `867d044` |
| [#90](https://github.com/haotemans/booru-dataset-manager/pull/90) | `feature/bdm-v4-03-board` | `integration/bdm-v4` | `4271ea3` |
| [#89](https://github.com/haotemans/booru-dataset-manager/pull/89) | `feature/bdm-v4-16-package` | `integration/bdm-v4` | `5c26744` |
| [#88](https://github.com/haotemans/booru-dataset-manager/pull/88) | `feature/bdm-v4-14-sql` | `integration/bdm-v4` | `ea3beca` |
| [#87](https://github.com/haotemans/booru-dataset-manager/pull/87) | `feature/bdm-v4-10-import-contract` | `integration/bdm-v4` | `8e8923a` |
| [#86](https://github.com/haotemans/booru-dataset-manager/pull/86) | `feature/bdm-v4-04-downloads` | `integration/bdm-v4` | `5d550bb` |
| [#85](https://github.com/haotemans/booru-dataset-manager/pull/85) | `feature/bdm-v4-11-worker-stress` | `integration/bdm-v4` | `50d598c` |
| [#84](https://github.com/haotemans/booru-dataset-manager/pull/84) | `feature/bdm-v4-02-dataset-intake` | `integration/bdm-v4` | `d351cb8` |
| [#83](https://github.com/haotemans/booru-dataset-manager/pull/83) | `feature/bdm-v4-soak-validation` | `integration/bdm-v4` | `3a7f55f` |
| [#81](https://github.com/haotemans/booru-dataset-manager/pull/81) | `feature/bdm-v4-13-selection` | `integration/bdm-v4` | `029b483` |

导入链依赖 #84 → #95 → #96；#87 是独立验收，不是该链的实现。#100、#101 与 #98 分别是错误归类、导出防碰撞补丁和长测证据，不能互相替代。

## 归档候选（本次不删除）

以下分支当时既不是开放 PR 的源，也不是开放 PR 的目标，且分支尖端已是 `integration/bdm-v4` 的祖先。仍需确认未被运行中的构建、外部链接或交接依赖后才能清理。

| 分支 | 尖端 |
| --- | --- |
| `feature/bdm-v4-06-journal-holds` | [`aa659d9`](https://github.com/haotemans/booru-dataset-manager/commit/aa659d9a1f2f55f2d6ab539f82ef59bb49f8649b) |
| `feature/bdm-v4-06-preserve` | [`f20e597`](https://github.com/haotemans/booru-dataset-manager/commit/f20e597e320766bc9bc3be51f0166004f95d191c) |
| `feature/bdm-v4-07-claims` | [`35db87e`](https://github.com/haotemans/booru-dataset-manager/commit/35db87ecc9d47582301afa59c5a931891c7681f5) |
| `feature/bdm-v4-backup-journal` | [`cbc3aa1`](https://github.com/haotemans/booru-dataset-manager/commit/cbc3aa1097f87bce9cbec40a1f010d88e7d2aae2) |
| `feature/bdm-v4-evidence` | [`6a823c9`](https://github.com/haotemans/booru-dataset-manager/commit/6a823c91eee5405d02209708b4fc843943859c11) |
| `feature/bdm-v4-python-package` | [`1fcbd69`](https://github.com/haotemans/booru-dataset-manager/commit/1fcbd69b4c501f98bbeea34502a45870e2332be4) |
| `feature/bdm-v4-python-path` | [`3a95992`](https://github.com/haotemans/booru-dataset-manager/commit/3a95992f9e106268f26d2c8d3ac33b78b656618e) |
| `feature/bdm-v4-titlebar` | [`88f0dd7`](https://github.com/haotemans/booru-dataset-manager/commit/88f0dd7d2f91ce521f4d3dcf3c05a69e6261e337) |
| `feature/bdm-v4-windows-smoke` | [`24e6820`](https://github.com/haotemans/booru-dataset-manager/commit/24e682057f2e38a2047063e2e444d49b5951487a) |

无开放 PR 但仍有独立历史的三条分支保留：`feature/bdm-next-v2-soak`、`feature/bdm-next-v3-soak`、`feature/bdm-v4-export-soak-candidate`。后者是正在进行的长测所用源码。记入归档候选不是删除授权。
