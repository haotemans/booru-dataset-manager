"""Offline integration gate for the BDM CLI local gallery.

Run only against a trusted build. No catalog path or source directory is accepted.
Each call launches a new CLI process against the same temporary catalog.
"""
import argparse
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import struct
import subprocess
import sys
import tempfile
import zlib


def require(condition, reason):
    # Failure must not be elided by python -O.
    if not condition:
        raise RuntimeError(reason)


def png():
    """Deterministic 1024² RGB fixture; no external image or model downloads."""
    def chunk(kind, data):
        size = struct.pack("!I", len(data))
        crc = struct.pack("!I", zlib.crc32(kind + data))
        return size + kind + data + crc

    row = b"\0" + bytes(range(128)) * 3 * 8
    header = struct.pack("!IIBBBBB", 1024, 1024, 8, 2, 0, 0, 0)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
            + chunk(b"IDAT", zlib.compress(row * 1024)) + chunk(b"IEND", b""))


def file_hash(path):
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(block)
    return h.hexdigest()


def check(exe, root):
    lib = root / "library"
    lib.mkdir()
    db = root / "catalog.sqlite3"
    env = {k: v for k, v in os.environ.items() if k.upper() in {"PATH", "SYSTEMROOT"}}
    env.update({k: str(root) for k in ("TEMP", "TMP", "TMPDIR", "HOME", "USERPROFILE")})

    def call(op, args=None, *, write=False, ok=True):
        command = [exe, op, "--catalog", db, "--project-root", root,
                   "--library-root", lib, "--input", "-"]
        if write:
            command.append("--allow-writes")
        result = subprocess.run(command, input=json.dumps(args or {}).encode(),
                                capture_output=True, timeout=30, cwd=root, env=env)
        expected = 0 if ok else 2
        require(result.returncode == expected,
                f"{op}: exit {result.returncode}, expected {expected}")
        return json.loads(result.stdout)

    # Only an unrelated synthetic v0 fixture is constructed via SQL.
    # All BDM writes below go through the public CLI, not a test SQL shortcut.
    with closing(sqlite3.connect(db)) as unknown:
        unknown.executescript("CREATE TABLE SQLiteData(v TEXT);"
                              "INSERT INTO SQLiteData VALUES('fixture');")
    before = file_hash(db)
    rejected = call("init", write=True, ok=False)
    require(rejected["error"]["code"] == "cli_error", "unknown v0 was not rejected")
    require(file_hash(db) == before, "unknown v0 contents changed")
    db.rename(root / "untouched.sqlite3")
    require(call("init", write=True)["initialized"], "empty catalog did not initialize")

    one, two = root / "插画 1.png", root / "插画 2.png"
    source = png()
    original_sha = hashlib.sha256(source).hexdigest()
    one.write_bytes(source)
    two.write_bytes(source)

    def add(path, collection):
        return call("import_local", dict(paths=[str(path)], collection=collection,
                                        reason="synthetic smoke", model="offline"), write=True)

    a, b = add(one, "smoke_alpha"), add(two, "smoke_beta")
    mid = a["items"][0]["id"]
    require(a["imported_count"] == 1 and b["duplicate_count"] == 1
            and b["items"][0]["id"] == mid, "duplicate input did not attach")
    require(a["collection_id"] != b["collection_id"], "lost second collection")
    originals = list((lib / "originals").glob("*/original.png"))
    require(len(originals) == 1 and file_hash(originals[0]) == original_sha,
            "expected one byte-exact managed original")
    require(a["items"][0]["sha256"] == original_sha, "wrong media digest")
    require(all(file_hash(path) == original_sha for path in (one, two)),
            "copy-mode import modified or moved a synthetic source file")
    require(call("list", {"collection_id": None}, ok=False)["error_kind"] == "invalid_request",
            "explicit null silently widened scope")

    def scope(collection):
        selection = {"collection_id": collection["collection_id"]}
        # Each call starts a fresh executable (not an in-process read of import state).
        result = call("list", selection)
        require([r["id"] for r in result["images"]] == [mid], "wrong members")
        return dict(selection, mode="bucket")

    left, right = scope(a), scope(b)
    plan = call("job_plan", left)
    token = plan["plan_sha256"]
    require(token != call("job_plan", right)["plan_sha256"],
            "preview digest omits collection identity")
    retargeted = dict(right, expected_plan_sha256=token, request_id="stale-scope")
    stale = call("job_submit", retargeted, write=True, ok=False)
    require(stale["code"] == "plan_changed", "preview could be retargeted")
    require(not call("jobs_list")["jobs"], "stale submission wrote a job")
    request = dict(left, expected_plan_sha256=token, request_id="single-request")
    denied = call("job_submit", request, ok=False)
    require(denied["error_kind"] == "permission_denied", "read-only denial missing")
    require(not call("jobs_list")["jobs"], "denied submission wrote a job")
    first = call("job_submit", request, write=True)
    repeat = call("job_submit", request, write=True)
    require(repeat["replayed"] and repeat["job_id"] == first["job_id"], "replay mismatch")
    require(len(call("jobs_list")["jobs"]) == 1, "duplicate job persisted")
    with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as catalog:
        def count(table):
            return catalog.execute(f"SELECT COUNT(*) FROM {table}").fetchone()[0]

        require(count("media") == count("agent_work") == 1, "duplicate media or work")
        require(count("collection_media") == 2, "missing collection link")
        require(count("media_sources") == 0, "local import acquired a remote identity")
        require(count("import_journal") == 0, "orphaned import intent")
        require(not catalog.execute("PRAGMA foreign_key_check").fetchall(), "foreign key error")
        require(catalog.execute("PRAGMA quick_check").fetchall() == [("ok",)], "integrity error")
    require(file_hash(originals[0]) == original_sha, "original mutated after job operations")
    require(all(file_hash(path) == original_sha for path in (one, two)),
            "synthetic source file changed after readback or job operations")
    return dict(source_files=2, originals=1, collections=2, media=1, jobs=1, work=1,
                original_sha256=original_sha)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="trusted bdm or bdm.exe to exercise")
    exe = parser.parse_args().binary.resolve(strict=True)
    digest = file_hash(exe)
    try:
        with tempfile.TemporaryDirectory(prefix="BDM-61-测试-") as tmp:
            counts = check(exe, Path(tmp).resolve())
        require(file_hash(exe) == digest, "binary changed during verification")
    except (OSError, RuntimeError, sqlite3.Error, subprocess.TimeoutExpired,
            KeyError, TypeError, IndexError, ValueError) as exc:
        print(json.dumps(dict(result="FAIL", sha256=digest, reason=str(exc))), file=sys.stderr)
        return 1
    print(json.dumps(dict(result="PASS", sha256=digest, **counts)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
