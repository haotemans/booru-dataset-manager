# A08 源空间校准与精确 Windows 包复核

状态：QA 工具与合成测量；不是 BDM 实机验收、批量移动/清理或发布批准。原 1,024 对小样本独立台账仍为 [e3d54b7](https://github.com/haotemans/booru-dataset-manager/commit/e3d54b797b3690ca4920934cbdc0cae1edd69302)，没有替换。

## 如何复验

- 验收工具与用例：`621353f2945568ea904e04f27b9d0fce104d3baf`。在专用测试机上，`python -B -m unittest discover -s tests -p 'test_bdm_v61_scratch_capacity.py' -v`。
- 用两个专用测试目录运行 `python -B scripts/qa_v61_scratch_capacity.py --source-scratch SOURCE_SCRATCH --target-scratch TARGET_SCRATCH` 读取源保留对照。第二次新建夹具，显式加 `--confirm delete-this-run-generated-pair` 才会清理本次自己生成的两个源文件。不会接收已有图片、TXT、数据库，不会调用 BDM，不会清理测试根或已有目录。所有保留与目标文件仅为合成夹具。
- 对每端记录卷身份、总量、非配额剩余（Linux `f_bfree` / Windows `lpTotalNumberOfFreeBytes`）和对调用者可用（Linux `f_bavail` / Windows `lpFreeBytesAvailableToCaller`）。Win32 返回的调用者总量也可能受配额影响。用卷 GUID/设备号区分文件系统，不据此认定独立硬件。把已验证复制（源仍存在）和确认清理后分别入账；不把同卷两个读数相加。
- 目标以普通文件、不同文件身份复制；确认标志前读回验证源和目标一致，所有文件句柄退出后才可删除生成的源；末段重开验证目标 PNG 完整解码像素、独立文件身份和原始中英日 Caption/TXT（包括 CRLF）。这是文件回读，不等于 BDM/SQLite 关闭再启动。
- 其他进程可干扰空间计数；夹具不是可精确归因的存储基准。超出规则容差为不确定，不是产品通过/失败。实机须重新在专用测试卷上验证 BDM 本身的登记、确认、清理、重启回读、真实空间及 USB/拔盘，不能把这个 Python 校准替代为产品证据。

## Linux 实测

工具用例 2/2，7.647 秒。匹配的测试对共 12,598,095 B，PNG SHA256 `8fe323a0d8e9f98302beafe978d0f8e6af8e995f6b839798962390067ab03b3b`，TXT SHA256 `815aac22b2e8684272b0f01728bc0888b2b66ed02923351bedfd16b649ebb275`。数据是容量差（B），不是吞吐。overlay 源 `st_dev:27`，目标同卷或 RAM tmpfs `st_dev:38`（后者不是第二块实体盘）。

| 拓扑、动作 | 复制后，源仍保留：源 / 目标 | 末段：源 / 目标 | 转移前至末段：源 / 目标 |
|---|---:|---:|---:|
| 同卷，保留对照 | −12,603,392 / 同一读数 | 0 / 同一读数 | −12,603,392 / 同一读数 |
| 同卷，确认清理 | −12,603,392 / 同一读数 | +12,521,472 / 同一读数 | −81,920 / 同一读数 |
| 跨挂载，保留对照 | 0 / −12,603,392 | 0 / 0 | 0 / −12,603,392 |
| 跨挂载，确认清理 | −73,728 / −12,603,392 | **+12,591,104** / 0 | **+12,517,376** / −12,603,392 |

本次两个读数的差值相同，不代表它们是同一概念：确认跨挂载一轮，源物理 free 为 24,108,429,312 → 24,108,355,584 → 24,120,946,688 B，调用者可用是 20,655,681,536 → 20,655,607,808 → 20,668,198,912 B；目标两者是 5,213,093,888 → 5,200,490,496 → 5,200,490,496 B。底层总量源 67,586,535,424 B、目标 5,225,697,280 B。只有确认清理才可讨论回收；源保留对照没有释放额。同卷末段回升也不可忽略复制成本而报告为“净节省”。

## 精确 Windows ZIP

[Run 50449548419](https://github.com/haotemans/booru-dataset-manager/actions/runs/50449548419) / attempt 1 / [artifact 17294476081](https://github.com/haotemans/booru-dataset-manager/actions/runs/50449548419/artifacts/17294476081)。本机实读完整 ZIP 22,711,171 B，SHA256 `ccd9fcb83c9d860530cbbfc63a4c11b45afbc8c0ad2f86e95bab4c8521a0b242` 和官方值一致；独立核对 14/14 白名单 payload，清单 SHA256 `6f025cd1693c39ce5c475b3897a4b6293b29444907491ad0b5d43b45601b8774` 与构建 job 一致；BUILD.json 明确 push、commit/head 均为 `2f4ee2aaa311f97b022e3307bdec48c234cb216b`。首个过短 HTTP 结果拒收，没有混用旧二进制。

桌面 EXE 为 PE32+ AMD64，SHA256 `37bb3ea710b40b3a43ae113d19729302056ed0e7abce2b3740fc3502a47f4bc1`。直接读取 `RT_GROUP_ICON/1/1033` 对应的六个资源，16/32/48/64/128/256 px 分别与本次 Git SHA 的 `apps/desktop/brand/<size>.png` 完全同字节（1064/3438/6912/10787/28078/83048 B）。CLI 的 PE32+ AMD64 头独立通过，CLI SHA256 `72cdf49e7ed6cf8e140927db4d6b7f0f9950a3298f4424bb9bfc200cdaa8093f`。CLI 不包含桌面图标资源是正常的：通用审计最初错误地继续查无资源 CLI 的资源地址 0，未用该告警覆盖桌面图标事实。

[Windows 包 job](https://github.com/haotemans/booru-dataset-manager/actions/runs/50449548419/job/155664308377) 的下载后校验、同包 CLI 合成图库跨进程回读通过；[托管 GUI](https://github.com/haotemans/booru-dataset-manager/actions/runs/50449548419/job/155665762855) 使用 Windows Server 2025/NT 10.0.26100.0，下载同包校验并执行原生捕获成功。这不是实体 Win10/11、Explorer/任务栏显示、DPI/输入法、双屏、实盘空间或 USB/拔盘通过。7200 秒作业在该运行 skipped。
