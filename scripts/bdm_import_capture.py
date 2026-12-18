"""Run the opt-in DEBUG native intake probe in a fresh output folder; never use a user gallery."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile
import zlib


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def dimensions(path):
    with path.open("rb") as stream:
        prefix = stream.read(33)
    if (len(prefix) != 33 or prefix[:16] != b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"
            or zlib.crc32(prefix[12:29]) != int.from_bytes(prefix[29:33], "big")):
        raise ValueError(f"Invalid PNG header: {path.name}")
    return list(struct.unpack(">II", prefix[16:24]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("commit")
    args = parser.parse_args()
    if len(args.commit) != 40 or any(c not in "0123456789abcdef" for c in args.commit):
        raise ValueError("Full Git SHA required")
    exe, out = args.exe.resolve(strict=True), args.out.absolute()
    out.mkdir()  # refuse to overwrite receipts, including on rerun
    with tempfile.TemporaryDirectory() as tmp:
        env = dict(os.environ, HOME=tmp, LOCALAPPDATA=tmp, XDG_STATE_HOME=tmp)
        subprocess.run([str(exe), "--compact", "--capture", str(out), "--capture-import-preflight"],
                       cwd=tmp, env=env, check=True, timeout=90)
    data = json.loads((out / "intake.json").read_text(encoding="utf-8"))
    if (not (out / "capture.complete").is_file() or data["commit"] != args.commit or
            data["build"] != "debug" or data["source_bytes_identical"] is not True or
            data["managed_files_after"] != data["managed_files_before"] or
            data["catalog_data_version_after"] != data["catalog_data_version_before"] or
            data["dataset_members_after"] != 0):
        raise ValueError("Incomplete native cancellation receipt or wrong debug build")
    if dimensions(out / "wide-exif6.png") != [4096, 1100]:
        raise ValueError("Unexpected source geometry")
    names = ("import-preflight.png", "import-cancelled.png")
    screenshots = {name: {"sha256": digest(out / name), "width_height": dimensions(out / name)}
                   for name in names}
    if screenshots[names[0]]["sha256"] == screenshots[names[1]]["sha256"]:
        raise ValueError("Expected different window states before and after Cancel")
    data.update(source_sha256=digest(out / "wide-exif6.png"), screenshots=screenshots,
                exe_sha256=digest(exe), run_id=os.getenv("GITHUB_RUN_ID"),
                attempt=os.getenv("GITHUB_RUN_ATTEMPT"), runner_os=os.getenv("RUNNER_OS"),
                expected_reference_px=[3951, 1061], fixture_file_px=[4096, 1100],
                fixture_exif_orientation=6, result="SYNTHETIC_PASS")
    with (out / "verification.json").open("x", encoding="utf-8") as stream:
        json.dump(data, stream, ensure_ascii=False, indent=2)
    print(json.dumps(data, ensure_ascii=True))


if __name__ == "__main__":
    main()
