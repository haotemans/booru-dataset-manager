# BDM-57 任务状态组件独立复核

**结论：CHANGES_REQUESTED。** [PR #41](https://github.com/haotemans/booru-dataset-manager/pull/41) 的状态徽标区分了暂停、取消和中断，长标题与操作栏的边界检查通过。但普通下载点“暂停”实际走取消路径；还不能放行这条交互。Windows 实机与状态截图矩阵尚未通过，本报告不批准发布。

## 被审版本和证据

- 基线：`a04bb3328447240d04526cf09120cf06c6d239c6`。PR 头：`26deb24139fdb817b0da9fbd395f68be447f8983`。
- [Rust CI #527](https://github.com/haotemans/booru-dataset-manager/actions/runs/49731990701) 检出的是 GitHub 验证合并提交 `6e3a318d05aec0085df07a5154e2f6b5e1794d87`，不是已合入 main。四个作业成功。逐文件读取 PR 头、CI SHA，核对下述七个修改文件与云端复测副本内容相同：`apps/desktop/src/{agent_board,ingest,pages,theme,widgets,widgets/task_status,workflows}.rs`。复测副本提交 `e0cadb6a8a1932dc666fdf0b2e63790fbe19fb87`，树 `c1edb99ba0f6f8bc2c75287227d64ae9cefbaf3a`。未改动作者分支。
- [Ubuntu 检查 153200033227](https://github.com/haotemans/booru-dataset-manager/actions/runs/49731990701/job/153200033227)：桌面包 131 通过、0 失败、1 忽略。[Windows 检查 153200033119](https://github.com/haotemans/booru-dataset-manager/actions/runs/49731990701/job/153200033119)：桌面包 134 通过、0 失败、1 忽略。忽略的是 `large_jpeg_crop_save_reports_worker_and_ui_poll_time`，不是本次补跑的测试。[Windows 构建 153200032861](https://github.com/haotemans/booru-dataset-manager/actions/runs/49731990701/job/153200032861) 产物 [16968661677](https://github.com/haotemans/booru-dataset-manager/actions/runs/49731990701/artifacts/16968661677) 仅作定位；本次未在 Windows 运行该产物。
- 已下载并检查 [agent-board-screenshots 16968631534](https://github.com/haotemans/booru-dataset-manager/actions/runs/49731990701/artifacts/16968631534)，395418 字节，ZIP SHA-256 `5f2e766647aa6f0716db9b7cdbdde2eb79c48fdc316360ad40a82c5dc041fde9` 与 Linux 作业日志一致。四张均为 Linux/Xvfb 运行 BDM 原生程序的 1440×960 PNG；应用通过 `app.rs::capture` 路径装入合成图库，不是用户图库、在线任务实测或设计稿。工作流沿用旧截图场景，图片是本轮 CI 重新生成的。

|图像|SHA-256|逐图所见与边界|
|---|---|---|
|agent-board.png|`02bf3edefe70227139907a74e03b36ad80669230447dcca9b49bf5eefe362fec`|顶部任务 #36 显示蓝底“进行中”，与选择器、任务号、复制按钮分离；18/24 与 75% 一致。|
|agent-review.png|`b94f90baae331707bdd181db53a0bd56e1239e9dd0d8833287d3748ae9ff3729`|顶部同一“进行中”徽标；待复核 4 项与四张卡片一致。不是第二种任务状态。|
|artists.png|`1315f3f7a9f9592d0ace78152ea600d6074ad5975fbd86f3eb85977c473345f4`|六张画师卡片；没有全局任务行，不能据此验收下载状态。|
|characters.png|`54582907713942a7839cd35106167142b73960e433d990b06fb8e76477b61b36`|六张角色卡片；没有全局任务行，不能据此验收恢复操作。|

## 缺陷、建议与复核门槛

|编号/级别|证据和影响|建议、修复提交与复核|
|---|---|---|
|57-1 / P1|非托管下载：`ingest.rs:941–944,1018–1023` 将动作标为“暂停”，但实际写入取消信号。`crates/application/src/ingest.rs:111–134,175–176` 写入 cancelled；`apps/desktop/src/ingest.rs:773–790` 又将其按取消上报。`widgets/task_status.rs` 如实显示“已取消”，之后显示“继续”。旧版把所有取消都标成已暂停，掩盖了已有语义冲突。下方探针复现取消结果。|普通下载明确“取消”与后续从现有游标继续的含义，或独立实现可恢复暂停；不得全局把 cancelled 改为 paused。保留 `crates/infrastructure/src/agent/downloads.rs::control` 的真实暂停/继续。修复提交：待补；交给 A28，复核须覆盖两种入口，核对重启后文案、游标和不重复下载。|
|57-2 / P2|未知任务值虽显示“状态未知”，但 `ingest.rs:933–945` 在非活动且未完成时兜底给“继续”，`start_ingest` 只排除 completed；`workflows.rs:1656–1672` 对部分任务也按否定条件开放操作。属于原有入口风险，不是徽标本身的授权。|建议按受支持状态白名单决定操作，未知值不开放执行。未对应修复提交；需用未来状态值验证 GUI 无动作、领域入口拒绝、不发下载请求。|
|57-3 / P2|长标题通过 `widgets.rs:355–360` 截断，完整文本靠悬停；`widgets/task_status.rs:41–74` 的 screen 与 empty 使用短文案，具备 WidgetInfo 和完整下拉项，但徽标本身不接收键盘焦点。截图不能证明访问辅助技术可读。|保留非交互徽标不抢 Tab；建议操作键聚焦或任务详情中提供完整标题和状态。尚未进行 Windows 屏幕阅读器、键盘全路径或中文输入法验证。|

## 独立执行与覆盖界限

云端 Linux、rustc 1.100.1；复用与被审代码一致的锁文件、eframe 和未改动的 application/domain/ports 编译依赖。独立目录中用 `rustc --test --edition=2021` 对 [bdm57_ui.rs](bdm57_ui.rs) 与被审树原样的 theme.rs、widgets.rs、widgets/task_status.rs 编译并运行。**6 项断言测试通过，0 失败，0 忽略**，其中 3 项是原组件测试，另 3 项是独立复核，不能与上表 CI 总数相加。

1. 实际 `task_row`：在 1050×720 逻辑视口内，以 314/322/360 点宽容器测试长标题、错误说明、继续按钮与五种文字（模型未就绪、已中断、已暂停、已取消、状态未知），每组分别运行 1/1.25/1.5/1.75/2 倍 egui 缩放。75 个组合均断言标题与徽标、徽标与按钮不重叠，按钮文字不越界，文字处于绘制裁剪范围。动作由夹具传入，仅验证布局，不证明业务允许继续。首版探针给整个中央面板设置宽度，实际仍占满 1050 点而误报失败；改为明确分配子容器并断言实际可用宽度，复跑通过。
2. egui 键盘事件走真实组件：Tab 后 Enter 触发已启用的操作一次，禁用时不触发，下一帧不重复。仅此行的焦点路径；未模拟鼠标，未证明完整窗口的焦点顺序、可见焦点环、系统 DPI 或 IME。
3. 离线运行真实 `run_with_fallback`。以记录器替代数据库，收到 running 后设置与普通桌面下载相同的取消信号，禁止访问网络。记录 `["running","cancelled"]`，游标 710 保留，徽标“已取消”，详情“下载已取消，已入库的图片会保留。”这项是**缺陷复现**，并非暂停场景验收通过；未点击真实窗口或验证 SQLite 重启。
4. 原组件测试另覆盖浅深两套五组颜色对比度、状态词与徽标宽高；`theme::setup` 仍默认浅色，不能据此宣称整个应用已支持深色模式。

### 复跑方式（仅隔离云端）

从包含本报告的仓库根目录执行。先确保被审提交在本地；例如获取 PR 头并确认与固定 SHA 一致。以下使用临时源码副本注册专用测试目标，复用项目 Cargo.lock；与本次直接链接既有依赖的命令等效，不改原工作树。此 Cargo 路径需完整桌面依赖和足够空闲盘。

```bash
set -eu
sha=26deb24139fdb817b0da9fbd395f68be447f8983
test "$(git rev-parse "$sha^{tree}")" = c1edb99ba0f6f8bc2c75287227d64ae9cefbaf3a
tmp=$(mktemp -d)
git archive "$sha" | tar -x -C "$tmp"
cp docs/v2/reviews/bdm57_ui.rs "$tmp/apps/desktop/src/"
printf '\n[[test]]\nname = "bdm57_ui"\npath = "src/bdm57_ui.rs"\n' >> "$tmp/apps/desktop/Cargo.toml"
(cd "$tmp" && cargo test --locked -p bdm-desktop --test bdm57_ui -- --test-threads=1 --nocapture)
```

## 未覆盖及下一轮

1. 现有 `.github/workflows/ci.yml` 捕获 Agent 与集合页，未调用 `--capture-task-status`。`app.rs:520–570` 该模式中两条下载都是 completed，恰被 `ingest.rs` 隐藏；其余为三条 paused 工作流。应增加真实原生程序的中断、取消、失败、空、加载、部分完成及恢复样本，分别以普通和 `--compact` 运行，单独命名，防止不同状态同文件覆盖。
2. Windows 实机验证仍为 **BLOCKED**：复核与修复 SHA 一致的 exe，逐项验证 1050×720、1366×768、1920×1080、2560×1440、150%/200% 缩放、微软拼音、Tab/Shift+Tab、错误恢复与切页返回。最小窗口 1050×720 是逻辑尺寸，不能直接当作 200% 下的物理屏幕分辨率。
3. 未测滚动帧时、纹理回收、任务中心全入口；不得将本次局部渲染测试视作性能验收。合入新基线后需在新 SHA 重跑，附任务详情及修复前后截图。
