"""Read-only BDM V2 branch and PR checks. No fetch, push, merge or GitHub write."""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys


REPOSITORY = "haotemans/booru-dataset-manager"
BASELINE = "a04bb3328447240d04526cf09120cf06c6d239c6"
TOTAL = "integration/bdm-v2"
LEDGER = "feature/bdm-61-integration-ledger"
POLICY = "feature/bdm-00-cloud-development-policy"
TEAMS = {
    4: "core", 12: "backend", 17: "providers", 22: "ai", 26: "resources",
    40: "frontend", 48: "agents", 50: "cloud", 64: "qa",
}
INTEGRATIONS = {f"integration/{team}" for team in TEAMS.values()} | {TOTAL}


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def target(head):
    if head == TOTAL:
        return "main"
    if head == LEDGER or head in INTEGRATIONS:
        return TOTAL
    if head == POLICY:
        return "integration/qa"
    match = re.fullmatch(r"(?:feature|fix)/bdm-([0-9]{2})-[a-z0-9]+(?:-[a-z0-9]+)*", head)
    require(match and 1 <= int(match[1]) <= 64, "不是授权的 BDM V2 来源分支")
    return "integration/" + next(team for end, team in TEAMS.items() if int(match[1]) <= end)


def parse_refs(text):
    refs = {}
    for line in text.splitlines():
        sha, sep, ref = line.partition("\t")
        require(sep and re.fullmatch(r"[0-9a-f]{40}", sha) and sha != "0" * 40,
                "快照缺少完整提交 SHA")
        require(re.fullmatch(r"refs/(?:heads/\S+|pull/[1-9][0-9]*/head)", ref),
                "快照只能包含分支和 PR 头")
        require(ref not in refs, "快照含重复引用")
        refs[ref] = sha
    require("refs/heads/main" in refs, "快照缺少 main")
    return refs


def inventory(refs):
    branches = {ref[11:]: sha for ref, sha in refs.items() if ref.startswith("refs/heads/")}
    integrations = {name: branches.get(name) for name in sorted(INTEGRATIONS)}
    tasks = {name: sha for name, sha in branches.items()
             if name.startswith(("feature/bdm-", "fix/bdm-"))}
    return {"main": branches["main"], "branches": len(branches),
            "pr_head_refs": len(refs) - len(branches),
            "integrations": integrations, "task_candidates": tasks}


def git(*args):
    # Never resolve a missing object by contacting a partial clone's remote.
    result = subprocess.run(
        ["git", "--no-optional-locks", "--no-replace-objects", *args],
        env={**os.environ, "GIT_NO_LAZY_FETCH": "1", "GIT_TERMINAL_PROMPT": "0"},
        capture_output=True, text=True, timeout=30,
    )
    require(result.returncode == 0, f"Git {args[0]} 校验失败；检查本地历史、分支和基线")
    return result.stdout.rstrip("\n")


def check_history(head, base, sha):
    require(re.fullmatch(r"[0-9a-f]{40}", sha), "必须指定完整提交 SHA")
    for tip in {base, sha}:
        require(git("cat-file", "-t", tip) == "commit", "对象不是提交")
        git("merge-base", "--is-ancestor", BASELINE, tip)
    behind, ahead = map(int, git("rev-list", "--left-right", "--count", f"{base}...{sha}").split())
    require(ahead > 0, "没有未集成的提交")
    if head in (LEDGER, POLICY):
        paths = git("diff", "--no-ext-diff", "--no-textconv", "--no-renames", "--name-only",
                    "-z", f"{base}...{sha}").split("\0")[:-1]
        if head == LEDGER:
            require(paths and all(re.fullmatch(r"docs/v2/[A-Za-z0-9_-]+\.md", p) for p in paths),
                    "台账特例仅允许 docs/v2 下的 Markdown 文件")
        else:
            require(paths == ["AGENTS.md"], "开发规范特例仅允许 AGENTS.md")
        for path in paths:
            require(git("ls-tree", sha, "--", path).startswith("100644 blob "),
                    "特例不得删除文件或使用非普通文档")
    return {"head_sha": sha, "base_sha": base, "ahead": ahead, "behind": behind}


def preflight(refs, head, base, sha):
    require(target(head) == base and head not in INTEGRATIONS, "仅允许任务分支到指定团队")
    require(git("symbolic-ref", "--short", "HEAD") == head, "当前分支不匹配")
    require(git("rev-parse", "HEAD") == sha, "当前提交不匹配")
    previous = refs.get(f"refs/heads/{head}")
    result = check_history(head, refs[f"refs/heads/{base}"], sha)
    if previous:
        git("merge-base", "--is-ancestor", previous, sha)
    return {**result, "head": head, "base": base, "prior_remote_sha": previous}


def check_pr(refs, event, expected_sha, final_review=False):
    pr = event.get("pull_request", event)
    number = pr["number"]
    require(type(number) is int and number > 0 and event.get("number", number) == number,
            "PR 编号无效或不一致")
    require(pr["state"] == "open" and pr["merged"] is False, "不是开放中的 PR")
    for key in ("head", "base"):
        side = pr[key]
        require(side["repo"]["full_name"] == REPOSITORY, "PR 仓库不匹配")
        require(refs[f'refs/heads/{side["ref"]}'] == side["sha"], "分支已变化，重新取证")
    head, base = pr["head"]["ref"], pr["base"]["ref"]
    require(target(head) == base, "PR 流向错误")
    require((base == "main") == final_review, "总 PR 仅允许显式 --final-review 复核")
    require(refs[f"refs/pull/{number}/head"] == pr["head"]["sha"] == expected_sha,
            "PR 与预期提交不一致")
    result = check_history(head, pr["base"]["sha"], expected_sha)
    return {**result, "number": number, "head": head, "base": base, "draft": pr["draft"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--refs", type=Path, required=True, help="git ls-remote 快照")
    commands = parser.add_subparsers(dest="mode", required=True)
    commands.add_parser("inventory")
    before = commands.add_parser("preflight")
    before.add_argument("--head", required=True)
    before.add_argument("--base", required=True)
    before.add_argument("--sha", required=True)
    review = commands.add_parser("pr")
    review.add_argument("--event", type=Path, required=True)
    review.add_argument("--sha", required=True)
    review.add_argument("--final-review", action="store_true")
    args = parser.parse_args()
    try:
        refs = parse_refs(args.refs.read_text(encoding="utf-8-sig"))
        if args.mode == "inventory":
            data = inventory(refs)
        elif args.mode == "preflight":
            data = preflight(refs, args.head, args.base, args.sha)
        else:
            event = json.loads(args.event.read_text(encoding="utf-8-sig"))
            data = check_pr(refs, event, args.sha, args.final_review)
    except (ValueError, KeyError, AttributeError, TypeError, OSError, subprocess.SubprocessError) as exc:
        # Never print untrusted event content or Git stderr, including remote URLs.
        reason = str(exc) if type(exc) is ValueError else "证据缺失、格式不符或 Git 运行失败"
        print(json.dumps({"blocked": reason}, ensure_ascii=False), file=sys.stderr)
        return 1
    print(json.dumps({"mode": args.mode, **data}, sort_keys=True, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
