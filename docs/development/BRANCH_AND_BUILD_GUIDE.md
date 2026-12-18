# BDM 分支、PR 与 Windows 构建导航

## 当前入口

- [主线](https://github.com/haotemans/booru-dataset-manager/commits/main/)用于取得已合入的代码。
- [V4 集成线](https://github.com/haotemans/booru-dataset-manager/commits/integration/bdm-v4/)用于联合验证。组合范围及未验项见[进度表](../v4/PROGRESS.md)。测试时使用隔离图库。
- [Rust CI](https://github.com/haotemans/booru-dataset-manager/actions/workflows/ci.yml) 中选择目标提交，核对 Windows 构建、原生 GUI 检查、Windows 与 Linux 测试和魔搭检查，再取同次运行的 bdm-desktop-windows。
- [开放 PR](https://github.com/haotemans/booru-dataset-manager/pulls) 与[当前分支](https://github.com/haotemans/booru-dataset-manager/branches)以远端为准。历史证据中的已删除分支可通过 PR 编号或提交 SHA 追溯。

## Windows 安装

- 独立便携运行：解压完整发布包，保留随包 `portable.flag`。仓库内 `dist/` 更新：只替换 `bdm-desktop.exe`、`bdm.exe`、`WEBP-NOTICE.txt`、`BUILD.json`，**不得把随包的 `portable.flag` 复制到仓库内的 `dist/`**。否则会打开 `dist/data` 而不是仓库根的 `data`。
- 看构建对应的 `BUILD.json` 和 `SHA256SUMS`。截图、GitHub Windows 测试和目标电脑实机验收不能互相替代。
