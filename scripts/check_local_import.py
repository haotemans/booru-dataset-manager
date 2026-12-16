"""Check a built BDM CLI offline, with synthetic PNGs and a temporary catalog only."""
import argparse
from contextlib import closing
import hashlib
import json
from pathlib import Path
import sqlite3
import struct
import subprocess
import tempfile
import zlib


def png(red: int) -> bytes:
    def chunk(kind, data):
        length = struct.pack("!I", len(data))
        crc = struct.pack("!I", zlib.crc32(kind + data))
        return length + kind + data + crc

    row = b"\0" + bytes((red, 22, 144)) * 64
    header = struct.pack("!IIBBBBB", 64, 64, 8, 2, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(row * 64))
        + chunk(b"IEND", b"")
    )


def check(binary: Path, root: Path):
    library = root / "library"
    library.mkdir()
    db = root / "catalog.sqlite3"

    def call(op, args=None, ok=True):
        command = [
            binary, op, "--catalog", db, "--project-root", root,
            "--library-root", library, "--input", "-", "--allow-writes",
        ]
        result = subprocess.run(
            command, input=json.dumps(args or {}).encode(), capture_output=True, timeout=20
        )
        if (result.returncode == 0) != ok:
            raise RuntimeError(f"Unexpected exit code for {op}: {result.returncode}")
        return json.loads(result.stdout)

    def snapshot():
        files = {
            path.relative_to(library): hashlib.sha256(path.read_bytes()).digest()
            for path in library.rglob("*") if path.is_file()
        }
        tables = ("media", "media_sources", "collection_media", "collections", "import_journal")
        with closing(sqlite3.connect(db)) as connection:
            records = {
                table: list(connection.execute("SELECT * FROM " + table)) for table in tables
            }
        return files, records

    assert call("init")["initialized"]
    files = [root / f"待导入 {i}.png" for i in range(3)]
    expected = [png(1), png(2), png(2)]
    for path, payload in zip(files, expected):
        path.write_bytes(payload)
    txt = files[1].with_suffix(".txt")
    txt.write_bytes(b"manual synthetic text")
    options = dict(reason="local test", model="offline", minimum_short_side=1)
    seed = call("import_local", dict(options, paths=[str(files[0])], collection="synthetic"))
    args = dict(options, paths=list(map(str, files)), collection_id=seed["collection_id"])
    before = snapshot()
    plan = call("import_local", dict(args, dry_run=True))
    assert plan["can_import"]
    assert [item["status"] for item in plan["plan"]["items"]] == [
        "managed_duplicate", "new", "batch_duplicate"
    ]
    assert "manual synthetic text" not in json.dumps(plan)
    assert before == snapshot()
    apply = dict(args, expected_plan_sha256=plan["plan_sha256"])
    files[2].write_bytes(png(3))
    stale = call("import_local", apply, ok=False)
    assert stale["code"] == "stale_import_plan"
    assert before == snapshot()
    files[2].write_bytes(png(2))
    new = call("import_local", apply)
    assert new["imported_count"] == 1 and new["duplicate_count"] == 2
    assert not new["txt_imported"] and new["source_cleanup"] == "disabled"
    assert len(snapshot()[1]["media"]) == 2
    assert len(list((library / "originals").iterdir())) == 2
    assert [p.read_bytes() for p in files] == expected
    assert txt.read_bytes() == b"manual synthetic text"


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Assertions are required; run without -O")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    with tempfile.TemporaryDirectory(prefix="BDM-07-测试-") as tmp:
        check(parser.parse_args().binary.resolve(strict=True), Path(tmp).resolve())
    print("PASS: preview/stale apply preserved five tables and managed files; "
          "valid copy added one, reused two; all inputs intact.")
