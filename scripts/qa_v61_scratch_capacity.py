"""Synthetic-only calibration for a V6.1 scratch capacity acceptance gate.

This does not invoke BDM or accept existing media, captions, or gallery paths.
"""
import argparse
import ctypes
import hashlib
import json
import os
from pathlib import Path
import random
import shutil
import stat
import struct
import tempfile
import zlib


CAPTION = "人工保留，夜の空、original blue firefly\r\n".encode()
EDGE = 2048
MEDIA = "qa-noisy-2048.png"
TEXT = "qa-noisy-2048.txt"
CONFIRM = "delete-this-run-generated-pair"


def volume_reading(directory):
    """Volume namespace ID; total, unrestricted-free, caller-available bytes."""
    if os.name != "nt":
        allocation = os.statvfs(directory)
        return {
            "volume": f"st_dev:{directory.stat().st_dev}",
            "total_bytes": allocation.f_blocks * allocation.f_frsize,
            "physical_free_bytes": allocation.f_bfree * allocation.f_frsize,
            "caller_available_bytes": allocation.f_bavail * allocation.f_frsize,
        }

    from ctypes import wintypes

    api = ctypes.WinDLL("kernel32", use_last_error=True)
    path_name = api.GetVolumePathNameW
    path_name.argtypes = [wintypes.LPCWSTR, wintypes.LPWSTR, wintypes.DWORD]
    path_name.restype = wintypes.BOOL
    volume_name = api.GetVolumeNameForVolumeMountPointW
    volume_name.argtypes = [wintypes.LPCWSTR, wintypes.LPWSTR, wintypes.DWORD]
    volume_name.restype = wintypes.BOOL
    read = api.GetDiskFreeSpaceExW
    out = ctypes.POINTER(ctypes.c_ulonglong)
    read.argtypes = [wintypes.LPCWSTR, out, out, out]
    read.restype = wintypes.BOOL

    mount = ctypes.create_unicode_buffer(32768)
    volume = ctypes.create_unicode_buffer(1024)
    caller, total, free = (ctypes.c_ulonglong() for _ in range(3))
    if not (
        path_name(str(directory), mount, len(mount))
        and volume_name(mount.value, volume, len(volume))
        and read(mount.value, ctypes.byref(caller), ctypes.byref(total), ctypes.byref(free))
    ):
        raise ctypes.WinError(ctypes.get_last_error())
    return {
        "volume": volume.value.casefold(),
        # GetDiskFreeSpaceExW may also quota-limit this total for the caller.
        "total_bytes": total.value,
        "physical_free_bytes": free.value,
        "caller_available_bytes": caller.value,
    }


def chunk(handle, name, data=b""):
    handle.write(struct.pack(">I", len(data)))
    handle.write(name)
    handle.write(data)
    handle.write(struct.pack(">I", zlib.crc32(name + data)))


def fixture(directory):
    rng = random.Random(6108)
    enc = zlib.compressobj(1)
    pixels_sha = hashlib.sha256()
    with (directory / MEDIA).open("xb") as png:
        png.write(b"\x89PNG\r\n\x1a\n")
        chunk(png, b"IHDR", struct.pack(">IIBBBBB", EDGE, EDGE, 8, 2, 0, 0, 0))
        for _ in range(EDGE):
            row = b"\0" + rng.randbytes(EDGE * 3)
            pixels_sha.update(row)
            data = enc.compress(row)
            if data:
                chunk(png, b"IDAT", data)
        chunk(png, b"IDAT", enc.flush())
        chunk(png, b"IEND")
        png.flush()
        os.fsync(png.fileno())
    with (directory / TEXT).open("xb") as caption:
        caption.write(CAPTION)
        caption.flush()
        os.fsync(caption.fileno())
    return pixels_sha.hexdigest()


def identity(path):
    item = path.lstat()
    if not stat.S_ISREG(item.st_mode) or item.st_nlink != 1:
        raise ValueError(f"not independently owned regular scratch file: {path.name}")
    return item.st_dev, item.st_ino


def reopen_pair(directory, expected_pixels_sha):
    ids = {name: identity(directory / name) for name in (MEDIA, TEXT)}
    media = (directory / MEDIA).read_bytes()
    caption = (directory / TEXT).read_bytes()
    if caption != CAPTION or not media.startswith(b"\x89PNG\r\n\x1a\n"):
        raise ValueError("raw scratch media or Caption changed")
    offset = 8
    decoded = zlib.decompressobj()
    pixel_hash = hashlib.sha256()
    byte_count = 0
    while offset + 12 <= len(media):
        size, kind = struct.unpack_from(">I4s", media, offset)
        start, end = offset + 8, offset + 8 + size
        payload = media[start:end]
        if end + 4 > len(media) or zlib.crc32(kind + payload) != struct.unpack_from(">I", media, end)[0]:
            raise ValueError("PNG chunk checksum")
        if offset == 8:
            if kind != b"IHDR" or payload != struct.pack(">IIBBBBB", EDGE, EDGE, 8, 2, 0, 0, 0):
                raise ValueError("PNG dimensions or codec changed")
        elif kind == b"IDAT":
            pixels = decoded.decompress(payload)
            pixel_hash.update(pixels)
            byte_count += len(pixels)
        elif kind != b"IEND" or size or end + 4 != len(media):
            raise ValueError("unexpected PNG chunk")
        else:
            break
        offset = end + 4
    else:
        raise ValueError("missing PNG IEND")
    if (
        not decoded.eof or decoded.unused_data or byte_count != EDGE * (1 + EDGE * 3)
        or pixel_hash.hexdigest() != expected_pixels_sha
    ):
        raise ValueError("decoded scratch pixels changed")
    if ids != {name: identity(directory / name) for name in (MEDIA, TEXT)}:
        raise ValueError("scratch pair identity changed while reopening")
    return {
        "ids": ids,
        "bytes": len(caption) + len(media),
        "media_sha256": hashlib.sha256(media).hexdigest(),
        "caption_sha256": hashlib.sha256(caption).hexdigest(),
        "filtered_pixels_sha256": expected_pixels_sha,
    }


