"""Exercise the real bdm daemon on a new isolated catalog. Linux; no image uploads."""
import argparse
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import platform
import sqlite3
import subprocess
import sys
import tempfile
import time


def emit(kind, **fields):
    print(json.dumps({"kind": kind, **fields}, sort_keys=True), flush=True)


def proc_sample(pid, database):
    proc = Path(f"/proc/{pid}")
    ticks = (proc / "stat").read_text().rsplit(")", 1)[1].split()
    cpu = (int(ticks[11]) + int(ticks[12])) / os.sysconf("SC_CLK_TCK")
    status = (proc / "status").read_text().splitlines()
    memory = {line.split(":")[0]: int(line.split()[1]) for line in status
              if line.startswith(("VmRSS:", "VmHWM:"))}
    try:
        wal_size = Path(f"{database}-wal").stat().st_size
    except FileNotFoundError:
        wal_size = 0
    return dict(cpu_seconds=cpu, rss_kib=memory["VmRSS"], high_water_kib=memory["VmHWM"],
                descriptors=len(list((proc / "fd").iterdir())),
                db_bytes=database.stat().st_size, wal_bytes=wal_size)


def bucket_cycle(cli, media_id, serial):
    start = time.monotonic()
    request = dict(request_id=f"soak-{serial}", mode="bucket", media_ids=[media_id])
    job = cli("job_submit", "--allow-writes", data=request)["job_id"]
    replay = cli("job_submit", "--allow-writes", data=request)
    if replay["job_id"] != job or not replay["replayed"]:
        raise RuntimeError("Request replay mismatch")
    while True:
        status = cli("job_status", data={"job_id": job})
        if status["state"] == "completed" and status["counts"] == {"completed": 1}:
            return dict(job_seconds=time.monotonic() - start, completed_jobs=serial)
        if status["state"] != "running" or time.monotonic() - start > 20:
            raise RuntimeError("Job failed to complete")
        time.sleep(0.25)


