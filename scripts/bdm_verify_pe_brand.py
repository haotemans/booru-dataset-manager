"""Verify the linked icon group in the final BDM x64 Windows EXE without executing it.

Independent acceptance only. In a disposable Python environment install
pefile==2024.8.26; then run: python scripts/bdm_verify_pe_brand.py bdm-desktop.exe
Use approved logo files from the exact tested source tree. This does not verify
what Explorer, taskbar, Alt+Tab, or an interactive desktop actually displays.
"""

import argparse
import hashlib
import json
import mmap
import struct
from pathlib import Path

SIZES = {16, 32, 48, 64, 128, 256}
GROUP_ENTRY = struct.Struct("<BBBBHHIH")
BRAND = Path(__file__).resolve().parents[1] / "apps" / "desktop" / "brand"


def check_group(group, icons, brand):
    if group[:6] != struct.pack("<HHH", 0, 1, len(SIZES)) or len(group) != 6 + GROUP_ENTRY.size * len(SIZES):
        raise ValueError("icon group count or length differs from six approved sizes")
    checked = {}
    ids = set()
    for w, h, _, reserved, planes, bits, size, icon_id in GROUP_ENTRY.iter_unpack(group[6:]):
        pixels = w or 256
        if (w != h or pixels not in SIZES or pixels in checked or icon_id in ids
                or reserved != 0 or planes != 1 or bits != 32):
            raise ValueError("unexpected or repeated icon group entry")
        payload = icons.get(icon_id)
        if payload is None or len(payload) != size or payload != (brand / f"{pixels}.png").read_bytes():
            raise ValueError(f"resource for {pixels}px differs from the approved PNG")
        checked[pixels] = hashlib.sha256(payload).hexdigest()
        ids.add(icon_id)
    return checked


def verify(path, brand):
    import pefile  # This optional dependency is specific to the offline verifier.

    with path.open("rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as image:
        return verify_image(image, brand, pefile)


def verify_image(image, brand, pefile):
    with pefile.PE(data=image, fast_load=True) as pe:
        if pe.FILE_HEADER.Machine != 0x8664:
            raise ValueError("expected Windows x64 PE")
        pe.parse_data_directories(directories=[pefile.DIRECTORY_ENTRY["IMAGE_DIRECTORY_ENTRY_RESOURCE"]])
        if not hasattr(pe, "DIRECTORY_ENTRY_RESOURCE"):
            raise ValueError("missing Windows resource directory")
        groups, icons = {}, {}
        for kind in pe.DIRECTORY_ENTRY_RESOURCE.entries:
            if kind.id not in (3, 14):  # RT_ICON, RT_GROUP_ICON
                continue
            for name in kind.directory.entries:
                if kind.id == 14 and name.id != 1:
                    continue
                for lang in name.directory.entries:
                    data = lang.data.struct
                    target = icons if kind.id == 3 else groups
                    key = (lang.id, name.id)
                    if key in target or not 0 < data.Size <= 1 << 20:
                        raise ValueError("duplicate or oversized PE icon resource")
                    target[key] = pe.get_data(data.OffsetToData, data.Size)
        if not groups:
            raise ValueError("missing RT_GROUP_ICON/1")
        checked = {language: check_group(group, {i: blob for (l, i), blob in icons.items() if l == language}, brand)
                   for (language, _), group in groups.items()}
        return {"sha256": hashlib.sha256(image).hexdigest(), "icon_groups": checked, "scope": "linked_pe_resources_only"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executable", type=Path)
    parser.add_argument("--brand", type=Path, default=BRAND)
    args = parser.parse_args()
    try:
        import pefile
    except ImportError:
        parser.exit(2, "Offline verifier requires pefile==2024.8.26 in the QA environment.\n")
    try:
        result = verify(args.executable, args.brand)
    except (ValueError, OSError, pefile.PEFormatError, AttributeError, struct.error) as error:
        parser.exit(1, f"Cannot verify Windows branding: {error}\n")
    print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    main()
