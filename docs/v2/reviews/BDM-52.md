# BDM-52 文件故障注入：第一批

**结论：部分通过，不能放行。** 这是独立合成测试，不修改运行代码、迁移、CI 开关或仓库依赖。原件与 TXT 反向污染、断点导出误报完整、旧版透明图归档未核验均须修复。这里的导出缺陷独立存在于主分支基线，不是 BDM-06（#38）删除路径造成，亦不能代替该 PR 的复审。

- 审查人：BDM-52；执行环境：隔离云端 Linux x86_64，Rust/Cargo 1.100.1，锁定依赖，离线。主分支基线 `a04bb3328447240d04526cf09120cf06c6d239c6`。
- 夹具：每个用例独立临时目录、SQLite、程序生成的 96×96 PNG、测试文本。图源仅为写入合成字节的测试实现，不产生网络请求。不使用个人图库、模型、凭据或远程帐户。
- 强杀由父进程对特定测试进程执行，等待可观察检查点，不用固定延迟推断阶段。进程退出不等同存储设备断电；本次不证明磁盘写缓存、跨卷源清理或 Windows 语义。

## 默认回归

`crates/infrastructure/tests/transaction_faults.rs` 在 `cargo test --workspace --locked` 自动执行，无忽略项。复用公开接口，未使用生产代码中的测试钩子。以下四项在基线均通过，重新执行四线程并发测试 20 轮，20/20 轮无失败。还在 BDM-05 首次候选树 `34fa5bc20fe0867f53d5acac5abe962e71d765d0`（本地提交 `08c3c29288d9517fb4b250b0c92c262bc05223d0`）独立运行，4/4 通过。不同树与重复执行不重复计入用例数。

| 场景 | 触发条件 | 判定 |
| --- | --- | --- |
| 52-A 下载中断 | 下载器已写入一半字节并同步，提交意图前强杀 | 重启不发布半图，不认领遗留目录中的未知资料；重新下载成功后再请求不重复下载，库内一条记录 |
| 52-B 侧车写入中断 | 独立连接持有回滚日志模式读事务，观察新 Caption 暂存完成，提交前强杀写进程 | 旧 TXT、当前数据库文本、原图 SHA-256 均保留；再写入成功，进程锁释放 |
| 52-C 导出中断 | 两张图中第一对持久化后，进度回调内强杀 | 重启识别中断且游标为 1；重启前未发布整批完成报告。恢复后保存两对图文，修改新建训练副本不反向更改受管原图和 TXT |
| 52-D 目标占用 | 本地导入的目标目录预置另一文件的硬链接及独立 TXT | 导入拒绝；外部原件、目标文件、同名 TXT、待导入源均未改，未登记媒体 |

每项最后检查 SQLite 完整性、外键和导入日志。52-C 仅证明新建目标和未变更的断点可恢复，不能推广到已有链接或已变化的断点。

```sh
cargo fmt --all -- --check
cargo test --offline --locked -p bdm-infrastructure --test transaction_faults -- --test-threads=4
cargo clippy --offline --locked -p bdm-infrastructure --test transaction_faults --no-deps -- -D warnings
```

## 独立阻断探针

以下为单独的审查附件，不属于四项默认通过的回归。没有通过降低断言、移除已有测试或标记忽略解决这些缺陷。修复负责人应在对应实现 PR 内加入永久回归并由非作者基于新树重测。

| 编号 | 测试树与场景 | 观测结果 | 要求 |
| --- | --- | --- | --- |
| 52-E/F | 主分支基线，导出目录预置指向受管图片或 Caption 的同字节硬链接 | 0/2。两次均返回 completed；修改训练目录文件后受管原件同步变更 | **P0，BDM-12**。目标和原件须物理隔离。对图片、文本和目录路径检查硬链接、符号链接、目录联接，复用前和发布时防止替换。不能证明安全时拒绝发布 |
| 52-G/H | 主分支基线，第一对导出后正常暂停，移除首图或替换为另一张同尺寸有效 PNG，再重启续跑 | 0/2。两次均把不完整或错误批次标为成功 | **P0，BDM-12**。校验所有已接受的图片与 TXT 的存在、身份和哈希，缺件需校验后补回或拒绝，外部改写不得覆盖。校验前不发布成功报告 |
| 52-I/J | BDM-05 上述候选树，透明 PNG 扁平化后，通过 SQLite 触发器令媒体登记失败。改变归档原件但保留完好工作图 | 1/2。新 PublishV1 可拒绝、修复后仅提交一次；模拟旧 v7 的裸 StoredMedia 日志却返回成功 | **P0，BDM-05**。旧日志有 source_sha256 且与工作图不同时，必须核验存档、拒绝缺失或篡改；无依据不得声明原件已验证 |

定位：`crates/infrastructure/src/export.rs` 的 `write_managed_pair` 只按已存字节决定是否重写；`run` 从已存游标继续；`export/report.rs` 的 `Entry::inspect` 校验文本而未复核已完成图片；`export/annotations.rs` 的 `write_index` 会跳过缺图。BDM-05 的 `ingest/publication.rs::replay_import` 对旧载荷只验证工作图及预览存在，未覆盖另一份归档原件。

### 隔离复验命令

在含本报告的检出中运行。每次使用新建的临时工作树，预先取回审查提交。在 BDM-05 选用 GitHub 候选提交时核实其树与报告相同；若测试修复版，另记新树及提交，不沿用旧结果。

```sh
set -eu
src="$PWD"
scratch=$(mktemp -d)
candidate=a04bb3328447240d04526cf09120cf06c6d239c6
probe=BDM-52-export-alias
# 复验透明图改为 BDM-05 对应提交，并设 probe=BDM-52-archive。
git worktree add --detach "$scratch/check" "$candidate"
cd "$scratch/check"
git rev-parse HEAD 'HEAD^{tree}'
mkdir -p crates/infrastructure/tests
out=crates/infrastructure/tests/fault_review.rs
test ! -e "$out"
cat "$src/crates/infrastructure/tests/transaction_faults.rs" \
    "$src/docs/v2/reviews/$probe.rs" > "$out"
cargo test --offline --locked -p bdm-infrastructure --test fault_review
```

未修复的基线导出探针预期 4 个失败，BDM-05 首次候选的归档探针预期 1 个失败；两个命令都应返回非零。只在隔离测试目录运行。真实断电、磁盘耗尽、外接盘断开、Windows 文件占用与目录联接、跨卷源清理、模型与云端同步仍缺独立证据。后续测试应与 BDM-05、07、11、12、23、49、51、53 和 58 的专项复验区分。