def measure(bdm, root, args, cores):
    db = root / "catalog.sqlite3"
    library = root / "library"
    library.mkdir()
    common = ["--catalog", db, "--project-root", root, "--library-root", library]
    params = dict(cwd=root, env={"HOME": str(root)}, stdout=subprocess.PIPE, text=True)

    def cli(operation, *flags, data=None):
        result = subprocess.run([bdm, operation, *common, *flags, "--input", "-"], **params, check=True,
                                timeout=10, input=json.dumps(data or {}))
        return json.loads(result.stdout)

    if not cli("init", "--allow-writes")["initialized"]:
        raise RuntimeError("Cannot initialize temporary catalog")
    if args.bucket:
        from bdm_core_smoke import png
        source = root / "test.png"
        source.write_bytes(png())
        imported = cli("import_local", "--allow-writes", data=dict(
            paths=[str(source)], collection="soak", reason="synthetic benchmark", model="offline"))
        media_id = imported["items"][0]["id"]
    start = time.monotonic()
    child = subprocess.Popen([bdm, "daemon-serve", *common, "--allow-writes"],
                             **{**params, "stdout": subprocess.DEVNULL})
    try:
        def online():
            owner = cli("status").get("daemon") or {}
            return owner.get("pid") == child.pid and owner["alive"] and owner["owner_locked"]

        while not online():
            if child.poll() is not None or time.monotonic() - start > 10:
                raise RuntimeError("Daemon failed readiness")
            time.sleep(0.1)
        emit("ready", seconds=time.monotonic() - start)
        time.sleep(2)
        first = proc_sample(child.pid, db)
        begin = time.monotonic()
        samples = rss_total = 0
        rss_peak = first["high_water_kib"]
        fd_peak = first["descriptors"]
        wal_peak = first["wal_bytes"]
        emit("sample", elapsed_seconds=0, **first)
        while True:
            cycle = time.monotonic()
            task = bucket_cycle(cli, media_id, samples + 1) if args.bucket else {}
            time.sleep(max(0, min(cycle + args.interval, begin + args.seconds) - time.monotonic()))
            sample = proc_sample(child.pid, db)
            elapsed = time.monotonic() - begin
            if not online():
                raise RuntimeError("Daemon heartbeat or lock lost")
            emit("sample", elapsed_seconds=elapsed, **sample, **task)
            samples += 1
            rss_total += sample["rss_kib"]
            rss_peak = max(rss_peak, sample["high_water_kib"], sample["rss_kib"])
            fd_peak = max(fd_peak, sample["descriptors"])
            wal_peak = max(wal_peak, sample["wal_bytes"])
            if elapsed >= args.seconds:
                break
        stop_start = time.monotonic()
        stop = cli("daemon_stop", "--allow-writes", data={"expected_pid": child.pid})
        if not stop["stop_requested"] or child.wait(timeout=10) or cli("status")["daemon"]["owner_locked"]:
            raise RuntimeError("Daemon did not stop cleanly")
        stop_elapsed = time.monotonic() - stop_start
        with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as check:
            count = check.execute(
                "SELECT COUNT(*) FROM audit_log WHERE action='agent_bucket_plan'").fetchone()[0]
            if count != (samples if args.bucket else 0):
                raise RuntimeError("Bucket side effects did not match successful jobs")
            if check.execute("PRAGMA quick_check").fetchall() != [("ok",)]:
                raise RuntimeError("Catalog integrity failure")
        cpu_one = 100 * (sample["cpu_seconds"] - first["cpu_seconds"]) / elapsed
        emit("summary", seconds=elapsed, samples_after_baseline=samples,
             cpu_percent_one_core=cpu_one, cpu_percent_affinity=cpu_one / len(cores),
             rss_mean_kib=rss_total / samples, rss_hwm_kib=rss_peak,
             rss_delta_kib=sample["rss_kib"] - first["rss_kib"], descriptors_max=fd_peak,
             wal_max_bytes=wal_peak, stop_seconds=stop_elapsed, bucket_effects=count,
             missed_status_checks=0, completed_jobs=samples if args.bucket else 0,
             workload="synthetic_repeat_bucket_with_replay" if args.bucket else "empty_catalog_with_cli_status_probes")
    finally:
        if child.poll() is None:
            child.kill()
            child.wait(timeout=10)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bdm", required=True, type=Path)
    parser.add_argument("--seconds", type=int, default=1800)
    parser.add_argument("--interval", type=int, default=5)
    parser.add_argument("--bucket", action="store_true",
                        help="submit one synthetic PNG bucket job plus replay per sampling period")
    args = parser.parse_args()
    if sys.platform != "linux" or not 1 <= args.seconds <= 86400 or not 1 <= args.interval <= 60:
        parser.error("Linux only; duration 1..86400s, interval 1..60s")
    import resource
    cores = sorted(os.sched_getaffinity(0))[:4]
    os.sched_setaffinity(0, cores)
    limit = min(x for x in (8 << 30, *resource.getrlimit(resource.RLIMIT_AS)) if x >= 0)
    resource.setrlimit(resource.RLIMIT_AS, (limit, limit))
    bdm = args.bdm.resolve(strict=True)
    digest = hashlib.sha256()
    with bdm.open("rb") as file:
        for block in iter(lambda: file.read(1024 ** 2), b""):
            digest.update(block)
    emit("environment", platform=platform.platform(), cores=cores, process_as_limit_bytes=limit,
         started_unix=time.time(), synthetic_bucket=args.bucket,
         executable_sha256=digest.hexdigest(), interval=args.interval, planned_seconds=args.seconds)
    with tempfile.TemporaryDirectory(prefix="bdm-soak-") as tmp:
        measure(bdm, Path(tmp).resolve(), args, cores)


if __name__ == "__main__":
    main()
