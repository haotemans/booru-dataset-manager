"""Opt-in local transport benchmark. Only synthetic PNGs and mock host replies.

Run with: python tests/bench_vision_run.py /absolute/path/to/trusted/bdm
Compares two paths of the SAME binary; no remote model, account or existing DB.
"""
import hashlib
import json
import os
from pathlib import Path
from statistics import median
import struct
import subprocess
import sys
import tempfile
import time
import zlib

COUNT = 8
RUNS = 3
MODEL = "test-host"
CAPTION = {"caption": "This square has a solid flat fill.", "reason": "protocol fixture"}


def fixture(i):
    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    rows = (b"\0" + bytes([i * 11, 99, 201]) * 768) * 768
    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">IIBBBBB", 768, 768, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def check(preview, data):
    if not data.startswith(b"\xff\xd8") or hashlib.sha256(data).hexdigest() != preview["sha256"]:
        raise ValueError("Incomplete display image")


def measure(binary, mode, root):
    library = root / "library"
    library.mkdir()
    args = ["--catalog", root / "catalog.sqlite3", "--project-root", root,
            "--library-root", library, "--allow-writes"]
    # Never inherit provider keys. Use the same balanced defaults for both paths.
    env = {k: os.environ[k] for k in ("SystemRoot", "TEMP", "TMP") if k in os.environ}

    def cli(op, body, *extra):
        result = subprocess.run([binary, op, *args, "--input", "-", *extra], env=env,
                                input=json.dumps(body).encode(), stdout=subprocess.PIPE,
                                check=True, timeout=30)
        return json.loads(result.stdout)

    cli("init", {})
    paths = []
    for i in range(COUNT):
        file = root / f"image{i}.png"
        file.write_bytes(fixture(i))
        paths.append(str(file))
    imported = cli("import_local", {"paths": paths, "collection": "fixture",
                                    "minimum_short_side": 1, "model": MODEL, "reason": "test"})
    ids = [m["id"] for m in imported["items"]]
    job = cli("job_submit", {"mode": "annotate", "media_ids": ids, "request_id": "benchmark",
                             "outputs": ["caption"], "vision_agent": {"preferred_model": MODEL}})["job_id"]
    for _ in ids:
        cli("jobs_tick", {})
    config = root / "run.json"
    config.write_text(json.dumps({"job_id": job, "run_id": "fixture", "allow_local_host": True,
                                  "max_calls": COUNT, "workers": 1, "timeout_seconds": 20}))
    started = time.monotonic()
    if mode == "legacy_cli":
        for i in range(COUNT):
            path = root / f"preview{i}.jpg"
            view = cli("work_next", {"job_id": job, "owner": MODEL, "request_id": f"claim{i}"},
                       "--output", path)
            check(view["display_preview"], path.read_bytes())
            usage = {"task": "caption", "model_version": "fixture-1"}
            cli("work_annotate", dict(view["work"], request_id=f"save{i}",
                                      payload=dict(CAPTION, model=MODEL, host_usage=usage)))
    else:
        with subprocess.Popen([binary, "vision-run", *args, "--input", config], env=env,
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
            def send(**kwargs):
                child.stdin.write(json.dumps(kwargs).encode() + b"\n")
                child.stdin.flush()
            for line in child.stdout:
                header = json.loads(line)
                if header["event"] == "policy":
                    prefix = hashlib.sha256(header["instructions"].encode()).hexdigest()
                    send(prefix_sha256=prefix, available_models=[MODEL])
                elif header["event"] == "infer":
                    preview = header["display_preview"]
                    check(preview, child.stdout.read(preview["byte_length"]))
                    send(request_id=header["request_id"], inspected_preview_sha256=preview["sha256"],
                         model=MODEL, model_version="fixture-1", payload=CAPTION)
            if child.wait(timeout=30):
                raise ValueError("Host bridge stopped")
    elapsed = round(1000 * (time.monotonic() - started), 3)
    saved = cli("job_status", {"job_id": job, "include_usage": True})
    if (saved["counts"].get("completed") != COUNT or saved["host_usage"]["reports"] != COUNT
            or saved["host_usage"]["cache_hit_rate"] is not None):
        raise ValueError("Incomplete job or unexpected telemetry")
    return elapsed


if __name__ == "__main__":
    exe = Path(sys.argv[1])
    if not exe.is_absolute() or not exe.is_file():
        raise ValueError("Specify an absolute path to a trusted BDM executable")
    timings = {"legacy_cli": [], "host_pipe": []}
    for index in range(RUNS):
        for path in (list(timings) if index % 2 == 0 else list(reversed(timings))):
            with tempfile.TemporaryDirectory(prefix="bdm-vision-bench-") as folder:
                timings[path].append(measure(exe, path, Path(folder).resolve()))
    print(json.dumps({"source": "synthetic_768_square_mock_host", "images_per_batch": COUNT,
                      "batch_ms": timings, "median_batch_ms": {k: median(v) for k, v in timings.items()}}))
