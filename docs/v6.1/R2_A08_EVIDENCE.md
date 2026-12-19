# A08 第二轮离线验收收据（不是发布批准）

## 1,024 对合成源文件

代码提交 `e3d54b797b3690ca4920934cbdc0cae1edd69302`，基线 `2f4ee2aaa311f97b022e3307bdec48c234cb216b`。复验：`python -B -m unittest discover -s tests -p 'test_bdm_v61_source_pairs.py' -v`。只生成新的私有临时目录；普通单机 Python，无额外模型依赖或编译。全部 1024 个配对的图与 TXT 各自字节唯一，先封存每对摘要，再从文件系统逐个打开读取，验证 PNG 尺寸、全部 RGB 像素、UTF-8/原始换行及物理文件身份。针对两个不同序号，先交换 PNG、复原，再交换 TXT、复原；两次都必须拒绝，再次全量验原。

Linux 实测：1/1，1024 对，2048 个唯一文件身份；PNG 合计 105505 B，TXT 合计 59392 B。配对台账 SHA256：`5750062f8945e929fb38dadd13dd7617859d8808eff2b7f8459845e6f7faca41`。拥挤云机上此完整夹具测试共 224.072 秒，不是 BDM 导入或吞吐指标。未把文件重开等同于 BDM 数据库重启；不是 1024 项产品导入、移动、源清理或 10000 项预检结果。

## 单独核验的 Windows 包

[Run 50443506046](https://github.com/haotemans/booru-dataset-manager/actions/runs/50443506046) / attempt 1 / [artifact 17292161064](https://github.com/haotemans/booru-dataset-manager/actions/runs/50443506046/artifacts/17292161064)，内嵌 commit/head 均为 `837c1a2f16973d7b7efdff49a1e01484bdcd56e7`。真实 ZIP 22711518 B，外部 Actions SHA256 为 `92fff6585c436ed8be8f44831bfc7ea3f6221bbdade57e80a5d2e564e866f699`，实读相符。比对完整白名单、14/14 项内容与来自构建收据的清单摘要；两个 EXE 均 PE32+ x64；桌面 `6c3a7890f0cc0ff5c91c692e549477537338a2cc5d41a18ee5ba1eaf0fc8b1e3`，CLI `3fb8682fbfbbb2492f90d43ec404552a7190b2ed037b682147a3deddbac4eacd`。直接检查桌面 EXE 的 RT_GROUP_ICON/1，语言 1033；六个资源 ID 引用的 PNG 按 16/32/48/64/128/256 px 分别与该 SHA 源码中对应文件的 Git blob 相符。托管 GUI job 为 DX12 CPU、无 fallback。该包不属于 `2f4ee2a`，也不证明 Explorer/任务栏/DPI/IME 或实体 Win10/11。

## 三组不可合并的失败证据

- [#158 Windows job](https://github.com/haotemans/booru-dataset-manager/actions/runs/50437044342/job/155624072212)，merge `ba34084`。两个竞争回复先断言恰一成功，再断言另一回复的错误码；实际 `tool_failed` 而非 `dataset_conflict`。后续 revision/seq 验证未抵达；不能据此认定损坏或断言唯一根因。
- [#168 Windows job](https://github.com/haotemans/booru-dataset-manager/actions/runs/50444463289/job/155648187600)，merge `b789f44`：all-kept 导出等待 5004ms，worker 记录为 export_batch/executing。
- [#169 Windows job](https://github.com/haotemans/booru-dataset-manager/actions/runs/50445332757/job/155650963468)，merge `e721919`：预算争用后的源保留导入在子进程等待 5005ms，recipe_worker=None。
- [独立诊断](https://github.com/haotemans/booru-dataset-manager/actions/runs/50448388448/job/155660658762) 在另一 SHA `d5112a4` 三轮各通过 9 个桌面用例，15.34 / 14.83 / 14.66 秒；不等于上述候选全套并发下修复或实机通过。
