"""Cross-check a trusted GitHub PR, CI run, job list and artifact snapshot offline.

This checks evidence *metadata*, not package bytes, effective approvals or permission
to merge. Branch routing and live refs are the responsibility of bdm_branch_guard.
"""

import argparse
import json
from pathlib import Path
import re
import sys


REPO = "haotemans/booru-dataset-manager"
REPO_ID = 1426399048
WORKFLOW_ID = 390070228
REQUIRED = {"check (ubuntu-latest)", "check (windows-latest)", "check-modelscope", "build-windows",
            "windows-gui"}
WINDOWS_STEPS = (
    "Run cargo build --release --locked -p bdm-desktop -p bdm-agent",
    "Stage Windows x64 package and bind checksums to tested commit",
    "Upload Windows package",
    "Download the just-uploaded package into an empty directory",
    "Verify retrieved payload and run the packaged CLI offline",
    "Verify batch transfer with the downloaded Windows package",
)
GUI_STEPS = (
    "Download the Windows package for GUI verification",
    "Verify the Windows package before GUI launch",
    "Verify native GUI capture from downloaded Windows EXE",
    "Upload Windows GUI evidence",
)


class Blocked(Exception):
    pass


def require(ok, message):
    if not ok:
        raise Blocked(message)


def passed(item):
    return item["status"] == "completed" and item["conclusion"] == "success"


def entries(data, name):
    values = data[name]
    require(isinstance(values, list) and data.get("total_count", len(values)) == len(values),
            "清单不完整，需要重新抓取所有分页")
    return values


def inspect(pr, run, jobs, artifacts, *, number, sha, run_id):
    require(number > 0 and run_id > 0 and re.fullmatch("[0-9a-f]{40}", sha)
            and sha != "0" * 40, "需要独立登记的 PR 号、完整 SHA 和运行编号")
    # Support the GitHub REST payload and the connector's equivalent projection.
    rest = isinstance(pr["head"], dict)
    if rest:
        branch, candidate = pr["head"]["ref"], pr["head"]["sha"]
        source = pr["head"]["repo"]["full_name"]
        url = pr["html_url"]
    else:
        branch, candidate = pr["head"], pr["head_sha"]
        source, url = pr["head_repo_full_name"], pr["url"]
    require(pr["number"] == number and url == f"https://github.com/{REPO}/pull/{number}"
            and source == REPO and candidate == sha, "PR 身份或头提交不符")
    require(run["id"] == run_id and run["workflow_id"] == WORKFLOW_ID
            and run["jobs_url"] == f"https://api.github.com/repos/{REPO}/actions/runs/{run_id}/jobs"
            and passed(run), "不是指定提交的成功 Rust CI 运行")
    # REST includes event, SHA, branch, PR and attempt. A projected run has none
    # of these: require the collector to query by event + SHA and report the limit.
    if rest:
        require(run["event"] == "pull_request" and run["head_sha"] == sha
                and run["head_branch"] == branch and run["run_attempt"] > 0
                and any(link["number"] == number and link["head"]["sha"] == sha
                        for link in run["pull_requests"]), "运行与 PR 不匹配")
    else:
        require(not {"event", "head_sha", "head_branch", "run_attempt", "pull_requests"} & run.keys(),
                "不接受混用的原始数据与字段投影")
    job_list = entries(jobs, "jobs")
    by_name = {job["name"]: job for job in job_list}
    # This named job is reserved for an explicit dispatch on a frozen SHA.
    # Its absence on old PRs and skip on new PRs are not soak evidence.
    def expected_pr_result(job):
        if job["name"] == "v5-mixed-soak-7200":
            return job["status"] == "completed" and job["conclusion"] == "skipped"
        return passed(job)

    require(REQUIRED <= by_name.keys() and len(by_name) == len(job_list)
            and all(job["run_id"] == run_id and expected_pr_result(job) for job in job_list),
            "CI 作业缺失、重复、跨运行或未通过")
    for name, required in [("build-windows", WINDOWS_STEPS), ("windows-gui", GUI_STEPS)]:
        job = by_name[name]
        if rest:
            require(job["run_attempt"] == run["run_attempt"], f"{name} 并非本次尝试")
        steps = [step["name"] for step in job["steps"] if passed(step) and step["name"] in required]
        require(steps == list(required), f"{name} 缺少成功步骤或顺序错误")
    artifact_list = entries(artifacts, "artifacts")

    def checked(name):
        items = [a for a in artifact_list if a["name"] == name]
        require(len(items) == 1, f"{name} 产物缺失或重名")
        item = items[0]
        origin = item["workflow_run"]
        require(origin["id"] == run_id and origin["repository_id"] == REPO_ID
                and origin["head_repository_id"] == REPO_ID and origin["head_sha"] == sha
                and origin["head_branch"] == branch, f"{name} 产物不是此运行、仓库、分支和提交")
        require(item["expired"] is False and type(item["id"]) is int and item["id"] > 0
                and item["size_in_bytes"] > 0 and re.fullmatch("sha256:[0-9a-f]{64}", item["digest"]),
                f"{name} 产物过期、空文件或校验信息不完整")
        return item

    package, gui = checked("bdm-desktop-windows"), checked("bdm-windows-gui-smoke")
    require(package["id"] != gui["id"], "Windows 程序包和 GUI 证据包 ID 重复")
    return {"pr": number, "head": sha, "run": run_id, "artifact": package["id"],
            "gui_artifact": gui["id"], "gui_digest": gui["digest"],
            "zip_digest": package["digest"], "scope": "ci_metadata_only", "event_and_attempt_checked": rest}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--pr", required=True, type=int)
    parser.add_argument("--sha", required=True)
    parser.add_argument("--run", required=True, type=int)
    args = parser.parse_args()
    try:
        evidence = [json.loads((args.directory / f"{name}.json").read_text(encoding="utf-8-sig"))
                    for name in ("pr", "run", "jobs", "artifacts")]
        report = inspect(*evidence, number=args.pr, sha=args.sha, run_id=args.run)
    except Blocked as error:
        print(str(error), file=sys.stderr)
        return 1
    except (OSError, KeyError, TypeError, ValueError, AttributeError):
        print("无法完整读取预期的 GitHub 证据", file=sys.stderr)
        return 1
    print(json.dumps(report, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
