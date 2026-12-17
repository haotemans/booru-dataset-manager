"""Linux offline mixed-load probe, using a real BDM binary and only generated PNGs.

No network/model calls. Scripted decisions exercise crop evidence and storage;
they do not measure visual accuracy, GUI memory or Hydrogen. This keeps a
single daemon alive throughout the run and overlaps ingestion with production.
"""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import re
import sqlite3
import struct
import subprocess
import sys
import tempfile
import time
import zlib

if sys.platform == "linux":
    import resource

if __package__:
    from .bdm_daemon_soak import emit, proc_sample
else:
    from bdm_daemon_soak import emit, proc_sample


MODEL = "offline_mixed_fixture"
CAPTION = "A flat patterned square."
# Fixed protocol identifiers only. Neither a free-form error message nor an
# identifier-shaped string supplied by a child process belongs in the receipt.
PUBLIC_FAILURES = {
    "code": frozenset({
        "tool_failed", "invalid_arguments", "plan_changed", "read_only",
        "stale_image", "annotation_conflict", "lease_lost", "media_leased",
        "recovery_required", "invalid_transition", "idempotency_conflict",
        "stale_annotation_details", "permission_denied", "confirmation_required",
        "recipe_final_revision_changed", "wrong_stage_or_lease", "invalid_finish",
    }),
    "error_kind": frozenset({
        "permission_denied", "authentication", "invalid_request", "conflict", "disk_full",
        "network", "timeout", "rate_limited", "cancelled", "database_busy",
        "incompatible_schema", "integrity", "analysis", "storage",
    }),
}


def fixture(serial):
    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    color = (serial * 0x9E3779 & 0xFFFFFF).to_bytes(3, "big")
    row = b"\0" + b"\xe0" * (32 * 3) + color * 960 + b"\xe0" * (32 * 3)
    return (b"\x89PNG\r\n\x1a\n" +
            chunk(b"IHDR", struct.pack(">IIBBBBB", 1024, 1024, 8, 2, 0, 0, 0)) +
            chunk(b"IDAT", zlib.compress(row * 1024)) + chunk(b"IEND", b""))


def require(value, message):
    if not value:
        raise RuntimeError(message)


class CliFailure(RuntimeError):
    def __init__(self, operation, result):
        self.fields = dict(operation=operation, returncode=result.returncode)
        try:
            reply = json.loads(result.stdout) if len(result.stdout) <= 16384 else None
        except (ValueError, RecursionError):
            reply = None
        if isinstance(reply, dict) and reply.get("status") == "error":
            for key, allowed in PUBLIC_FAILURES.items():
                value = reply.get(key)
                if isinstance(value, str) and value in allowed:
                    self.fields[key] = value
        super().__init__(f"{operation}: CLI exited {result.returncode}, "
                         f"{self.fields.get('code', 'no_public_error_code')}/"
                         f"{self.fields.get('error_kind', 'unknown_error_kind')}")


class CliTimeout(RuntimeError):
    def __init__(self, operation):
        self.fields = dict(operation=operation, error_kind="timeout")
        super().__init__(f"{operation}: CLI timed out")


def space_sample(path):
    try:
        fs = os.statvfs(path)
        return dict(available_bytes=fs.f_bavail * fs.f_frsize, available_inodes=fs.f_favail)
    except OSError:
        return None


def export_observation(db):
    """Sample on the same read-only connection; not an internal export fence."""
    try:
        return sqlite3.connect(db.as_uri() + "?mode=ro", uri=True, timeout=0.05)
    except sqlite3.Error:
        return None


def catalog_signals(observer):
    if observer is not None:
        try:
            # Exhaust both cursors; don't hold any read lock across publication.
            (version,), = observer.execute("PRAGMA data_version").fetchall()
            heartbeat = observer.execute("SELECT heartbeat FROM agent_daemon WHERE id=1").fetchall()
            return version, heartbeat
        except (sqlite3.Error, ValueError):
            pass  # Bounded diagnostics must not alter the original failure.
    return None