def compare(before, copied, final, *, confirmed, bytes_written):
    """Compute disjoint copy, cleanup, and net effects; never credit a retained source."""
    fields = ("physical_free_bytes", "caller_available_bytes")
    stages = (before, copied, final)
    for name in ("source", "target"):
        if len({stage[name]["volume"] for stage in stages}) != 1:
            raise ValueError(f"{name} volume identity changed")
    same = before["source"]["volume"] == before["target"]["volume"]

    def diff(left, right, axis, field):
        return right[axis][field] - left[axis][field]

    measurements = {
        key: {
            axis: {field: diff(start, end, axis, field) for field in fields}
            for axis in ("source", "target")
        }
        for key, start, end in (("copy", before, copied), ("cleanup", copied, final), ("net", before, final))
    }
    physical = "physical_free_bytes"
    # Budget for allocation rounding, FS metadata and transient noise. Out-of-band
    # readings are inconclusive, not product failures or positive release evidence.
    tolerance = max(128 * 1024, bytes_written // 30)
    source = measurements["cleanup"]["source"][physical]
    target = measurements["cleanup"]["target"][physical]
    copy_source = measurements["copy"]["source"][physical]
    copy_target = measurements["copy"]["target"][physical]
    same_net = measurements["net"]["source"][physical]
    consistent = (
        abs(source - bytes_written) <= tolerance
        and abs(copy_target + bytes_written) <= tolerance
        and (abs(same_net) <= tolerance if same else abs(copy_source) <= tolerance and abs(target) <= tolerance)
    )
    return {
        "topology": "same_volume" if same else "cross_volume",
        "same_volume_delta_must_not_be_summed": same,
        "phases_bytes": measurements,
        "calibration_tolerance_bytes": tolerance,
        "attributed_synthetic_source_release": (
            "not_eligible_source_retained" if not confirmed else
            "consistent_free_space_delta_on_scratch" if consistent else
            "inconclusive_metadata_or_other_writers"
        ),
    }


def copy_pair(source, target):
    for name in (MEDIA, TEXT):
        with (source / name).open("rb") as original, (target / name).open("xb") as output:
            shutil.copyfileobj(original, output, length=256 * 1024)
            output.flush()
            os.fsync(output.fileno())


def run(source_root, target_root, *, confirmed):
    # No existing media or paths relative to production BDM are accepted. Both
    # sides use unpredictable fresh children; originals remain untouched elsewhere.
    source_root = Path(source_root).resolve(strict=True)
    target_root = Path(target_root).resolve(strict=True)
    if not source_root.is_dir() or not target_root.is_dir():
        raise ValueError("both scratch parents must be existing directories")
    source = Path(tempfile.mkdtemp(prefix="bdm-qa-cap-source-", dir=source_root))
    target = Path(tempfile.mkdtemp(prefix="bdm-qa-cap-target-", dir=target_root))

    def read():
        return {name: volume_reading(path) for name, path in (("source", source), ("target", target))}

    pixels_sha = fixture(source)
    initial = reopen_pair(source, pixels_sha)
    if initial["bytes"] < EDGE * EDGE * 3:
        raise ValueError("scratch bytes too small for a capacity probe")
    before = read()
    copy_pair(source, target)
    destination = reopen_pair(target, pixels_sha)
    if (
        reopen_pair(source, pixels_sha) != initial
        or any(destination[name] != initial[name] for name in initial if name != "ids")
        or set(destination["ids"].values()) & set(initial["ids"].values())
    ):
        raise ValueError("source-retention/owned-copy identity verification failed")
    copied = read()
    if any(copied[axis]["volume"] != before[axis]["volume"] for axis in ("source", "target")):
        raise ValueError("volume identity changed before cleanup")
    if confirmed:
        # Verification and copy file handles have left their with blocks. No glob,
        # recursive delete, existing dataset input, or unconfirmed filesystem removal.
        for name in (MEDIA, TEXT):
            if identity(source / name) != initial["ids"][name]:
                raise ValueError("generated source was replaced before cleanup")
        for name in (MEDIA, TEXT):
            (source / name).unlink()
        if any((source / name).exists() for name in (MEDIA, TEXT)):
            raise ValueError("generated source remained after confirmed cleanup")
    elif reopen_pair(source, pixels_sha) != initial:
        raise ValueError("retention control failed")
    if reopen_pair(target, pixels_sha) != destination:
        raise ValueError("target did not reopen identically after final phase")
    final = read()
    return {
        "scope": "synthetic_scratch_capacity_calibration_only_no_bdm_operations",
        "source_dir": str(source),
        "target_dir": str(target),
        "source_retained": not confirmed,
        "confirmed_generated_source_cleanup": confirmed,
        "target_pair_after_reopen": destination,
        "stages": {"before_transfer": before, "verified_copy_source_retained": copied, "final": final},
        "comparison": compare(before, copied, final, confirmed=confirmed, bytes_written=initial["bytes"]),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source-scratch", required=True, type=Path)
    parser.add_argument("--target-scratch", required=True, type=Path)
    parser.add_argument("--confirm", choices=(CONFIRM,), help="only delete files freshly created by this run")
    args = parser.parse_args()
    print(json.dumps(run(args.source_scratch, args.target_scratch, confirmed=args.confirm == CONFIRM), indent=2))


if __name__ == "__main__":
    main()
