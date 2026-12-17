# A12｜系统独立验收：千项并发通过，连续两小时失败

**发布结论：不可放行。** 这是 Linux 合成图库的两项独立测试，不是最终 V5 集成版本的验收。未访问真实用户图库、未调用视觉模型，未验 Windows GUI/输入法。短测不能补长测的时间。

## 对应代码和二进制

- [测试仪表 PR #107](https://github.com/haotemans/booru-dataset-manager/pull/107) 的 head 为 `bf3cfeeae17a6d9b437e74c6c86fc88a29429304`，Git 树 `956569dc97790699390217daf340a16de24aaf37`。本地编译工作树的提交元数据不同，已核对树一致。受测 Linux debug `bdm` 的 SHA-256：`281a11bbadb8732b8d8b82cdc0a1b16633200925bbabd439126787dd604f390d`。不代表其他编译的二进制具有同一散列。
- `tests/test_worker_stress_runtime.py` 在集成基线 `465a40bf9282097e56752b4b4f20fc144ffdcef7` 和 #107 完全相同，SHA-256 `c7b91d5d32a3d5da959ef55ae2bca87420a0fc14024ecb1c17d75ffd97c75cbe`。新增的 `scripts/bdm_offline_worker_stress.py` 是复跑入口，不修改产品代码、测试断言或 CI。
- 环境为隔离 Linux x86-64，Python 3.12.16。作业运行时预先在临时目录合成素材；无需生产数据、账号或远端服务。

## 十进程并发：SYNTHETIC_PASS

使用真实 CLI、SQLite、daemon 和 10 个相互独立的 stdio MCP 子进程，非 10 个 Python 函数假扮 Worker。数据为 1,000 张唯一的小 PNG；其中 1 张为 768²、其余为 64²。脚本化 Caption 不是模型能力。首轮 77.671 秒，10 个 Worker 各完成 `89、93、113、98、99、109、94、104、106、95` 项，1,000 项只有 1,000 条有效标注写入。断开一个已领租约的 Worker、强杀并重启 daemon、拒绝过期回写、同一完成请求重放 10 次、人工接管再交还并取消、人工写入侧车后旧 Agent 结果被拒均通过。抽查不是全部：用断言逐一验证 1,000 个原始路径、托管文件哈希、完成项/有效 Caption，验证审计计数、无遗留租约、SQLite `quick_check=ok`、`foreign_key_check` 为空。该并发测试不独立证明执行了 `integrity_check`。

运行器限制 3 个逻辑核、每进程虚拟地址空间不超过 2 GiB；seccomp 拒绝整个子进程树新建 socket、connect 和 sendto，且在运行前实测 AF_INET 创建被 EPERM 拒绝。进程通过 stdio 交换消息。另一次相同 1,000 项队列完整复跑：77.647 秒、1,000 次有效写入、工作分布 93/88/101/104/95/102/100/106/109/102，业务断言均保持。两轮总时长不得被合计成连续压测。首轮等待和启动在内墙钟 78.427 秒，子进程最大 RSS 39,184 KiB：不是十进程总占用，也不是 GUI 性能。此项没有测量传输于外部服务的 Token 或真实模型费用。

## 连续 7200 秒混合负载：FAILED

预定 7200 秒，间隔 10 秒，每 4 项导出。单一 daemon 的 53 次成功采样至 530.257 秒：54 张已生成图片，53 次裁剪和事件页，13 次已验证导出共 52 图。最大样本间隔 10.0269 秒；daemon 采样高水位 19,832 KiB、FD 最多 5，WAL 每个采样点为 0（不能推断期间瞬时为零）。第 54 轮在 532.049 秒失败：`produce → work_assess → tool_failed / database_busy`，本轮尚未 join 下一次的并行导入。BDM CLI 退出 2，测试驱动进程退出 1；驱动按失败清理强停 daemon（−9）。并行导入与生产重叠是源码事实，但记录**没有**定位持锁调用、证明各项事务已完成或证明数据损坏。

完整的合成运行回执：[`soak-pr107-failed.jsonl`](soak-pr107-failed.jsonl)，SHA-256 `50745eebc27a222497ae7f4e1f4e74e633daf5f9b861d7aad3dbbdbb3df3f4b3`。严格验证器拒绝该回执（`expected sample`）：`failure` 不能代替其余采样或 `summary`。退出时缺少 `integrity_check`、清租约和终态作业回读结论。不能由短测或上一轮结果补证。

同一 #107 验证器已独立检查两个历史真实失败回执，[Run 50049959520](https://github.com/haotemans/booru-dataset-manager/actions/runs/50049959520) 止于 991.314 秒，第 100 轮 `gallery_recipe` 已有两分片但无最终清单；[Run 50074968245](https://github.com/haotemans/booru-dataset-manager/actions/runs/50074968245) 止于 501.337 秒，第 51 轮 `work_finish` 未细分错误；两者均正确拒绝。不能断言这三次失败具有相同根因。

## 复跑方法

1. 在隔离 Linux 云端，对目标源码树按 `AGENTS.md` 构建 `cargo build --locked -p bdm-agent`，记录实际 commit/tree 和本次 `bdm` SHA-256。对未知来源二进制不要运行。
2. 使用本分支的测试入口、目标版本受测 `bdm`。`EXPECTED` 应来自已核验的构建记录；脚本运行前后均检查，平台不具备 seccomp 时拒绝执行。不要借用全局真实图库。

```sh
python3 scripts/bdm_offline_worker_stress.py --bdm "$BDM_TEST_BIN" --binary-sha256 "$EXPECTED" --size 1000
```

3. 在 **#107 树或包含该验证器的候选树**，从仓库根运行下列命令。先运行两个真实 CLI 反例/正例自检；再在空工作环境开启全新的一次连续运行。截取末行、计数检查或把多个短测相加均不可替代严格验收。

```sh
BDM_TEST_BIN="$BDM_TEST_BIN" python3 -m unittest discover -s tests -p test_visual_runtime.py -k mixed_soak -v
python3 scripts/bdm_mixed_soak.py --bdm "$BDM_TEST_BIN" --seconds 7200 --interval 10 --export-every 4 > new-run.jsonl && \
python3 scripts/bdm_verify_mixed_soak.py new-run.jsonl --seconds 7200 --binary-sha256 "$EXPECTED" --export-every 4 --require-integrity
```

4. 若要复验本次故障，在 #107 树上把 `new-run.jsonl` 换成本目录的 `soak-pr107-failed.jsonl`，`EXPECTED` 取上文的受测二进制 SHA。**预期验证器非零退出**，并非 `PASS`。两项终态防伪回归独立复跑 2/2（6.268s）；第一次从错误目录运行时 Python 找不到 `scripts`，回到仓库根目录后复跑，未改测试。真实 Windows 验收、物理磁盘中断、真实视觉模型、最终候选连续 7200 秒和相同候选连续三次 Windows CI 仍无本报告可给出的通过证据。

## 附件与未通过情况

- `worker-1000-first.txt`、`worker-1000-repeat.txt`：相同 BDM 二进制、相同业务断言，两次独立的合成千项任务；`worker-20.txt` 为最终复跑入口因故障/中断清理子进程组后的 20 项回归（35.285s）。非法 SHA 参数的单独检查在启动 Worker 前退出 2。
- `verifier-tests.txt`：真实 CLI 的两项防伪验证；`soak-pr107-failed.jsonl`：由应用和测试驱动产生的完整匿名合成回执，没有图片字节、宿主命令行、环境变量或私有目录。首轮无法用 `strace` 获取 syscall 计数；所述出网保护来自成功安装并实测的 socket 禁用规则，不是流量统计。
- 需要在修复 `work_assess` 竞争后的冻结候选重新构建二进制、记录 SHA、重跑并发和单次 7200 秒，检查导出清单、全量 SQLite `integrity_check`、外键、持久作业与租约，再单独对 Windows 候选执行验收。
