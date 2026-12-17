"""Prepare isolated BDM curation jobs and collect local trial evidence. No host or model invocation."""
import argparse
from collections import Counter
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import time

import bdm_visual_eval as qa


STAGES = (20, 100, 1000)
SCHEMA = "bdm-visual-trial-v1"


def call(binary, root, op, body, *, write=False):
    env = {k: v for k, v in os.environ.items() if k.upper() in {"PATH", "SYSTEMROOT"}}
    env.update({k: str(root) for k in ("HOME", "USERPROFILE", "TMP", "TEMP", "TMPDIR")})
    cmd = [binary, op, "--catalog", root / "catalog.sqlite3", "--project-root", root,
           "--library-root", root / "library", "--input", "-"]
    if write:
        cmd.append("--allow-writes")
    child = subprocess.run(cmd, input=json.dumps(body).encode(), env=env, cwd=root,
                           capture_output=True, timeout=300)
    qa.require(not child.returncode, f"BDM {op} failed; inspect the isolated trial before retrying")
    return json.loads(child.stdout, object_pairs_hook=qa.unique_object)


def marker(root):
    qa.require(not root.is_symlink() and root.is_dir(), "expected a trial directory")
    root = root.resolve(strict=True)
    for name in ("trial.json", "catalog.sqlite3", "library"):
        path = root / name
        qa.require(not path.is_symlink() and path.resolve(strict=True).parent == root,
                   "missing or linked trial file")
    with (root / "trial.json").open("rb") as stream:
        raw = stream.read(1 << 20)
        qa.require(len(raw) < (1 << 20), "trial marker too large")
    trial = json.loads(raw, object_pairs_hook=qa.unique_object)
    shas = trial["source_sha256"]
    qa.require(trial["schema"] == SCHEMA and trial["sample_kind"] in qa.KINDS
               and trial["stage"] in STAGES and qa.is_sha(trial["plan_sha256"])
               and type(trial["job_id"]) is int and trial["job_id"] > 0
               and isinstance(shas, list) and 0 < len(shas) <= trial["stage"]
               and all(map(qa.is_sha, shas)) and len(set(shas)) == len(shas),
               "invalid trial marker")
    return root, trial


def select(samples, count, kind, priors):
    used = set()
    for path in priors:
        _, previous = marker(path)
        members = set(previous["source_sha256"])
        qa.require(previous["sample_kind"] == kind and previous["stage"] < count
                   and previous["stage"] == len(used) + len(members)
                   and not members & used and members <= samples.keys(),
                   "prior cohorts overlap, differ in kind, are missing or no longer match the source")
        used.update(members)
    qa.require(len(samples) >= count, "not enough distinct images to fill the requested cohort")
    return {digest: samples[digest] for digest in sorted(samples.keys() - used)[:count-len(used)]}


def start(args):
    started = time.monotonic()
    images = args.images.resolve(strict=True)
    root = args.trial.resolve()
    qa.require(not root.is_relative_to(images) and not args.trial.is_symlink(),
               "create a new trial outside the sample directory")
    selection = select(qa.inventory(images), args.size, args.kind, args.prior)
    if args.template:
        qa.require(not args.template.resolve().is_relative_to(root)
                   and not args.template.exists() and not args.template.is_symlink(),
                   "blank human template must be a new file outside the trial")
    root.mkdir(mode=0o700)
    (root / "library").mkdir()
    call(args.bdm, root, "init", {}, write=True)
    selected = list(selection)
    by_id = {}
    for cursor in range(0, len(selected), 64):
        batch = selected[cursor:cursor+64]
        paths = [str(images / selection[sha]) for sha in batch]
        result = call(args.bdm, root, "import_local", dict(
            paths=paths, collection="visual_trial", model="unknown", reason="local QA cohort",
            minimum_short_side=1, flatten_transparency=False), write=True)
        qa.require(result["imported_count"] == len(batch) and result["duplicate_count"] == 0
                   and len(result["items"]) == len(batch) and result["source_cleanup"] == "disabled",
                   "incomplete or duplicate import; no job submitted")
        for sha, item in zip(batch, result["items"]):
            qa.require(item["sha256"] == sha and item["id"] not in by_id,
                       "transformed or changed sample; no job submitted")
            by_id[item["id"]] = sha
    body = dict(mode="curate", outputs=["tags", "caption", "regions"],
                media_ids=list(by_id), vision_agent={"preferred_model": args.preferred_model})
    plan = call(args.bdm, root, "job_plan", dict(body, include_items=True))
    qa.require(not plan["items_truncated"] and plan["scope_count"] == len(by_id)
               and {item["media_id"]: item["sha256"] for item in plan["items"]} == by_id,
               "unexpected plan scope")
    job_id = call(args.bdm, root, "job_submit",
                  dict(body, request_id="visual-trial", expected_plan_sha256=plan["plan_sha256"]),
                  write=True)["job_id"]
    record = dict(schema=SCHEMA, sample_kind=args.kind, stage=args.size, job_id=job_id,
                  plan_sha256=plan["plan_sha256"], source_sha256=selected)
    # Publish the marker before local preflight: an interrupted preparation
    # remains inspectable and can continue using the BDM daemon, not reimport.
    with (root / "trial.json").open("x", encoding="utf-8") as out:
        json.dump(record, out)
    if args.template:
        qa.prepare(images, args.kind, args.template, selection=selection)
    preflight = Counter()
    for media_id in by_id:
        item = call(args.bdm, root, "jobs_tick", {}, write=True)
        qa.require(item.get("processed") == 1 and item["job_id"] == job_id
                   and item["media_id"] == media_id, "unexpected worker; inspect trial before resuming")
        preflight[item["stage"]] += 1
    return dict(schema=SCHEMA, sample_kind=args.kind, stage=args.size, job_id=job_id,
                plan_sha256=plan["plan_sha256"], imported=len(selected), preflight=preflight,
                previous_images_excluded=args.size-len(selected), host_started=False,
                preparation_seconds=time.monotonic()-started)


