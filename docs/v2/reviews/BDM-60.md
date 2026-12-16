# BDM-60｜PR 证据复核：分支守卫与 Windows 打包

2026-12-16。审查范围是 [#33](https://github.com/haotemans/booru-dataset-manager/pull/33) 与 [#34](https://github.com/haotemans/booru-dataset-manager/pull/34)，不是发布验收，也不是 GitHub 审批记录。

## 结论与证据

| 项目 | PR 头提交 | 远程树（与作者云端工作树相同） | 独立复验 |
|---|---|---|---|
| 59，分支守卫 | `2f6b813336c7f5526d1adab365d77bc7a7e13044` | `e2e2f6178d087feeb78cf204419e5cffee19057c` | [Rust CI 49730858509](https://github.com/haotemans/booru-dataset-manager/actions/runs/49730858509) 四项均通过；本次离线复跑 13/13 |
| 62，打包与回读 | `80952d3571f15435cb659d2b80f065a943c7d752` | `fd77100ee50e86eb033a1f8a07676bbc50341470` | [Rust CI 49730866505](https://github.com/haotemans/booru-dataset-manager/actions/runs/49730866505) 四项均通过；本次离线复跑 9/9 |

- **#33：本切片无阻断。** 审查 `scripts/bdm_branch_guard.py`、测试和分支表。核对同仓头、目标路由、完整 SHA、快进、基线祖先、例外分支的真实差异与文件类型。分支名和本地快照不是权限或批准证明；脚本不写远端，也不检查 CI。若快照过期需重新抓取和复核，不能强推。集成须以实际目标头重新算树。
- **#34：本切片无阻断。** 审查 `.github/workflows/ci.yml`、`scripts/bdm_windows_package.py` 及测试。工程分支和 PR 均有触发，限制为只读仓库权限；双程序与脚本白名单、PR 合并提交与头提交、运行及尝试编号、上传前校验清单以及回读后的 CLI 实际调用相互关联。Linux Xvfb 截图不能替代 Windows GUI。
- [#34 的 Windows 作业 153196415123](https://github.com/haotemans/booru-dataset-manager/actions/runs/49730866505/job/153196415123) 的 Release 构建、打包、上传、下载回读、运行 CLI 步骤均成功。[产物 16968226676](https://github.com/haotemans/booru-dataset-manager/actions/runs/49730866505/artifacts/16968226676) 归属于该头和运行，14,839,075 字节，GitHub ZIP 摘要 `sha256:7a2bc140cc49937c828408cfed585d87112953881b7741ce1979096c71a5688d`。这里只核实了 CI 作业与元数据，不声称又独立下载并复算了 EXE，也不是 V2 最终候选。
- 对照：#33 虽然 CI 全绿，仍使用旧工作流，没有回读步骤。下面的脚本对其返回非零，不能把该产物算成「已完成新版回读」。#34 元数据检查通过。两份真实证据来自按 PR 头和事件查询的 GitHub 数据投影，未含尝试编号，输出 `event_and_attempt_checked=false`。旧版工作流的历史结果保留，不追溯改判为构建失败。

## 并入团队前的复现

从隔离目录取齐上述 Git 对象。在 `integration/qa` 的 `f82ba145ad9a82f349114098477ecafdeefa3b81` 上先试合 #34，树为 `734cdb8964322e0cef8b630b784aeb46f1616897`，与 GitHub 后续 #34 合并提交 `18efc0955326a65250279a8adcf913f5c5092b68` 相同。再试合 #33，树为 `dcc7371e436f437d5e8c3c4c7cd78c1eb27ef853`，无冲突，Python 离线测试共 22/22。叠加本次证据脚本和测试后为 29/29。此处不把测试树写入远程，不把离线检查视为合并后的 CI。

```bash
set -eu
tree=$(git merge-tree --write-tree 18efc0955326a65250279a8adcf913f5c5092b68 2f6b813336c7f5526d1adab365d77bc7a7e13044)
test "$tree" = dcc7371e436f437d5e8c3c4c7cd78c1eb27ef853
dir=$(mktemp -d)
git archive "$tree" | tar -x -C "$dir"
(cd "$dir" && python3 -B -m unittest discover -s tests -p 'test_bdm*.py' -v)
python3 -B -m unittest discover -s tests -p 'test_bdm_pr_evidence.py' -v
```

## 后续 PR 取证

先按 59 的分支守卫核实分支、最新头、目标和 PR 关系。再从可信、独立登记的 PR 号、头 SHA 和运行编号出发，不从产物名猜测。以下命令只获取元数据，在项目根目录执行，原始 JSON 放在仓库外。若条目超过 100 个，应先合并所有分页并保留总数；不接受残缺清单。

```bash
set -eu
repo=haotemans/booru-dataset-manager
d=$(mktemp -d)
gh api "repos/$repo/pulls/${PR:?}" > "$d/pr.json"
gh api "repos/$repo/actions/runs/${RUN:?}" > "$d/run.json"
gh api "repos/$repo/actions/runs/$RUN/jobs?filter=latest&per_page=100" > "$d/jobs.json"
gh api "repos/$repo/actions/runs/$RUN/artifacts?per_page=100" > "$d/artifacts.json"
python3 -B scripts/bdm_pr_evidence.py "$d" --pr "$PR" --sha "${EXPECTED_SHA:?}" --run "$RUN"
```

`scripts/bdm_pr_evidence.py` 只用 Python 标准库。检查仓库、工作流、PR 头、运行、四项作业及 Windows 关键步骤、唯一产物、未过期标志和摘要形状。完整 REST 快照另核对事件、关联 PR 和 Windows 作业尝试编号；缺少这些字段的 GitHub 连接器投影仅限元数据初筛。缺失、重名、过期、分支变化、不同提交、跳过回读、取消或失败均阻断。脚本是只读检查，不判断外部授权或评审是否有效，不替代独立复审及 `BUILD.json` 与包内文件核验。工作流 ID 或关键作业名称变化时必须按新流程重新审查规则。回退只撤掉此脚本、测试和报告，不涉及数据库或用户数据。
