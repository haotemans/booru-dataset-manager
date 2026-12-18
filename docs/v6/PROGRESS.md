# BDM NEXT V6 · 集成与验收进度

本页记录集成提交 `684ff99e1a63b9ae4c5f7e48b5299ec1ffdc27dc` 的阶段快照，不是发布验收。按授权回退至 GPT-6.2 Astra（`ultra`）；14 个独立岗位实际启动，最多六路同时运行。[复验方法](HANDOFF.md)

## 已集成，未合入 main

| PR | 当前集成范围 |
|---|---|
| [#133](https://github.com/haotemans/booru-dataset-manager/pull/133) · `152650a` | 只对固定 SHA 启动两小时压测的入口，尚无 V6 冻结候选长测。 |
| [#136](https://github.com/haotemans/booru-dataset-manager/pull/136) · `0abfe4f` | 旧库迁移前预留同卷 SQLite 回滚副本空间；不是跨卷移动托管。 |
| [#132](https://github.com/haotemans/booru-dataset-manager/pull/132) · `4ddd70a` | Windows 来源原图有界内存临时预览；尚未实机验证真实来源取图→编辑器，不替换母版。 |
| [#137](https://github.com/haotemans/booru-dataset-manager/pull/137) · `1480393` | [私人视觉词批量预检与确认导入](ANNOTATION.md)，不是完整双语词典或双语训练导出。 |
| [#148](https://github.com/haotemans/booru-dataset-manager/pull/148) · `684ff99` | [单张图片及可选同名 UTF-8 TXT 进入现有数据集的复制预检和导入](LOCAL_COPY_DROP.md)，保留源文件；不是原图及侧车移动。 |

**当前 Windows 体验包：** [Actions 50235526176](https://github.com/haotemans/booru-dataset-manager/actions/runs/50235526176) · [Windows x64 包 17200055497](https://github.com/haotemans/booru-dataset-manager/actions/runs/50235526176/artifacts/17200055497) · [托管 Release GUI 冒烟 17200245919](https://github.com/haotemans/booru-dataset-manager/actions/runs/50235526176/artifacts/17200245919)。已核对该包 ZIP SHA-256：`4fe7b99402a80beb13a41472e3ed04854057d6545de84bc489a2aa34295cbe06`。Windows 构建及托管 GUI 冒烟已通过；不等于冻结候选三次完整 CI 或 Windows 实机验收。

## 草稿及未完成项

- 最近审查的产品草稿仍未合入：[编辑草稿、工具焦点保护 #135](https://github.com/haotemans/booru-dataset-manager/pull/135)（`c454a74`，[CI 50234694025](https://github.com/haotemans/booru-dataset-manager/actions/runs/50234694025)）；[编辑并保存数据集独立 Caption #147](https://github.com/haotemans/booru-dataset-manager/pull/147)（`eb50316`，[草稿 CI 50234682984](https://github.com/haotemans/booru-dataset-manager/actions/runs/50234682984) 已通过，仍需核对与最新集成基线的组合）；[按明确数据集范围冻结 Caption 输出 #149](https://github.com/haotemans/booru-dataset-manager/pull/149)（`7c752d8`，[CI 50235658788](https://github.com/haotemans/booru-dataset-manager/actions/runs/50235658788)）。部分步骤通过不代表已交付。
- 其他功能增量仍在草稿：[CLI 交接 #134](https://github.com/haotemans/booru-dataset-manager/pull/134)、[图库导航 #138](https://github.com/haotemans/booru-dataset-manager/pull/138)、[角色变体 #139](https://github.com/haotemans/booru-dataset-manager/pull/139)、[筛选预设 #140](https://github.com/haotemans/booru-dataset-manager/pull/140)、[增量导出 #141](https://github.com/haotemans/booru-dataset-manager/pull/141)、[缩略图库内存 #142](https://github.com/haotemans/booru-dataset-manager/pull/142)。
- [#146](https://github.com/haotemans/booru-dataset-manager/pull/146) 的原子任务回执仍阻塞在 [Windows 冻结导出历史测试](https://github.com/haotemans/booru-dataset-manager/actions/runs/50228946886/job/154914103520)；不能由此推断与并发领任务或标注失败同源。[逐轮事件核验 #143](https://github.com/haotemans/booru-dataset-manager/pull/143) 只是增强验收工具；[#144](https://github.com/haotemans/booru-dataset-manager/pull/144) 的 [正式包 CLI 合成导入与原件校验](https://github.com/haotemans/booru-dataset-manager/actions/runs/50226936804/job/154907589582) 通过，但并未合入、并非 Windows 移动或 GUI 证明。
- [#150](https://github.com/haotemans/booru-dataset-manager/pull/150)（`3530bd3`）修复未知或歧义的导入日志可能在真正报错前触发其他待恢复项发布的问题。Linux 专项回归 36 项和独立关键回归通过，仍待当前 Windows CI；不更改 Schema、不启用 2048² 母版。
- **并发验收仍 BLOCKED。** A12 的 10 个进程、1000 项独立离线任务先在 `work_claim` 收到 `tool_failed`，另一次在 `work_annotate` 收到 `database_busy`。A08 对 `1480393` 加诊断埋点的 Linux 构建完成 10×1000，1000 次有效写入、无遗留租约；只属于合成诊断，不能代替无诊断补丁的 V6 冻结候选独立复跑。
- **2048² 正式入库、Windows 同卷／跨卷移交及真实桌面仍 BLOCKED。** 托管 Release 工作台和审核截图、Linux 窗口和合成拖放，都不证明在 Windows 资源管理器拖入、普通图库→编辑→返回、真实来源取图、DPI、微软拼音及实体 GPU 已通过。
- **V6 连续 7200 秒未验收。** V5 Linux 合成长测：[旧候选 `39530e1`（50128710424）](https://github.com/haotemans/booru-dataset-manager/actions/runs/50128710424)，另有 [`3f9474f`（50209691360，第 1 次）](https://github.com/haotemans/booru-dataset-manager/actions/runs/50209691360) 的 [原始产物](https://github.com/haotemans/booru-dataset-manager/actions/runs/50209691360/artifacts/17195371190)，复核为 7200.00050107 秒、720 项任务及裁剪、180 次导出共 720 张，SQLite 完整性和外键通过，终态无遗留租约。二者都不替代 V6 复验。

P0 尚未全部通过，暂不建议合入 main。