def inference(usage):
    # Never add per-write receipts to the dispatch ledger: the former overlap
    # the latter and exclude calls which failed before a successful write.
    dispatches = usage.get("dispatches")
    logged = dispatches or {}
    measured = logged.get("metrics", {})
    return dict(provider_verified=False, actual_models=None, calls=None,
                reported_models=sorted({r["model"] for r in usage["by_model_task"]}),
                bridge_dispatched=logged.get("dispatched"), bridge_unconfirmed=logged.get("unconfirmed"),
                reported_input_tokens=measured.get("input_tokens"),
                reported_output_tokens=measured.get("output_tokens"),
                reported_cost_microusd=measured.get("cost_microusd"),
                cache_hit_rate=measured.get("cache_hit_rate"), host_usage=usage)


def collect(db, info):
    """Read successful child receipts only. Never score a human-corrected queue as a prediction."""
    job = info["job_id"]
    raw, = db.execute("SELECT plan FROM agent_jobs WHERE id=?", (job,)).fetchone()
    qa.require(hashlib.sha256(raw.encode()).hexdigest() == info["plan_sha256"],
               "trial plan differs from submitted job")
    original = {i["media_id"]: i["sha256"] for i in json.loads(raw)["items"]}
    qa.require(sorted(original.values()) == sorted(info["source_sha256"]), "trial membership changed")
    live = dict(db.execute("SELECT id,json_extract(metadata,'$.sha256') FROM media"))
    qa.require(live.keys() == original.keys() and all(map(qa.is_sha, live.values())),
               "trial catalog membership changed")
    assessments, crops, saved = {}, {}, set()
    stale = set()
    # The parent work_finish receipt is deliberately excluded; the actual
    # assessment and annotation effects each have their own child receipt.
    query = """
        SELECT w.media_id, w.sha, r.response FROM agent_work w
        JOIN agent_receipts r ON w.id=r.work_id
        WHERE w.job_id=? AND r.state='complete' AND json_type(r.response,'$.assessment') IS NULL
        ORDER BY w.id, r.rowid
    """
    for ident, sha, raw in db.execute(query, (job,)):
        reply = json.loads(raw)
        if reply.get("status") == "error":
            continue
        if sha != live[ident]:
            stale.add(ident)
            continue
        if reply.get("stage") == "final" and reply.get("image_sha256") == sha:
            qa.require(ident not in assessments, "ambiguous assessment; review trial history")
            _, fields = qa.observation(reply)
            route = (reply.get("curation_route") or {}).get("queue")
            assessments[ident] = (fields, route)
        slot = reply.get("selected_crop")
        if slot in ("A", "B", "ORIGINAL"):
            preview = original[ident] if slot == "ORIGINAL" else reply["crop_comparison"][slot]["preview_sha256"]
            qa.require(ident not in crops and qa.is_sha(preview), "ambiguous crop history")
            crops[ident] = (slot, preview)
        if reply.get("expected_sha256") == sha and isinstance(reply.get("saved"), list):
            if "tags" in reply["saved"] and reply.get("verification", {}).get("sidecars_match") is True:
                saved.add(ident)
    observed = []
    screening, cropping = Counter(), Counter()
    for ident, (fields, route) in assessments.items():
        screening["special_use" if route == "special_use" else fields["decision"]] += 1
        if original[ident] == live[ident]:
            observed.append(dict(image_sha256=original[ident], **fields))
    for ident, (slot, preview) in crops.items():
        cropping[slot] += 1
        observed.append(dict(image_sha256=original[ident], crop_sha256=preview))
    # Cropped final predictions are NOT scored against the original-image labels.
    return dict(
        screening=dict(accepted=screening["keep"], rejected=screening["reject"],
                       deferred=screening["defer"], special_use=screening["special_use"],
                       no_final_receipt=len(original)-len(assessments),
                       changed_image_count=sum(live[k] != sha for k, sha in original.items()),
                       stale_work_count=len(stale)),
        cropping=dict(explicit_original=cropping["ORIGINAL"], crop_a=cropping["A"],
                      crop_b=cropping["B"], replan=None, human_review=None),
        tags_verified_on_save=len(saved)), observed


