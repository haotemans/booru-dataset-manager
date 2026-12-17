# V4 性能取证

## 先区分历史运行与当前候选

[历史 V3 混合运行 49960583661](https://github.com/haotemans/booru-dataset-manager/actions/runs/49960583661) 在专用分支 `bcda3d0ac7b38664185e5b516df95dc32ca20580` 执行；该提交相对 `a27212256f192c0ec2e10d955185ab497c0783dc` 仅增加诊断工作流。两项独立作业均为 Ubuntu 24.04、Release、4 CPU / 8 GiB cgroup、隔离合成 PNG，间隔 12 秒，每 8 张导出。以下为日志最后一条 summary，不是 V4 结果。

| 作业 | 连续秒数 | 裁剪 / 已核任务 | 导出批数 / 张数 | daemon RSS 峰值 / 增量 KiB | 文件描述符峰值 | 停机秒数 |
|---|---:|---:|---:|---:|---:|---:|
| [1800](https://github.com/haotemans/booru-dataset-manager/actions/runs/49960583661/job/153994565499) | 1800.00054 | 150 / 150 | 18 / 144 | 11760 / 2200 | 6 | 0.920 |
| [7200](https://github.com/haotemans/booru-dataset-manager/actions/runs/49960583661/job/153994565761) | 7200.00058 | 600 / 600 | 75 / 600 | 12492 / 2352 | 5 | 0.821 |

第一项余 6 张未满一批；导出图片数不等于任务数。两次采样 WAL 峰值为 0，不表示从未写入。脚本在终态摘要前检查停机、数据库完整性、外键、标注与租约。历史脚本与起始基线的 SHA-256 同为 `2c8ae047a446d4bfed54949b91499aab6451d6c7da843acdc1919b5b7a783d64`，不代表业务二进制相同。

## V4 起始基线

`0df3764650ff3812436629d642c99894d9a1c6fc`，Debian 13 x86-64、AMD EPYC 9V74、Rust 1.100.1，关闭增量和调试信息的 dev CLI，SHA-256 `e0ae0da57268cad2eb8c8b386e4c27553edb6d63e763e979cea1e84612f4b20c`。脚本设至多四核亲和性、单进程地址空间上限 8 GiB，不是全机 cgroup 限额。预检 6.772 秒生成 6 张、裁剪和核验 5 项、导出 5 包共 5 张；仅证明负载路径可跑。未使用真实 GPU 或生产图库。

连续长测请分别将秒数设为 1800、7200、28800，单独保留 JSONL 和 stderr。例如：

```sh
python3 scripts/bdm_mixed_soak.py --bdm "$BDM_TEST_BIN" --seconds 1800 --interval 10 --export-every 4
```

本次登记时 1800 秒基线未取得终态；不将单点监控计为通过。其他时长、完整候选、GUI 帧耗时和百万全选对照均须另验。每次检查进程未重启、实测时长达标、导出批数与图片数均大于零、已核任务与裁剪数相同、数据库和退出检查通过。仅有短测不可报告 P50/P95 或声称优化。