def publish_recipe(cli, request, db, context):
    observer = export_observation(db)
    try:
        before = catalog_signals(observer)
        return cli("gallery_recipe", request, write=True)
    except Exception:
        after = catalog_signals(observer)
        # These are whole-call observations, not an assertion of why the CLI
        # refused publication or when, within the call, the commit occurred.
        if before is not None and after is not None:
            context["export_observation"] = {
                "catalog_changed_during_call": before[0] != after[0],
                "daemon_heartbeat_changed_during_call": before[1] != after[1],
            }
        raise
    finally:
        if observer is not None:
            observer.close()


def failure_receipt(root, started, context, error):
    path = context.pop("export_path", None)
    details = dict(failure_type=type(error).__name__, space_after=space_sample(root))
    if isinstance(error, (CliFailure, CliTimeout)):
        details.update(error.fields)
    if isinstance(error, OSError):
        details["errno"] = error.errno
    if path is not None:
        # Only the synthetic destination; never enumerate the user's library,
        # include absolute paths, or save raw CLI output/diagnostics.
        try:
            details["export_state"] = dict(
                plan=(path / "plan.json").is_file(),
                manifest=(path / "manifest.json").is_file(),
                parts=sum(entry.is_dir() and re.fullmatch(r"part-\d{6}", entry.name) is not None
                          for entry in path.iterdir()),
            )
        except OSError as inspection:
            details["export_state_errno"] = inspection.errno
    work_id = context.pop("finish_work_id", None)
    if type(work_id) is int and type(context.get("cycle")) is int:
        details["finish_state"] = finish_state(root / "db.sqlite3", work_id, context["cycle"])
    emit("failure", elapsed_seconds=time.monotonic() - started, **{**context, **details})


def finish_request_id(serial):
    return f"work_finish-{serial}"


def finish_state(db, work_id, serial):
    """Read only this synthetic operation's three receipts, atomically."""
    parent = finish_request_id(serial)

    def child(phase):
        fingerprint = json.dumps([work_id, parent, phase], separators=(",", ":"))
        return "finish:" + hashlib.sha256(fingerprint.encode()).hexdigest()

    try:
        with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True, timeout=0.25)) as con:
            row = con.execute("""
                SELECT w.stage, w.busy, w.lease IS NOT NULL, j.state,
                    (SELECT state FROM agent_receipts WHERE work_id=w.id AND request_id=?),
                    (SELECT state FROM agent_receipts WHERE work_id=w.id AND request_id=?),
                    (SELECT state FROM agent_receipts WHERE work_id=w.id AND request_id=?)
                FROM agent_work w JOIN agent_jobs j ON j.id = w.job_id
                WHERE w.id = ?
            """, (parent, child("assessment"), child("annotation"), work_id)).fetchone()
        if row is None:
            return {"readback": "missing_work"}
        stage, busy, has_lease, job, *receipts = row
        allowed = {"bundle", "complete", "intent", None}
        return {
            "readback": "ok",
            "stage": stage if stage in {"triage", "crop", "final", "annotation", "completed",
                                        "failed", "cancelled", "review", "deferred"} else "other",
            "busy": bool(busy),
            "has_lease": bool(has_lease),
            "job_state": job if job in {"queued", "running", "paused", "completed", "failed",
                                         "cancelled"} else "other",
            "receipts": {name: (state or "missing") if state in allowed else "other"
                         for name, state in zip(("finish", "assessment", "annotation"), receipts)},
        }
    except sqlite3.Error as e:
        code = getattr(e, "sqlite_errorcode", None)
        return {"readback": "sqlite_error", "sqlite_errorcode": code if type(code) is int else None}