def report(args):
    root, trial = marker(args.trial)
    with closing(sqlite3.connect((root / "catalog.sqlite3").as_uri()+"?mode=ro", uri=True)) as db:
        db.execute("PRAGMA trusted_schema=OFF")
        db.execute("PRAGMA query_only=ON")
        version = db.execute("PRAGMA data_version").fetchone()
        state = call(args.bdm, root, "job_status", dict(job_id=trial["job_id"], include_usage=True, limit=1))
        health = call(args.bdm, root, "catalog_health", {})
        db.execute("BEGIN")
        details, observed = collect(db, trial)
        db.rollback()
        qa.require(version == db.execute("PRAGMA data_version").fetchone(),
                   "trial changed during report; pause writers then retry")
    count = len(trial["source_sha256"])
    qa.require(health["media"]["total"] == count == state["progress"]["total"],
               "trial counts disagree")
    if args.observations:
        with args.observations.open("x", encoding="utf-8") as out:
            for row in observed:
                print(json.dumps(dict(row, sample_kind=trial["sample_kind"])), file=out)
    annotations = health["structured_annotation_presence"]
    return dict(schema=SCHEMA, sample_kind=trial["sample_kind"], stage=trial["stage"],
                job_id=trial["job_id"], plan_sha256=trial["plan_sha256"], input_images=count,
                job_state=state["state"], stages=state["counts"],
                ingestion=dict(downloaded=None, imported=count, failed=0),
                deduplication=dict(exact_duplicates=0, near_duplicates=None, protected_variations=None),
                screening=details["screening"], cropping=details["cropping"],
                annotation=dict(tags_verified_on_save=details["tags_verified_on_save"],
                                sha_bound_short=annotations["sha_bound_short_caption_present"],
                                sha_bound_long=annotations["sha_bound_long_caption_present"],
                                sha_bound_instances=annotations["sha_bound_instances_present"]),
                editing=dict(variation_groups=None, valid_edit_pairs=None),
                resources=dict(wall_time_seconds=None, peak_memory_mb=None, average_cpu_percent=None),
                inference=inference(state["host_usage"]), production_verified=False)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_subparsers(dest="action", required=True)
    new = actions.add_parser("start", help="new isolated cohort; never starts inference")
    read = actions.add_parser("report", help="read trial evidence; pause writers first")
    for command in (new, read):
        command.add_argument("--trial", type=Path, required=True)
        command.add_argument("--bdm", type=Path, required=True, help="trusted BDM executable")
    new.add_argument("--images", type=Path, required=True, help="dedicated flat test directory")
    new.add_argument("--kind", choices=qa.KINDS, required=True)
    new.add_argument("--size", choices=STAGES, type=int, required=True)
    new.add_argument("--prior", type=Path, nargs="+", default=[], help="exclude previous stage directories")
    new.add_argument("--template", type=Path, help="new blank gold JSONL outside the trial")
    new.add_argument("--preferred-model", default="Hydrogen", help="route preference only")
    read.add_argument("--observations", type=Path, help="new original-image assessment/crop JSONL")
    args = parser.parse_args()
    try:
        args.bdm = args.bdm.resolve(strict=True)
        result = start(args) if args.action == "start" else report(args)
    except (ValueError, TypeError, KeyError, OSError, sqlite3.Error, subprocess.TimeoutExpired,
            AttributeError, RecursionError) as error:
        message = str(error) if type(error) is ValueError else type(error).__name__
        print(json.dumps({"error": message}), file=sys.stderr)
        return 2
    print(json.dumps(result, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
