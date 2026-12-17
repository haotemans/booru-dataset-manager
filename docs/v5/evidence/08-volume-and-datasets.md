# V5-08：卷预算与桌面数据集操作

**范围：**V4 实际基线 `465a40bf9282097e56752b4b4f20fc144ffdcef7`。用合成素材和隔离账户目录，未接触生产图库。两个修复分别涉及卷账本及桌面错误回执，不修改图库 schema，不迁移或删除图片。

## Windows：历史失败与证据边界

[PR #105 的 Windows 日志，第 2 次尝试](https://github.com/haotemans/booru-dataset-manager/actions/runs/50093405772/job/154455721731)记录了三种失败表现：

| 测试 | 最后可观察状态 |
|---|---|
| `gallery_recipe_all_kept_has_no_visible_page_dependency` | 5003 ms 时后台线程仍在执行 `export_batch`。 |
| `gallery_recipe_checks_selection_and_freezes_real_gallery_exports` | 5003 ms 时后台线程仍在执行 `export_selected`。 |
| `local_image_preview_cancel_and_confirm_bind_the_selected_dataset_and_caption` | 实际成员数为 0，预期为 1。成功页和错误页都能点击“返回训练集”，旧断言无法说明是哪种结果；日志未记录具体失败原因。 |

[同一 V4 基线另一 Windows 构建](https://github.com/haotemans/booru-dataset-manager/actions/runs/50093469253/job/154445622539)中，三个用例都通过。Linux 基线的桌面数据集组 7/7；另以六进程并行、两个逻辑 CPU、同一隔离 HOME 重跑这三项，总计 18/18，未复现 Windows 偶发故障。**不能由此判定三个历史故障已经修复。** 未放宽 5 秒检查，未修改原有结果断言。

## 实际复现与修复

1. **持有租约时，账本格式变化不会让旧调用失效。** 原 `VolumeLease::check` 复核目录、锁、代际与字节数，但不会像初次申请那样识别账本版本。隔离测试修改自建账本的版本后，旧代码错误地返回 `Ok`（新回归用例在旧实现失败，退出码 101）。现在在一次只读 SQLite 查询中同时核对应用 ID、版本和原有占用条件；不识别则拒绝继续。未引入后台进程、额外图像副本或网络访问。见 `crates/infrastructure/src/volume_budget{.rs,/tests.rs}`。
2. **导入失败和导入成功可能被同一个返回按钮掩盖。** 桌面数据集/配方界面现在针对已识别的 `DatabaseBusy` 显示具体的繁忙说明，不将其写成事务成功，不擅自重试。原回归在退出前检查成功回执。新增测试通过独立子进程的真实 SQLite 写锁和 egui 控件执行预检、确认和人工重试，核对成员和 PNG/TXT 字节。它证明锁竞争这一具体场景，不代表历史 Windows 失败必然是锁竞争。见 `apps/desktop/src/gallery/datasets{.rs,/recipe.rs,/tests.rs}`。

## 复验（Linux；不是 Windows 实机验收）

以下为锁定依赖的 Debug 配置，未带生产数据库，Cargo 缓存可预先准备；`HOME` 为专用空目录。

| 检查 | 结果 | 验证内容 |
|---|---:|---|
| `cargo test --locked -p bdm-infrastructure --lib volume_budget::tests::` | 9/9 | 真实独立进程/图库、合成容量预算 10 GiB，两个 6 GiB 申请只能成立一个；进程终止后恢复；账本版本或应用 ID 变化拒绝旧租约。未实际占用 10 GiB。 |
| `cargo test --locked -p bdm-desktop --bin bdm-desktop gallery::datasets::tests::` | 8/8 | 真实后台操作和数据库提交，含历史三项与显式重试；egui 无窗口，不是 Windows 视觉验证。 |
| `cargo test --locked -p bdm-infrastructure --test dataset_intake_volumes -- --ignored --test-threads=1` | 4/4 | 实际两个 Linux 文件系统（tmpfs、overlayfs）；测试先验证 rename 返回 EXDEV。覆盖重开数据库、事务失败、来源变动、两份 Caption 与清理顺序。 |
| `cargo test --locked -p bdm-desktop --bin bdm-desktop` | 196 通过、0 失败、6 个既有显式跳过 | Linux 整个桌面单元测试目标；不是 Windows 原生窗口测试。 |
| `cargo clippy --locked -p bdm-desktop -p bdm-infrastructure --all-targets -- -D warnings` | 通过 | 两个涉及的包和测试目标，非整个 Workspace。 |
| `cargo fmt --all -- --check` | 通过 | 无关文件无格式改动。 |

跨卷测试须令 `BDM_TEST_INTAKE_SOURCE`、`BDM_TEST_INTAKE_TARGET` 分别指向两个不同设备上的临时可写目录，`BDM_TEST_INTAKE_HOME` 与隔离的绝对路径 `HOME` 一致。测试不会把普通同卷文件夹当成跨卷结果。

**尚未验收：** Windows 桌面、真实 Windows 双卷及三个历史用例在冻结候选提交上连续三次 CI。若再次失败，保留该次导入的具体回执与两个导出线程的阶段，不能用延长等待替代定位。本项不改变其他发布门槛。
