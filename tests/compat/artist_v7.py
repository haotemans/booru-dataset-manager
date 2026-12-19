"""Run with an unmodified v7 bdm binary and the candidate bdm. Synthetic catalog only."""

import json
from pathlib import Path
import sqlite3
from struct import pack
import subprocess
import zlib
import sys
import tempfile


def smoke(old, candidate, root):
    db = root / "catalog.sqlite3"
    library = root / "library"
    library.mkdir()

    def run(exe, op, *, write=False, **body):
        command = [
            exe, op, "--catalog", db, "--project-root", root, "--library-root",
            library, "--input", "-"
        ]
        if write:
            command.append("--allow-writes")
        result = subprocess.run(
            command, input=json.dumps(body).encode(), capture_output=True, check=True,
            timeout=30,
        )
        return json.loads(result.stdout)

    def validate_catalog(version):
        connection = sqlite3.connect(db)
        try:
            assert connection.execute("PRAGMA user_version").fetchone() == (version,)
            assert connection.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
            assert connection.execute("PRAGMA foreign_key_check").fetchall() == []
        finally:
            connection.close()

    run(old, "init", write=True)
    validate_catalog(7)
    # Feed old CLI a synthetic 32×32 RGB PNG with a locally supplied artist
    # label. This label lacks a stable source ID and must not be auto-linked.
    def chunk(kind, data):
        return pack(">I", len(data)) + kind + data + pack(">I", zlib.crc32(kind + data))

    sample = root / "sample.png"
    sample.write_bytes(
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", pack(">IIBBBBB", 32, 32, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress((b"\0" + b"rgb" * 32) * 32))
        + chunk(b"IEND", b"")
    )
    imported = run(old, "import_local", write=True, paths=[str(sample)],
                   collection="synthetic", artist="synthetic", minimum_short_side=1,
                   reason="compatibility", model="fixture")
    assert imported["imported_count"] == 1
    before = run(old, "collections")
    old_media = run(old, "list")
    assert len(old_media["images"]) == 1
    run(candidate,"init",write=True)
    validate_catalog(8)
    assert run(candidate, "artist", action="list")["items"] == []
    account = {"pixiv_uid": "321"}
    created = run(candidate, "artist_edit", write=True, action="create",
                  display_name="synthetic", account=account)
    validate_catalog(8)
    # Neither legacy startup nor the fast service may open a v8 catalog.
    def reject_old(op):
        try:
            run(old,op,write=True)
        except subprocess.CalledProcessError as error:
            assert error.returncode==2 and json.loads(error.stdout)["error"]["code"]=="cli_error"
        else:
            raise AssertionError("v7 unexpectedly opened a v8 catalog")
    reject_old("init")
    reject_old("collections")
    assert run(candidate, "collections") == before
    assert [(x["id"],x["sha256"]) for x in run(candidate,"list")["images"]]==[(x["id"],x["sha256"]) for x in old_media["images"]]
    assert run(candidate, "artist", action="works", artist_id=created["artist_id"],
               expected_revision=1)["items"] == []
    assert run(candidate, "artist", action="lookup",
               account=account)["artist_id"] == created["artist_id"]
    run(candidate, "artist_edit", write=True, action="rename",
        artist_id=created["artist_id"], expected_revision=1, display_name="new")
    reject_old("init")
    profile = run(candidate, "artist", action="get", artist_id=created["artist_id"])
    assert profile["revision"] == 2 and profile["display_name"] == "new"
    assert profile["bindings"] == [{"account": account, "collection_id": None}]
    validate_catalog(8)
    print("PASS: v7 data preserved on v8 upgrade, artist edits, v7 refused, v8 readback")


if __name__ == "__main__":
    if len(sys.argv) != 3 or not __debug__:
        raise SystemExit("python tests/compat/artist_v7.py PATH_TO_OLD_BDM PATH_TO_NEW_BDM")
    with tempfile.TemporaryDirectory() as tmp:
        smoke(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(), Path(tmp))
