"""Validate one offline mixed-soak JSONL receipt, never concatenate runs.

The caller must also verify the source revision, process exit and executable
digest independently. This checks consistency, not cryptographic attestation.
"""
import argparse
import json
import math
from pathlib import Path
import re
import statistics


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def finite(value):
    return type(value) in (int, float) and math.isfinite(value) and value >= 0


def verify(lines, seconds, digest, every, *, require_integrity=False):
    require(type(seconds) is int and seconds > 0, "invalid duration")
    rows = iter(lines)

    def take(expected):
        line = next(rows, None)
        require(line is not None, f"missing {expected}")
        row = json.loads(line)
        require(isinstance(row, dict) and row.get("kind") == expected, f"expected {expected}")
        return row

    cfg = take("configuration")
    require(cfg["network"] is False and cfg["workload"] == "generated_png_and_scripted_judgment",
            "unexpected workload")
    require(re.fullmatch("[0-9a-f]{64}", digest) and cfg["binary_sha256"] == digest,
            "different BDM executable")
    require(cfg["planned_seconds"] == seconds and 1 <= every <= 16 and cfg["export_every"] == every,
            "different duration or export interval")
    interval = cfg["interval"]
    require(type(interval) is int and 1 <= interval <= 60, "invalid interval")
    pid = take("ready")["daemon_pid"]
    require(type(pid) is int and pid > 0, "invalid daemon")
    elapsed = 0
    last_event_pages = 0
    latencies = []
    while elapsed < seconds:
        sample = take("sample")
        current = sample["elapsed_seconds"]
        require(finite(current) and elapsed < current <= elapsed + max(60, 3 * interval),
                "missing samples, stall or non-monotonic time")
        latency = sample["production_seconds"]
        require(finite(latency) and latency <= current - elapsed, "invalid production latency")
        elapsed = current
        latencies.append(latency)
        n = len(latencies)
        require(sample["daemon_pid"] == pid and sample["crops"] == n and sample["generated_images"] == n + 1,
                "daemon or crop sequence changed")
        # verify_changes drains at least one committed page for each crop.
        # A busy cycle can span multiple pages; only a strict advance is required.
        pages = sample.get("event_pages")
        require(type(pages) is int and pages > last_event_pages, "event pages did not advance")
        last_event_pages = pages
        require(sample["exports"] == n // every and sample["exported_images"] == every * (n // every),
                "inconsistent export count")
    end = take("summary")
    require(next(rows, None) is None, "trailing records or concatenated runs")
    require(end["workload"] == "synthetic_cli_ingest_crop_annotate_event_replay", "wrong summary")
    require(end["daemon_pid"] == pid and end["daemon_exit"] == 0 and end["seconds"] == elapsed,
            "shutdown or duration mismatch")
    require(end["quick_check"] == "ok" and end["foreign_key_errors"] == 0 and end["outstanding_leases"] == 0,
            "integrity failure or leaked lease")
    if require_integrity or "integrity_check" in end:
        require(end.get("integrity_check") == "ok", "missing or failed full SQLite integrity check")
    require(end["verified_jobs"] == n and end["exports"] > 0 and end["event_pages"] >= n,
            "missing verified jobs, replay or exports")
    for field in ("crops", "generated_images", "event_pages", "exports", "exported_images"):
        require(end[field] == sample[field], f"final {field} differs from samples")
    latencies.sort()
    return {**end, "binary_sha256": digest, "production_seconds": {
        "mean": statistics.mean(latencies), "p50": latencies[math.ceil(.5 * n) - 1],
        "p95": latencies[math.ceil(.95 * n) - 1], "max": latencies[-1]}}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("receipt", type=Path)
    parser.add_argument("--seconds", type=int, required=True, choices=(1800, 7200, 28800))
    parser.add_argument("--binary-sha256", required=True)
    parser.add_argument("--export-every", type=int, required=True)
    parser.add_argument("--require-integrity", action="store_true",
                        help="require full final SQLite integrity_check (V5 release gate)")
    args = parser.parse_args()
    try:
        with args.receipt.open(encoding="utf-8") as lines:
            report = verify(lines, args.seconds, args.binary_sha256, args.export_every,
                            require_integrity=args.require_integrity)
    except (OSError, KeyError, TypeError, ValueError, OverflowError) as error:
        parser.error(f"invalid mixed soak: {error}")
    print(json.dumps(report, sort_keys=True, allow_nan=False))


if __name__ == "__main__":
    main()
