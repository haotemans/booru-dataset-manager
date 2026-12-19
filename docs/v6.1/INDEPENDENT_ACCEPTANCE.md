# V6.1 独立验收：合成工作台与实体机交接

这里只验实际执行过的入口。**不放行发布、移动源文件或训练母版**。基线 `fa77da8570d53d9deadaedbdf88da00cbba66ac6` 与 V6 候选 `56129c984503b18e60e74be25e535a6eceb1cd38` 的 Git tree 相同（`94561447b85456632bd0745562e7692c2c28b78e`）。Linux 复用后者的 CLI（SHA-256 `95239cc0f7950f58fda1c2e83fa96f8b307db9438e0970095682e0668c9711d7`）只建立基线，不是 V6.1 新二进制。

首轮诊断：在 9 个可用 CPU、1 分钟 load 46.31、可用内存约 1.2 GiB、无 swap 的共享 Linux 环境，千样本中途单个 CLI 调用超过原 150 秒保护上限，另一个新库 init 超过 45 秒。不是通过、不是根因结论，也不调宽超时。已有的三源复制/过期计划冒烟实际通过。以独立 runner 同 SHA 重跑，另记结果。

### 离线入口（Python 3.11+、无需第三方包，无真实数据）

```sh
python -B scripts/qa_v61_import.py /absolute/path/to/trusted/bdm
BDM_TEST_BIN=/absolute/path/to/trusted/bdm python -B -m unittest discover -s tests -p 'test_v61_caption_race_runtime.py' -v
python -B -m unittest discover -s tests -p 'test_bdm_v61_windows_zip.py' -v
```

- 第一项产生 **1000 个独立输入路径，不是 1000 个唯一原件**。每批预检先混入非法样本，核对 50 份逐文件回执、尺寸、SHA 和 TXT 存在性；只发布拆分后通过复检的静态图，禁用透明背景扁平化，以便独立比对所有受管原件与输入字节。不移走原图，不导入 TXT。APNG/WebP 含真正两个帧；细长图为 4096×8 与 8×4096。小合成色块不能证明模型质量或 2K 母版质量。
- 第二项独立使用两训练集的同一媒体 ID。手工修改一个训练集的中/日/英文 Caption，另一个进程以旧版本写入必须失败；随后重复导入同字节不同 TXT，重开验证单原件、各自的集合文本和两个源 TXT。两套程序都只创建随机临时目录，不接受素材目录、用户库或现有数据库路径。退出后自动删除自己创建的临时夹具。没有模型、网络或鼠标动作。
- 第三项验证打包脚本会拒绝未知条目、错误 ZIP 摘要、错误运行尝试、缺失可执行文件；使用合成 PE，绝不运行它。它不是真实 EXE 验收。
- 旧库、恢复另测：`cargo test --locked -p bdm-infrastructure --test catalog_compatibility`；`cargo test --locked -p bdm-infrastructure --lib ingest::publication::tests::`。这些用例不是前两项的暗示成绩。首次部署仅使用空图库或实验室自己生成的旧库。
- 所有上述通过都**不**证明位置信息、真实字符辨认、图像中多角色关联、模型生成 Caption、批量自动覆盖或 Windows Pinyin GUI。应独立核验真实保存的框/角色/多语言文本、手工保护状态、重开一致性和拒绝的并发写，不能以图片的同名 TXT 或造好的收据代替。

### 官方 Windows 包：先验包，实体机可选运行随包 CLI

从同一候选 **Rust CI** 的 `bdm-desktop-windows` 条目下载，独立在 GitHub Actions 核对仓库、Artifact ID、ZIP SHA-256、checkout SHA、head SHA、run、attempt。不要将现算的 ZIP 哈希反填作独立依据。从**该候选**的源码目录运行（可用已有 Python，不需 Rust 编译）：

```text
python -B scripts/qa_v61_windows_zip.py "BDM.zip" --sha256 <Actions-ZIP-SHA256> --commit <checkout-SHA> --head <head-SHA> --run <run-id> --attempt <attempt> --event <push或workflow_dispatch或pull_request>
```

只解压白名单到新建临时目录，核验 ZIP、BUILD.json 与包内清单、两 EXE 的 PE x64/摘要。Windows 另加 `--run-cli` 才运行随包 CLI 的双源去重复开冒烟并复验包；无此参数仅做到内容校验。run-id 不是 Artifact ID。PR 的 checkout 是合并 SHA，head 是分支 SHA；push/dispatch 两者必须相等。保存输出 JSON 和外部 Artifact ID。**这条命令绝不启动桌面，不能将任何一行物理验收自动标记通过。**

### Windows 10 / Windows 11 实机卡（当前每一项 BLOCKED：没有已连接实体设备）

每台分别登记系统 build、显示器/驱动、x64、存储类型、包哈希及系统缩放。任务栏/资源管理器/切换器和桌面应用均使用临时测试用户、全新解压包和新合成图库；不要清理用户图标缓存。禁止对工作盘断电、拔盘或磁盘格式化。USB 故障只在批准的空白专用测试介质、备份和人员在场时测试；无法安全隔离就保持 BLOCKED。

