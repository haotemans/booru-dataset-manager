"""Stage an allowlisted Windows artifact and verify the downloaded copy, offline."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import struct
import subprocess
import tempfile

if __package__:
    from .bdm_core_smoke import check as check_gallery_cli
else:
    from bdm_core_smoke import check as check_gallery_cli


EXES = ("bdm-desktop.exe", "bdm.exe")
SCRIPTS = (
    "scripts/modelscope_backup.py",
    "scripts/modelscope_catalog.py",
    "scripts/modelscope_mcp.py",
    "scripts/pixel_art_publish.py",
    "scripts/artist_dataset_preflight.py",
    "scripts/artist_style.py",
    "scripts/artist_style_gallery.py",
    "scripts/artist_timeline.html",
    "scripts/portable_batch.py",
    "scripts/bdm_visual_eval.py",
    "scripts/bdm_visual_trial.py",
    "scripts/bdm_vision_host.py",
    "scripts/bdm_edit_review.py",
)
NOTICES = ("WEBP-NOTICE.txt",)
PAYLOAD = (*EXES, *SCRIPTS, *NOTICES, "portable.flag", "BUILD.json")


def sha256(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def require_x64(path):
    # Check only the executable header. Loading a GUI is a separate acceptance test.
    with path.open("rb") as f:
        header = f.read(64)
        if len(header) == 64 and header[:2] == b"MZ":
            f.seek(struct.unpack_from("<I", header, 60)[0])
            pe = f.read(26)
            if (len(pe) == 26 and pe[:6] == b"PE\0\0\x64\x86"
                    and pe[24:] == b"\x0b\x02"):
                return
    raise ValueError(f"Not a Windows x64 PE32+ image: {path.name}")


def provenance(env):
    def rev(ref):
        return subprocess.check_output(["git", "rev-parse", ref], text=True).strip()

    commit = rev("HEAD")
    event = env["GITHUB_EVENT_NAME"]
    head = rev("HEAD^2") if event == "pull_request" else commit
    if commit != env["GITHUB_SHA"] or head != env["BDM_HEAD_SHA"]:
        raise ValueError("Checkout does not match the GitHub event")
    return {
        "repository": env["GITHUB_REPOSITORY"],
        "event": event,
        "commit": commit,
        "head": head,
        "run_id": int(env["GITHUB_RUN_ID"]),
        "attempt": int(env["GITHUB_RUN_ATTEMPT"]),
    }


def check_layout(root):
    # Inspect the two allowlisted directories only. Never follow a link to
    # discover its children or open even the manifest before this check.
    def inspect(path):
        info = path.lstat()
        if (stat.S_ISLNK(info.st_mode)
                or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
            raise ValueError("Unexpected package link or reparse point")
        return info

    missing = {*PAYLOAD, "SHA256SUMS", "scripts"}
    for directory in (root, root / "scripts"):
        if directory != root and "scripts" in missing:
            raise ValueError("Missing package scripts directory")
        if not stat.S_ISDIR(inspect(directory).st_mode):
            raise ValueError("Missing or unexpected package directory")
        for path in directory.iterdir():
            name = path.relative_to(root).as_posix()
            if name not in missing:
                raise ValueError("Missing or unexpected package files")
            missing.remove(name)
            if name != "scripts":
                info = inspect(path)
                if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
                    raise ValueError("Expected a regular package file without hard links")
    if missing:
        raise ValueError("Missing or unexpected package files")


def checksums(root, expected_digest=None):
    check_layout(root)
    if expected_digest is not None and sha256(root / "SHA256SUMS") != expected_digest:
        raise ValueError("Downloaded checksums differ from the pre-upload digest")
    for name in EXES:
        require_x64(root / name)
    return "".join(f"{sha256(root / name)}  {name}\n" for name in PAYLOAD)


def stage(source, root, build):
    root.mkdir()  # Never mix the release with a stale package.
    (root / "scripts").mkdir()
    for name in (*EXES, *SCRIPTS, *NOTICES):
        path = source / "target/release" / name if name in EXES else source / name
        if path.resolve(strict=True) != source.resolve() / path.relative_to(source):
            raise ValueError(f"Unexpected package input link: {name}")
        shutil.copyfile(path, root / name)
    (root / "portable.flag").touch()
    (root / "BUILD.json").write_text(json.dumps(build, indent=2), encoding="utf-8")
    manifest = root / "SHA256SUMS"
    manifest.touch()
    manifest.write_bytes(checksums(root).encode("ascii"))
    return sha256(manifest)


def verify(root, build, expected_digest):
    manifest = root / "SHA256SUMS"
    if not re.fullmatch("[a-f0-9]{64}", expected_digest):
        raise ValueError("Downloaded checksums differ from the pre-upload digest")
    if checksums(root, expected_digest).encode("ascii") != manifest.read_bytes():
        raise ValueError("Payload checksum mismatch")
    if json.loads((root / "BUILD.json").read_bytes()) != build:
        raise ValueError("Artifact belongs to a different commit, run or attempt")


def verify_gallery_cli(root, build, checksums_digest, artifact_id, artifact_digest):
    """Exercise exactly the CLI binary retrieved from this run, in a separate temporary root."""
    if (not re.fullmatch("[1-9][0-9]*", artifact_id)
            or not re.fullmatch("[a-f0-9]{64}", artifact_digest)):
        raise ValueError("Missing or malformed Windows artifact identity")
    verify(root, build, checksums_digest)
    binary = root / "bdm.exe"
    binary_digest = sha256(binary)
    with tempfile.TemporaryDirectory(prefix="BDM-Windows-图库-", dir=root.parent) as scratch:
        counts = check_gallery_cli(binary.resolve(strict=True), Path(scratch).resolve(strict=True))
    verify(root, build, checksums_digest)
    return {
        "status": "SYNTHETIC_PASS",
        "scope": "windows-packaged-cli-gallery",
        "build": build,
        "package_id": int(artifact_id),
        "artifact_sha256": artifact_digest,
        "checksums_sha256": checksums_digest,
        "bdm_sha256": binary_digest,
        **counts,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("stage", "verify", "verify-gallery-cli"))
    command = parser.parse_args().command
    env = os.environ
    temp = Path(env["RUNNER_TEMP"])
    build = provenance(env)
    if command == "stage":
        digest = stage(Path.cwd(), temp / "bdm-windows-package", build)
        with open(env["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
            print(f"checksums_sha256={digest}", file=output)
        return

    root = temp / "bdm-windows-downloaded"
    if command == "verify-gallery-cli":
        receipt = verify_gallery_cli(root, build, env["BDM_CHECKSUMS_SHA256"],
                                     env["BDM_PACKAGE_ID"], env["BDM_ARTIFACT_SHA256"])
        data = json.dumps(receipt, indent=2)
        print(data)
        with open(env["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as out:
            print("### Windows 便携包 CLI 图库 · SYNTHETIC_PASS", file=out)
            print("已用下载后的 bdm.exe 对合成图库导入并跨进程回读；不是图库界面、编辑、移动托管或实机通过。", file=out)
            print("\n```json\n" + data + "\n```", file=out)
        return

    verify(root, build, env["BDM_CHECKSUMS_SHA256"])
    schema = subprocess.check_output([str(root / "bdm.exe"), "schema"], cwd=root, timeout=30)
    if "work_claim" not in json.loads(schema)["operations"]:
        raise ValueError("Packaged CLI is missing work_claim")
    with open(env["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as out:
        print(f"### [Windows x64]({env['BDM_ARTIFACT_URL']})", file=out)
        print("双程序与随包文件已回读校验，CLI schema 已运行；不代表桌面实机验收。", file=out)
        print("\n```\n" + json.dumps(build, indent=2), file=out)
        print(f"ZIP SHA-256: {env['BDM_ARTIFACT_SHA256']}", file=out)
        print((root / "SHA256SUMS").read_text(encoding="ascii") + "```", file=out)


if __name__ == "__main__":
    main()
