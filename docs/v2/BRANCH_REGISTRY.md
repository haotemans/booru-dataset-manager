# BDM V2 分支登记与只读校验

负责人：59。这里记录可复核的阶段快照，不把计划分支、草稿 PR 或本地提交算成集成。持续状态由工程台账与 PR 登记表跟进。仓库为 [haotemans/booru-dataset-manager](https://github.com/haotemans/booru-dataset-manager)。

## 阶段 0 取证

2026-12-16，启动时远端有 20 个分支，30 个历史 PR 头；建立团队分支并创建 #31、#32 后，第二次取证为 32 个分支、32 个历史 PR 头。PR 头包括历史关闭记录，**不是**开放 PR 数。两次快照中原有 20 个分支均未变化。开发基线 `main` = [a04bb3328447240d04526cf09120cf06c6d239c6](https://github.com/haotemans/booru-dataset-manager/commit/a04bb3328447240d04526cf09120cf06c6d239c6)，已含 #26。

| 已复核的开放草稿 | 远端来源 | 目标 | 取证时的头 SHA |
|---|---|---|---|
| [#29](https://github.com/haotemans/booru-dataset-manager/pull/29) | codex/bdm-human-agent-handoff | main | `e4d25cb02a79c1cb4d83ce0ffa12a8150559bd43` |
| [#30](https://github.com/haotemans/booru-dataset-manager/pull/30) | codex/bdm-portable-batch | codex/bdm-human-agent-handoff | `f50dc08d5d3ad19a61bb4e02e9346c4664404088` |
| [#31](https://github.com/haotemans/booru-dataset-manager/pull/31) | feature/bdm-00-cloud-development-policy | integration/qa | `b159c5bc489d4428e29c29688a26424b35d75a94` |
| [#32](https://github.com/haotemans/booru-dataset-manager/pull/32) | feature/bdm-61-integration-ledger | integration/bdm-v2 | `6ae863f7e2fffbd0d3be7fe743584a76664b6283` |

#29 是人工与 Agent 接力；#30 是叠加在 #29 上的便携批次功能，基底不是 main。只读保留，不改投、不覆盖、不关闭。需要复用时先比较各自相对基底的净差异，避免重复导入 #29。#31 和 #32 用 GitHub PR 对象、远端 refs 及实际 Git 历史三方核对：各自领先 1、落后 0，仍是草稿；不是 CI 或独立验收结论。

## 分支路由与所有权

第二次快照中以下 9 个团队分支和总分支 `integration/bdm-v2` 均实际指向上述基线。任务名使用 `feature/bdm-XX-短名` 或 `fix/bdm-XX-短名`，XX 两位，短名用小写字母、数字和单连字符。禁止直推团队或总分支。

| 编号 | 唯一目标 | 用途 |
|---|---|---|
| 01–04 | integration/core | 架构与数据库 |
| 05–12 | integration/backend | 核心业务 |
| 13–17 | integration/providers | 图源与队列 |
| 18–22 | integration/ai | 分析、去重与标注 |
| 23–26 | integration/resources | 资源管理 |
| 27–40 | integration/frontend | 桌面 |
| 41–48 | integration/agents | Agent 协同 |
| 49–50 | integration/cloud | 魔搭 |
| 51–64 | integration/qa | 测试、审查、集成与交付 |

团队 PR 只指向总分支。总分支只向 main 发起最终人工复核 PR，**不授权合并**。仅允许以上 #31、#32 两个具名例外：#31 只能改根目录 AGENTS.md；#32 只能改 docs/v2 直属的英文、数字、连字符或下划线文件名的 Markdown 台账，不得夹带代码、删除文件或用符号链接替代。第 61 岗的其他分支照常进 qa。

## 可复现操作

以下用 Bash，在仓库根目录运行。使用新鲜的可信 GitHub 数据，完整历史或至少要有基线、基底和头之间的全部提交。工具只读给定快照及本地 Git 对象，不读 Token，不推送、不合并、不批准 PR。空快照、未知对象、过时的 PR 证据、分支不符、非快进等以非零状态阻断。

```bash
set -eu
tmp=$(mktemp -d)
repo=haotemans/booru-dataset-manager
git ls-remote --refs "https://github.com/$repo.git" 'refs/heads/*' 'refs/pull/*/head' > "$tmp/refs"
python3 scripts/bdm_branch_guard.py --refs "$tmp/refs" inventory

# 仅在拟推送的任务分支，提交完成后做本地预检；不是推送命令。
python3 scripts/bdm_branch_guard.py --refs "$tmp/refs" preflight \
  --head feature/bdm-59-branch-registry --base integration/qa --sha "$(git rev-parse HEAD)"

# 复核指定 PR；PR 与 EXPECTED_SHA 由独立登记表给出。检查前另行取齐对应 Git 对象。
gh api "repos/$repo/pulls/${PR:?}" > "$tmp/pr.json"
python3 scripts/bdm_branch_guard.py --refs "$tmp/refs" pr \
  --event "$tmp/pr.json" --sha "${EXPECTED_SHA:?}"
python3 -B -m unittest discover -s tests -p 'test_bdm_branch_guard.py' -v
```

- `inventory` 只盘点，空缺集成分支显示 null。命中候选前缀不代表归属获准。首次同名分支必须先核对登记表、PR、远端历史与实际负责人，不能只依靠快进检查。
- `preflight` 绑定当前工作树的分支、完整提交和预期基底；不允许 main 或集成分支作为拟推送分支。工具不是 Git 服务端保护；检查与实际请求之间可能有更新，应重新读远端，不使用强推。无推送权限时保留相对精确基线的完整补丁及 SHA-256，登记缺口，不算远端交付。
- `pr` 接收 GitHub REST PR 对象或 Actions 的 pull_request 事件，核对同仓、开放状态、流向、两端 SHA、PR 头和独立预期 SHA。仅总 PR 路径另加 `--final-review`。结果 `behind > 0` 只表示存在落后，不阻止保存独立进度；集成前先同步、重测、复审。输出不证明差异正确、审批有效或 Windows 构建成功。
- 终端复验：13 项离线自动化用例，用临时仓库验证真实 Git 历史；#31、#32 另以实际 REST 数据复查。没有运行用户图库、Windows GUI 或付费模型。撤回此工具不需要迁移任何业务数据。