| 实际使用入口 | 每台逐项做与留证 |
|---|---|
| 显示与双屏 | 1050×720、1366×768、1920×1080、2560×1440；系统设置 100/125/150/175/200%，记录物理分辨率、窗口客户区逻辑大小，不把应用缩放混作 DPI。跨不同 DPI 屏移动、最大化/还原，确认焦点、弹层与按钮没有越界。做不到的组合列 BLOCKED。 |
| Explorer → 图库 → 编辑 → 返回 | 实际拖合成 PNG/JPEG/WebP，进入已知图、拖入无效/多帧图明确拒绝。滚动/选中/焦点返回原状态；取消不写库；不是预置截图页。 |
| 微软拼音 | 在 Caption 使用中文组合、翻页选字、Enter 提交、Esc 取消；组合中应用快捷键不得误触，切图保留/提醒草稿。再验证中英日和换行重开原样。 |
| 品牌 | Explorer 大小图标、任务栏固定与运行、Alt+Tab、窗口标题栏、快捷方式逐项人工对照。PE 内嵌资源不是 Shell 实际图标。 |
| 存储 | 专用夹具分别同卷/两块物理盘、跨卷/移动介质；验证取消、重复不同 TXT、文件占用、独立副本、源及目标摘要、journal 和重开。只有已经交付且明确授权的模式才执行；默认只验证源保留。不得将 Linux 两挂载点当两块 Windows 物理盘。 |
| 异常/恢复 | USB 中断、无空间、目标只读、设备替换/媒体序列不同，重开应保留来源和追踪记录，不能凭路径或旧回执继续清理。不要全部同时注入。 |

每条填写：测试编号、设备/卷、SHA/run/attempt、前置状态、操作、预期、实测、失败/跳过原因及脱敏证据（仅合成素材）。无人工记录不算 PASS；任一实体缺失继续 BLOCKED。

### 故障注入清单（验收条件，不是 20 项通过）

| # | 要观察的断点 | 判断条件 |
|---|---|---|
| 01 | 损坏图/多帧解码 | 单文件明确阻塞，无计划授权；拆出合法项才发布。千样本入口覆盖。 |
| 02 | 母版编码失败 | 不登记成功，不清源，临时输出可辨识。 |
| 03 | 预留空间不足 | 不开始大写入，账本不遗留有效租约。 |
| 04 | 临时目录创建失败 | 无正式文件或来源破坏，可重试。 |
| 05 | SQLite 登记失败 | 事务回滚或保留可验证 journal；不得 OK。 |
| 06 | 发布前进程终止 | 子进程真正退出再开启，恢复仅一次。 |
| 07 | 发布后/记账前崩溃 | 重开验证摘要、媒体唯一、源完整。06/07 有既有 Rust 子进程用例。 |
| 08 | 已登记/源清理前崩溃 | 已完成的受管项不得授权删除；需重新校验授权。 |
| 09 | 双文件源移交中途失败 | 图片/TXT 成对恢复或保留可找回状态；无授权禁止运行移动路径。 |
| 10 | 下载断网 | 不提交部分图或报成功，不自动扣费。以受控假服务做，不访问真实账号。 |
| 11 | 标签词库断网/更新失败 | 老词库完整可读，换代原子，界面说明过期。 |
| 12 | 预检后源被其他操作替换 | 摘要/身份过期，拒绝旧计划，保留新源。基线 check_local_import.py 已有替换案例。 |
| 13 | 目标卷掉线/同盘符换设备 | 身份不匹配阻塞，不跨库完成；真实拔盘单列。 |
| 14 | Worker 领取后终止 | 有可回收租约；最终一个有效写、无重复费用。 |
| 15 | daemon 停止/重启 | 持久队列可恢复，返回的提交回执可追踪。 |
| 16 | 旧 lease 或重复回执 | 拒绝过期身份，重放幂等，无新写入。 |
| 17 | 两位编辑并发写同 Caption | 旧 revision 不能覆盖已确认新正文。Caption race 场景覆盖。 |
| 18 | 有草稿切图/退出/重开 | 不静默丢稿；取消切换时显示和选中正确。 |
| 19 | 旧库升级/升级中断 | 仅合成旧库，保留旧标签、手改、关系；失败不产生半库。 |
| 20 | 错库/未来 schema/介质只读 | 拒绝误修，原数据库逐字节不变，有可操作提示。 |

最终发行必须使用新的冻结 SHA 重做以上针对该功能适用的条目；历史用例、普通 CI、两小时后台压测与实体机手工验收分别记账。

### 保留首个全量红灯（测试计数错误，不覆盖原记录）

在 `d922d18151d157e7401cbf3439f766fd8a40426f` 的千样本用例中，较低争用下完成 20/20 批（139.478 秒）；末三批的 `completed_inputs/originals` 为 900/794、950/838、1000/882。随后在 `managed originals differ from independently calculated hashes` 失败，测试终态是 **ERROR，不是 PASS**。这是另一轮，不能和更早的 150 秒 timeout 合并。

用相同真实 CLI 在新空目录单独导入 6 张图片（横长、竖长、透明、JPEG、WebP、普通 PNG），检查实际发布文件：6 张可按源字节 SHA256 验证的 `original.png/jpg/webp`，每个目录 3 个不同用途的 `original.raw_tags.txt / original.tags.txt / original.txt` 侧车和 1 个 `preview.png`。旧 glob `*/original.*` 把 18 个 TXT 也计入，实际得到 24 个条目而不是 6。`preview.png` 是派生预览，不是第二份原图（也不在旧 glob 内）。

修正后的 oracle 对每一份有效源内容计算规范文件夹（产品的 MD5 目录键）；**不以 MD5 证明内容相同**，逐目录核对上传原格式、独立 SHA-256、唯一链接、精确 5 个必需文件，拒绝多余或缺失文件。另外验证 1000 份源文件和 TXT、数据库和 journal。没有改产品，没有放宽逐次 CLI 超时。复现 6 张及 1000 张须分别运行；6 张不能代签千图结果：

```sh
BDM_TEST_BIN=/absolute/path/to/trusted/bdm python -B -m unittest discover -s tests -p 'test_v61_import_inventory_runtime.py' -v
BDM_TEST_BIN=/absolute/path/to/trusted/bdm python -B -m unittest discover -s tests -p 'test_v61_import_matrix_runtime.py' -v
```
