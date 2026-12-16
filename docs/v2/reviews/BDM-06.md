# BDM-06 删除保护独立审查

**结论：CHANGES_REQUESTED。禁止合并和发布。** 视觉双信号已不会自行删除候选；但人工复核、旧日志挂起、解除挂起、提交失败恢复四个场景未通过。不能把“已停止自动删图”视为“全部删除入口安全”。

- 审查人：BDM-58 数据安全岗，未参与 BDM-06 代码开发。
- 审查对象：[Draft #38 → integration/backend](https://github.com/haotemans/booru-dataset-manager/pull/38)，远端 `4bcafa116356a8fa68073be2a7b6250a6090bc69`。实际执行的本地提交 `a596c4617c35f98cb1db88715e8da1c3268e486b`，树 `a0b29ac1463651a60ec45c0a3b5483f5782c4f95`。远端与本地提交号不同，按相同源码树追踪。
- 对照基线：`a04bb3328447240d04526cf09120cf06c6d239c6`。审查范围包括五个改动文件、桌面删除入口、Agent 工具、SQLite 关联约束。下列问题含基线遗留，不代表均由本 PR 引入。
- 环境：隔离 Linux x86_64，Rust/Cargo 1.100.1，离线锁定依赖，两个测试线程。每个用例使用独立临时目录、合成 800×800 PNG、临时 SQLite。不触及生产库、网络、外部模型或云备份。

## 证据与判定

在原始待审树上，`workflow_tests` 45 通过、0 失败、1 忽略（真实 DINOv3 模型未安装运行）、162 未选。已验证旧任务恢复仅登记相似候选、其他删除不会顺带执行历史日志、启动同步跳过挂起行、未追踪文件和已变化的工作图会被拒绝。

在同一树的测试副本中仅追加[独立测试模块](BDM-06-cases.rs)，5 个场景 **1 通过、4 失败**（208 项未选，进程退出码 101）。覆盖的是数据一致性，不是模型准确性或 Windows 实机。

| ID | 独立测试名 | 观察结果 | 判定 |
| --- | --- | --- | --- |
| 58-06-A | `dual_match_preserves_reviewed_captions_and_source_owners` | 两个 SHA 不同、像素相同的 PNG；真实 pHash 与合成绑定向量双命中，生成一个 pending 候选；两份不同的非空 Caption、已审核标记、来源归属与集合均保留 | 通过 |
| 58-06-B | `manual_pair_must_not_drop_newer_sidecar` | 图像哈希未变，但确认前 TXT 已改。返回 `rejected=false, caption_exists=false, image_exists=false` | P0，丢失手改文本 |
| 58-06-C | `held_tags_must_survive_normalization` | 旧版已转移来源及文本。启动恢复保留唯一手工标签，随后普通规范化仍覆盖：`held manual tags changed` | P0，挂起未隔离写入 |
| 58-06-D | `legacy_remap_must_not_be_cleared_by_recreating_tags` | 来源仍属于另一张图，普通规范化重建标签后，`released=true, held=[]` | P0，误解除挂起 |
| 58-06-E | `late_commit_failure_must_not_orphan_media` | 合成的延迟引用约束令提交失败。数据库回滚后仍有记录，恢复后 `held=[1], original_exists=false` | P0，数据库无法回滚文件移除 |

## 退回事项

以下简写路径均相对 `crates/infrastructure/src/`，行号按上述源码树。

1. **B：确认范围不完整。** `workflows.rs:126–178, 687–735, 836–863` 核验工作图，按文件名放行侧车与部分归档。第二次重读目录没有比对第一次已确认的完整清单。应绑定受管根、实体、来源与引用版本、工作图和归档、各侧车存在性与摘要。人工确认后有任何变化，保留两端并要求重新预览。对现有外部修改不应以数据库文本直接覆盖。
2. **C：挂起不是写保护。** `ingest.rs:515–535` 和 `workflows.rs:514–540` 只保护两处启动逻辑；`workflows.rs:361–426, 541–575` 普通写入仍可发布。统一在同一事务内对挂起项拒绝写入，覆盖规范化、Agent 与 AI 共用的 `stage_text`，并核查裁剪、覆盖及修复类写入。只允许专门的人工对账流程。
3. **D：解除条件不足。** `workflows.rs:970–1021` 只看工作图和当前文本，缺失 Caption 与空文本还可能等价。必须确认来源键、收藏关系、文本历史、原件档案及一致性；旧版缺乏可信逆映射时继续挂起，提供人工核对/备份恢复入口。不能以自动重建的标签证明来源已修复。
4. **E：不可逆操作早于提交。** `workflows.rs:862–908` 在事务中按路径逐个移除，之后才提交；数据库回滚不会撤销文件系统操作。挂起记录不是原件备份。先检查有效引用，保护仍在使用的原件；采用同卷、可恢复的隔离移动，持久化意图和身份后再变更数据库，失败或重启恢复旧位置且拒绝覆盖；物理清理独立受审。无法安全隔离时拒绝操作。逐个验证文件占用、磁盘满、提交失败、进程中断以及重入。

**额外静态风险，尚未动态复验：**

- 两次预检与最终逐路径移除之间仍存在检查与执行时间差，数据库锁不能约束外部文件修改。保留项也应在最终变更前复核，不得把重读工作图一次等同于无竞争保证。
- `apps/desktop/src/collections.rs:143–189` 传递媒体 ID 集合而非带版本的预览；`agent/tools.rs:1185–1307` 与 `agent/state.rs:59–91` 的永久删除入口尚需与 43/46 联合复验。原有普通写权限和调用方确认参数不能替代独立、限定范围的高风险审批。拒绝决定失效后不得退化为普通删除。
- 目前挂起查询、人工保留未接入桌面恢复面板，未做 Windows 目录、中文文件名、占用、断电实机和多进程压力验收。

## 复现与复验门槛

从包含本报告的检出根目录执行，预先获取待审提交并准备锁定依赖；只对新建的一次性工作树注入测试，不修改被审分支或生产源码。复验修正版本时替换 `candidate`，记录新提交及对应树。未修复的此次候选预期第二次运行返回非零。

```sh
set -eu
candidate=4bcafa116356a8fa68073be2a7b6250a6090bc69
cases="$PWD/docs/v2/reviews/BDM-06-cases.rs"
scratch=$(mktemp -d)
git worktree add --detach "$scratch/check" "$candidate"
cd "$scratch/check"
git rev-parse HEAD 'HEAD^{tree}'
export CARGO_TARGET_DIR="$scratch/target"
cargo test --locked --offline -p bdm-infrastructure --lib -- workflow_tests --test-threads=2
test ! -e crates/infrastructure/src/review58.rs
cp "$cases" crates/infrastructure/src/review58.rs
printf '\n#[cfg(test)]\nmod review58;\n' >> crates/infrastructure/src/lib.rs
cargo test --locked --offline -p bdm-infrastructure --lib -- review58:: --test-threads=2
```

测试附件 SHA-256：`1babf14b95d642db22ba2fdba71270c5556909f39f213244fa59794d80ab514f`。合成向量、旧版中断状态、提交故障仅用于设置夹具；业务操作通过 `visual::run`、`resolve_candidate`、`normalize_media`、`keep_interrupted_deletion`、`delete_media` 和恢复入口执行。

**修复提交：待提供。复核：未通过。** 不得改弱断言或仅隐藏错误。复验要求五项全过、既有回归无新增失败、跨进程变化及所有写入口均有对应保护证据；集成负责人核实引用/审批及 Windows 验证后另行判定是否可发布。
