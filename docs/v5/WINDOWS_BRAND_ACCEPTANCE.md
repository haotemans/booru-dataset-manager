# Windows 云团图标：独立验收

**范围。** 编译源 PNG、标题栏截图和 Explorer 所选 PE 资源是三件不同的事。下面的核查只认可实际下载的 x64 可执行文件及带来源信息的运行截图，不用 Rust 资源打包单测代替成品验收。

## 下载回读

| 项目 | V5 首批验证 | V4 对照 |
|---|---|---|
| PR | [#107](https://github.com/haotemans/booru-dataset-manager/pull/107) | [#105](https://github.com/haotemans/booru-dataset-manager/pull/105) |
| Actions / attempt | [50113738794](https://github.com/haotemans/booru-dataset-manager/actions/runs/50113738794) / 1 | [50093469253](https://github.com/haotemans/booru-dataset-manager/actions/runs/50093469253) / 1 |
| PR 头 | bf3cfeeae17a6d9b437e74c6c86fc88a29429304 | 465a40bf9282097e56752b4b4f20fc144ffdcef7 |
| 实际构建及运行提交 | 6f743492f7f45b6b3c354218f39a077183eaf7e2 | 891eb149444f1d3aab394a0f7bbf0496ff2df954 |
| 程序包 / 截图包 ID | 17141944881 / 17142344100 | 17135013183 / 17134857386 |
| 程序包 SHA-256 | 2158ddaa8890f9525897500f736a43f12d8fb41092eb04d2ef94b9b6f37272e9 | d894fff7d869b9c76e8c6580cd33ceed23d1a29efa0956981064f25946bbdab0 |
| 截图包 SHA-256 | 717dae3227f646edcf2cf1eacb1fc5bb3666322922b209ae88e127980056ccaa | 178cf0387408168cea75e48ff8c07161c04d3ad22cf2cb6d86495d70eb4700e6 |
| bdm-desktop.exe SHA-256 | 4c808d0a879a9f10468e8b8ac36cae2e43092ab99a175ebf98d3c627d7b55008 | 18da89f67ed84b60613ff37f50f43bf52b0075f50be29ade56c2ab8cdadb6608 |

两组程序 ZIP、截图 ZIP 的 SHA-256 与 Actions 产物记录一致。逐项回读程序包的 SHA256SUMS，核对 BUILD.json、gui.json、EXE、run/attempt 和测试提交。在 Windows NT 10.0.26100 的托管运行器中，程序通过 DX12 软件适配器实际绘制并正常退出。两次的截图逐字节相同；打开 PNG 可见窗口左上角云团、右上角窗口控制、全部 24 条与待复核 4 条两个不同视图。它们都是 **Agent 工作台** 的合成数据，不是普通图库或单图编辑工作区。

| 图像 | 实际尺寸 / native 与 effective 像素比 | SHA-256 |
|---|---|---|
| agent-board.png | 1024×768 / 1.0、1.0 | d8161fd0cc960184051ae8ee150f8358cce1e3a7b4ca219f9c3237c124eeb7fd |
| agent-review.png | 1024×768 / 1.0、1.0 | 3ce8e599a352eae60c08aa04798bbbcb5712d87a64b9f8095df3172d104c91da |

## 复现 PE 核查

1. 在干净验收目录取指定 run 的 Windows 包和截图包。核对 ZIP 的 GitHub digest、程序包 SHA256SUMS、BUILD.json 的 head/commit/run/attempt，以及 gui.json 绑定的 EXE 哈希和 package_id。不可将 PR 头当作实际运行提交。
2. 在一次性 QA Python 环境安装 `pefile==2024.8.26`（不是 BDM 安装依赖）。核对源码树的 `apps/desktop/brand/` 对应候选提交。
3. 运行 `python scripts/bdm_verify_pe_brand.py /path/to/bdm-desktop.exe --brand /path/to/approved/brand`。工具仅只读解析 PE，不启动 EXE、不调用网络。核对其 EXE SHA-256 与程序包清单。两组记录中，编号 1 的图标组、语言 1033 均链接至正确的 16、32、48、64、128、256px 六份 PNG，逐字节与已批准资源一致。
4. 用 `python -m unittest discover -s tests -p test_bdm_verify_pe_brand.py -v` 回归：错误链接、重复尺寸、缺档、错误实体即使在其他地方留有正确 PNG 都不能通过。

**判定：** PE 内嵌品牌资源 VERIFIED；托管 Windows 的这两张画面 SYNTHETIC_PASS。图库、编辑工作区、多种屏幕尺寸、100% 以外系统 DPI、窗口拖动/双击、中文 IME、Explorer/任务栏/Alt+Tab/快捷方式图标与交互仍缺实机证据。检查 PE 资源并不能说明 Windows Shell 实际选择了哪一张。以上也不是同一冻结候选三次全 CI 的证明，不作为最终 V5 放行依据。

**实机补验：** 针对同一冻结提交，从空目录解包，仅打开合成图库，保留 EXE 哈希和系统显示设置；分别在 1050×720、1366×768、1920×1080 及高分辨率窗口测 100/125/150/200% 系统 DPI，记录实际客户区、屏幕与系统缩放。分别保留 Explorer、任务栏、Alt+Tab、标题栏及快捷方式截图；进入图片编辑，验证输入法组合及提交、焦点、返回后的滚动位置，调整窗口后复验关键控件。不可通过应用内部缩放、静态效果图或清除用户图标缓存替代。