def image_hash(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def handle(cli, root, media, serial, *, generate_tags, context):
    job = cli("job_submit", {"media_ids": [media["id"]], "mode": "curate", "outputs": ["caption", "tags"] if generate_tags else ["caption"],
                             "request_id": f"mixed-{serial}"}, write=True)["job_id"]
    mark = time.monotonic()
    current = root / "current.jpg"
    crop_file = root / "candidate.png"
    saved_file = root / "saved.jpg"
    for output in (current, crop_file, saved_file):
        output.unlink(missing_ok=True)
    # Status calls do not tick or replace the daemon.
    while not any(item["stage"] == "triage" for item in cli("job_status", {"job_id": job})["items"]):
        require(time.monotonic() - mark < 20, "Daemon did not prepare curation")
        time.sleep(0.1)
    view = cli("work_next", {"job_id": job, "owner": MODEL, "request_id": f"next-{serial}"},
               write=True, output=current)
    require(image_hash(current) == view["display_preview"]["sha256"], "Source preview mismatch")

    def leased(operation, work, payload, output=None):
        request_id = finish_request_id(serial) if operation == "work_finish" else f"{operation}-{serial}"
        return cli(operation, {**work, "request_id": request_id, "payload": payload},
                   write=True, output=output)

    report = {"decision": "keep", "style": "flat illustration", "retained_elements": [],
              "reason": "Scripted rectangular fixture; not a visual judgment", "model": MODEL}
    leased("work_assess", view["work"], dict(report, crop_candidate=True))
    crop = {"ratio": "1:1", "bbox_1000_xyxy": [32, 32, 968, 968],
            "reason": "Trim fixture border", "model": MODEL}
    candidate = leased("work_preview", view["work"], crop, crop_file)
    require(image_hash(crop_file) == candidate["preview_sha256"], "Crop preview mismatch")
    exact = dict(crop, preview_sha256=candidate["preview_sha256"])
    result = leased("work_apply_view", view["work"], {"crop": exact}, saved_file)
    require(result["applied"] and image_hash(saved_file) == result["display_preview"]["sha256"],
            "Saved crop inspection failed")
    finish = {"assessment": dict(report, crop_outcome="applied"),
              "annotation": {"caption": CAPTION, "model": MODEL,
                             "reason": "Scripted fixture"}}
    if generate_tags:
        finish["annotation"]["tags"] = ["abstract", "gradient"]
    context["finish_phase"] = "first_submit"
    context["finish_work_id"] = result["work"]["work_id"]
    final = leased("work_finish", result["work"], finish)
    require(final["next_stage"] == "completed", f"Curation did not complete: {final.get('annotation', final)}")
    context["finish_phase"] = "identical_replay"
    replay = leased("work_finish", result["work"], finish)
    require(final == replay, "Curation replay was not idempotent")
    context.pop("finish_phase")
    context.pop("finish_work_id")
    return time.monotonic() - mark


def verify_export(out, ids, batch_size, selection_sha256):
    """Verify the published synthetic package, not just the presence of its manifest."""
    manifest = json.loads((out / "manifest.json").read_bytes())
    require(manifest["schema"] == "bdm-global-package-v1", "Unexpected export manifest schema")
    summary = manifest["summary"]
    num_parts = (len(ids) + batch_size - 1) // batch_size
    require(summary["batch_size"] == batch_size and summary["parts"] == num_parts
            and summary["planned"] == len(ids) and summary["selection_sha256"] == selection_sha256,
            "Unexpected export manifest summary")
    require(image_hash(out / "plan.json") == manifest["plan_sha256"], "Export plan checksum")
    parts = manifest["parts"]
    part_names = {f"part-{ordinal:06}" for ordinal in range(num_parts)}
    require(len(parts) == num_parts and {path.name for path in out.glob("part-*")} == part_names
            and not any(out.glob(".bdm-part-*")), "Unexpected export shards or temporary writes")
    seen = set()
    expected = set(ids)
    for ordinal, part in enumerate(parts):
        directory = out / f"part-{ordinal:06}"
        count = min(batch_size, len(ids) - ordinal * batch_size)
        require(part["ordinal"] == ordinal and part["asset_count"] == count
                and json.loads((directory / "part.json").read_bytes()) == part, "Export part receipt")
        images = directory / "images"
        index = images / "annotations.jsonl"
        require(image_hash(index) == part["index_sha256"] and
                image_hash(images / ".bdm-manifests/annotations-index.json") == part["index_receipt_sha256"],
                "Export annotation index checksum")
        for key, folder, prefix, suffix in (
            ("receipt_sha256", directory / "snapshot", "recipe-", ".json"),
            ("snapshot_sha256", directory / "snapshot/snapshots", "", ".jsonl"),
        ):
            digest = part[key]
            require(re.fullmatch(r"[0-9a-f]{64}", digest) is not None, "Invalid receipt checksum")
            require(image_hash(folder / (prefix + digest + suffix)) == digest, "Export snapshot checksum")
        rows = index.read_text(encoding="utf-8").splitlines()
        output_names = {"annotations.jsonl", ".bdm-manifests"}
        require(len(rows) == count, "Export annotation count")
        for line in rows:
            asset = json.loads(line)
            media = asset["media_id"]
            require(type(media) is int and media in expected and media not in seen,
                    "Unexpected or duplicated exported image")
            seen.add(media)
            image, sidecar = asset["image"], f"media_{media}.txt"
            require(re.fullmatch(rf"media_{media}\.[A-Za-z0-9]+", image) is not None, "Invalid image name")
            output_names.update((image, sidecar))
            require(image_hash(images / image) == asset["image_sha256"] == asset["source_current_sha256"]
                    and asset["exported_text_kind"] == "tags"
                    and image_hash(images / sidecar) == asset["exported_text_sha256"],
                    "Export image or text checksum")
        require({entry.name for entry in images.iterdir()} == output_names, "Untracked export output")
    require(seen == expected, "Incomplete exported media set")
    return len(seen)


def export_recipe(cli, root, ids, serial, context):
    output = root / f"training-{serial:05}"
    context.update(stage="export_prepare", export_path=output, export_members=len(ids),
                   space_before_export=space_sample(root))
    output.mkdir()
    request = {"action": "inspect", "media_ids": ids, "batch_size": 2, "output": str(output),
               "recipe": {"schema": "bdm-dataset-recipe-v1", "name": "synthetic mixed soak",
                          "version": 1, "seed": 42, "validation_basis_points": 200,
                          "caption_basis_points": {"tags_only": 10000}}}
    context["stage"] = "export_inspect"
    preview = cli("gallery_recipe", request)
    require(preview["planned"] == len(ids), "Recipe preflight lost known approved fixture IDs")
    context["stage"] = "export_publish"
    delivered = publish_recipe(cli, dict(request, action="export",
                               expected_selection_sha256=preview["selection_sha256"]),
                               root / "db.sqlite3", context)
    context["stage"] = "export_verify"
    require(Path(delivered["manifest"]) == output / "manifest.json", "Unexpected recipe manifest")
    count = verify_export(output, ids, request["batch_size"], preview["selection_sha256"])
    for key in ("space_before_export", "export_path", "export_members"):
        del context[key]
    return count


def verify_changes(cli, cursor, media_id):
    """Drain only this cycle's committed prefix. Jobs alone do not prove delivery."""
    expected = {("media", "update"), ("annotation", "insert"), ("review", "update")}
    target = None
    pages = 0
    while target is None or cursor < target:
        changed = cli("changes", {"after": cursor, "limit": 128})
        if target is None:
            target = changed["head"]
        require(not changed["snapshot_required"] and changed["events"], "Missing event prefix")
        for event in changed["events"]:
            require(event["id"] == cursor + 1, "Non-contiguous events")
            if event["id"] > target:
                break
            cursor = event["id"]
            if event["entity_id"] == media_id:
                expected.discard((event["topic"], event["operation"]))
        pages += 1
    require(not expected, "Missing committed media, review or annotation event")
    return cursor, pages


def verify_persisted(check, count):
    """One terminal job, lease-free work item and current caption per cropped image."""
    totals = check.execute(
        "SELECT (SELECT count(*) FROM agent_jobs), (SELECT count(*) FROM agent_work), "
        "(SELECT count(*) FROM audit_log WHERE action='agent_crop'), "
        "(SELECT count(*) FROM text_artifacts WHERE kind='caption')"
    ).fetchone()
    require(totals == (count,) * len(totals), "Unexpected job, work, crop or caption count")
    caption_sha = hashlib.sha256(CAPTION.encode()).hexdigest()
    finalized = check.execute("""
        SELECT count(DISTINCT w.media_id) FROM agent_work w
        JOIN agent_jobs j ON j.id=w.job_id
        JOIN media m ON m.id=w.media_id
        JOIN agent_reviews r ON r.media_id=m.id
        JOIN text_artifacts t ON t.media_id=m.id
        WHERE w.stage='completed' AND j.state='completed'
          AND w.lease IS NULL AND NOT w.busy AND w.owner=?
          AND m.keep=1 AND w.sha=json_extract(m.metadata,'$.sha256')
          AND r.decision='keep' AND r.image_sha256=w.sha
          AND t.kind='caption' AND t.is_current=1 AND t.state='complete'
          AND t.content=? AND t.sha256=?
        """, (MODEL, CAPTION, caption_sha)).fetchone()[0]
    require(finalized == count, "Missing current caption, review, lease release or terminal job")
    return finalized


def measure(exe, root, args, cores, context):
    db = root / "db.sqlite3"
    library = root / "library"
    library.mkdir()
    common = ["--catalog", db, "--project-root", root, "--library-root", library]
    env = {key: str(root) for key in ("HOME", "TMPDIR", "TEMP", "TMP")}
    params = dict(env=env, cwd=root, text=True)

    def cli(operation, data=None, *, write=False, output=None):
        command = [exe, operation, *common, "--input", "-"]
        if write:
            command.append("--allow-writes")
        if output is not None:
            command += ["--output", output]
        try:
            result = subprocess.run(command, input=json.dumps(data or {}), capture_output=True,
                                    timeout=30, **params)
        except subprocess.TimeoutExpired:
            raise CliTimeout(operation) from None
        if result.returncode != 0:
            raise CliFailure(operation, result)
        return json.loads(result.stdout)

    def ingest(serial):
        source = root / "next-source.png"
        source.write_bytes(fixture(serial))
        request = {"paths": [str(source)], "collection": "mixed_fixture",
                   "reason": "offline mixed load", "model": MODEL}
        if args.export_every:
            request["general_tags"] = "abstract gradient"
        report = cli("import_local", request, write=True)
        require(report["imported_count"] == 1, "Fixture did not import exactly once")
        return report["items"][0]

    require(cli("init", write=True)["initialized"], "Initialization failed")
    context["stage"] = "daemon_ready"
    with subprocess.Popen([exe, "daemon-serve", *common, "--allow-writes"],
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, **params) as child:
        try:
            ready = time.monotonic()
            while True:
                state = cli("status")["daemon"] or {}
                if state.get("pid") == child.pid and state["owner_locked"] and state["alive"]:
                    break
                require(child.poll() is None and time.monotonic() - ready < 20, "Daemon not ready")
                time.sleep(0.1)
            emit("ready", seconds=time.monotonic() - ready, daemon_pid=child.pid)
            context.update(stage="first_ingest", daemon_pid=child.pid)
            media = ingest(1)
            begin = time.monotonic()
            baseline = proc_sample(child.pid, db)
            counters = dict(crops=0, event_pages=0, generated_images=1, exports=0, exported_images=0)
            export_ids = []
            latest = dict(baseline)
            max_rss = baseline["high_water_kib"]
            max_fd = baseline["descriptors"]
            max_wal = baseline["wal_bytes"]
            rss_sum = 0
            cursor = 0
            with ThreadPoolExecutor(max_workers=1) as pool:
                while True:
                    cycle = time.monotonic()
                    serial = counters["crops"] + 1
                    context.update(stage="produce", cycle=serial,
                                   completed_crops=counters["crops"], completed_exports=counters["exports"],
                                   next_import_joined=False)
                    pending = pool.submit(ingest, serial + 1)
                    processed_id = media["id"]
                    production_seconds = handle(cli, root, media, serial, generate_tags=args.export_every > 0, context=context)
                    context["stage"] = "join_next_import"
                    media = pending.result(timeout=35)
                    # The async import overlaps production, never publication.
                    context["next_import_joined"] = True
                    if args.export_every:
                        export_ids.append(processed_id)
                        if len(export_ids) == args.export_every:
                            counters["exported_images"] += export_recipe(cli, root, export_ids, serial, context)
                            counters["exports"] += 1
                            export_ids.clear()
                    counters["generated_images"] += 1
                    counters["crops"] += 1
                    context["stage"] = "verify_events"
                    cursor, pages = verify_changes(cli, cursor, processed_id)
                    counters["event_pages"] += pages
                    state = cli("status")["daemon"] or {}
                    require(child.poll() is None and state["pid"] == child.pid and
                            state["owner_locked"] and state["alive"], "Daemon restarted or lost ownership")
                    context["stage"] = "sample"
                    time.sleep(max(0, min(cycle + args.interval, begin + args.seconds) - time.monotonic()))
                    latest = proc_sample(child.pid, db)
                    max_rss = max(max_rss, latest["high_water_kib"])
                    max_fd = max(max_fd, latest["descriptors"])
                    max_wal = max(max_wal, latest["wal_bytes"])
                    rss_sum += latest["rss_kib"]
                    elapsed = time.monotonic() - begin
                    emit("sample", daemon_pid=child.pid, elapsed_seconds=elapsed, production_seconds=production_seconds,
                         **latest, **counters)
                    if elapsed >= args.seconds:
                        break
            context["stage"] = "shutdown"
            stop_start = time.monotonic()
            require(cli("daemon_stop", {"expected_pid": child.pid}, write=True)["stop_requested"],
                    "Daemon stop not accepted")
            exit_code = child.wait(timeout=10)
            require(exit_code == 0, "Daemon clean shutdown failed")
            stop = time.monotonic() - stop_start
            context["stage"] = "verify_sqlite"
            with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as check:
                quick = check.execute("PRAGMA quick_check").fetchall()
                require(quick == [("ok",)], "SQLite quick check")
                integrity = check.execute("PRAGMA integrity_check").fetchall()
                require(integrity == [("ok",)], "SQLite integrity")
                foreign = check.execute("PRAGMA foreign_key_check").fetchall()
                require(not foreign, "SQLite foreign keys")
                leases = check.execute(
                    "SELECT count(*) FROM agent_work WHERE lease IS NOT NULL OR busy"
                ).fetchone()[0]
                require(leases == 0, "Outstanding work lease")
                counters["verified_jobs"] = verify_persisted(check, counters["crops"])
            cpu = 100 * (latest["cpu_seconds"] - baseline["cpu_seconds"]) / elapsed
            emit("summary", workload="synthetic_cli_ingest_crop_annotate_event_replay",
                 seconds=elapsed, daemon_pid=child.pid, daemon_exit=exit_code,
                 quick_check=quick[0][0], integrity_check=integrity[0][0],
                 foreign_key_errors=len(foreign), outstanding_leases=leases,
                 daemon_cpu_percent_one_core=cpu,
                 daemon_cpu_percent_affinity=cpu / len(cores),
                 daemon_rss_mean_kib=rss_sum / counters["crops"],
                 daemon_rss_peak_kib=max_rss, daemon_descriptors_max=max_fd,
                 daemon_rss_delta_kib=latest["rss_kib"] - baseline["rss_kib"],
                 wal_max_bytes=max_wal, stop_seconds=stop, **counters)
        finally:
            context["daemon_forced_stop"] = child.poll() is None
            if context["daemon_forced_stop"]:
                child.kill()
                child.wait(timeout=10)
            context["daemon_exit"] = child.returncode


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bdm", required=True, type=Path)
    parser.add_argument("--seconds", type=int, default=1800)
    parser.add_argument("--interval", type=int, default=15)
    parser.add_argument("--export-every", type=int, default=0, choices=range(0, 17),
                        help="also verify a native V3 recipe every N images (0 disables)")
    args = parser.parse_args()
    if sys.platform != "linux" or not 1 <= args.seconds <= 86400 or not 1 <= args.interval <= 60:
        parser.error("Linux only; duration 1..86400s, interval 1..60s")
    cores = sorted(os.sched_getaffinity(0))[:4]
    os.sched_setaffinity(0, cores)
    limit = min(value for value in (8 << 30, *resource.getrlimit(resource.RLIMIT_AS)) if value >= 0)
    resource.setrlimit(resource.RLIMIT_AS, (limit, limit))
    exe = args.bdm.resolve(strict=True)
    emit("configuration", cores=cores, process_as_limit_bytes=limit, binary_sha256=image_hash(exe),
         planned_seconds=args.seconds, interval=args.interval, export_every=args.export_every,
         workload="generated_png_and_scripted_judgment", network=False)
    with tempfile.TemporaryDirectory(prefix="bdm-mixed-") as temp:
        root = Path(temp).resolve()
        context = dict(stage="init", completed_crops=0, completed_exports=0)
        started = time.monotonic()
        try:
            measure(exe, root, args, cores, context)
        except Exception as error:
            failure_receipt(root, started, context, error)
            # No raw traceback or subprocess output in the captured receipt.
            # Incomplete or failed runs still return nonzero and never verify.
            raise SystemExit(1) from None


if __name__ == "__main__":
    main()
