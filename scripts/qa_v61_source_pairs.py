"""Reopen and independently verify 1,024 synthetic PNG/TXT pairs. No existing gallery is accepted.

make_fixture() creates an absent child inside a caller-owned test tempdir (never overwrites).
The frozen oracle belongs outside the intake folder. This does not exercise BDM import/move.
"""
from dataclasses import dataclass
import hashlib
import json
from pathlib import Path
import stat
import struct
import tempfile
import zlib

if __package__:
    from .qa_v61_import import png
else:
    from qa_v61_import import png


COUNT = 1024


@dataclass(frozen=True)
class Pair:
    index: int
    image_sha: str
    text_sha: str


def digest(blob):
    return hashlib.sha256(blob).hexdigest()


def members(root, index):
    # Spread sources beneath immediate child directories to exercise real folder intake.
    folder = root / f'分组 {index // 64:02d}'
    stem = f'原画 {index:04d}'
    return folder / (stem + '.png'), folder / (stem + '.txt')


def caption(index):
    return f'样本 {index:04d}。左と右。Field {index:04d}.\r\n原文を保持。\n'.encode('utf-8')


def size(index):
    return (1024, 1024) if index == 0 else (32 + index % 7, 24 + index % 11)


def make_fixture(root):
    """Return an immutable out-of-band oracle. mkdir/x mode protects pre-existing files."""
    root.mkdir()
    pairs = []
    for i in range(COUNT):
        image, text = members(root, i)
        if i % 64 == 0:
            image.parent.mkdir()
        data = png(0x202000 + i, *size(i))
        words = caption(i)
        for p, payload in ((image, data), (text, words)):
            with p.open('xb') as f:
                f.write(payload)
        pairs.append(Pair(i, digest(data), digest(words)))
    return tuple(pairs)


def checked(flag, message):
    if not flag:
        raise ValueError(message)


def verify_pixels(data, index):
    """Independent decoder for the deliberately simple RGB8 fixture profile."""
    checked(data[:8] == b'\x89PNG\r\n\x1a\n', 'bad PNG signature')
    chunks = []
    at = 8
    while at + 12 <= len(data):
        count = int.from_bytes(data[at:at+4], 'big')
        tag = data[at+4:at+8]
        payload = data[at+8:at+8+count]
        crc = int.from_bytes(data[at+8+count:at+12+count], 'big')
        checked(len(payload) == count and zlib.crc32(tag + payload) == crc, 'bad fixture chunk')
        chunks.append((tag, payload))
        at += count + 12
    checked(at == len(data) and [k for k, _ in chunks] == [b'IHDR', b'IDAT', b'IEND'],
            'unexpected fixture PNG structure')
    width, height, depth, typ, compression, filtering, interlace = struct.unpack('>IIBBBBB', chunks[0][1])
    checked((width, height) == size(index) and (depth, typ, compression, filtering, interlace) == (8, 2, 0, 0, 0),
            'wrong fixture dimensions/profile')
    row = b'\0' + (0x202000 + index).to_bytes(3, 'big') * width
    # Bound decompression to this known tiny profile (one 1024-square calibration).
    decoder = zlib.decompressobj()
    expected = len(row) * height
    pixels = decoder.decompress(chunks[1][1], expected + 1)
    checked(decoder.eof and not decoder.unused_data and not decoder.unconsumed_tail and pixels == row * height,
            'wrong pixels or truncated fixture stream')


def verify(root, pairs):
    checked(len(pairs) == COUNT and [p.index for p in pairs] == list(range(COUNT)), 'incomplete oracle')
    checked(len({p.image_sha for p in pairs}) == len({p.text_sha for p in pairs}) == COUNT,
            'fixture does not contain 1024 distinct image/text contents')
    checked(stat.S_ISDIR(root.lstat().st_mode) and not root.is_symlink() and
            not getattr(root.lstat(), 'st_file_attributes', 0) & 0x400, 'fixture root is not a directory')
    expected = set()
    ids = set()
    totals = [0, 0]
    for pair in pairs:
        image, txt = members(root, pair.index)
        expected.update((image, txt))
        checked(stat.S_ISDIR(image.parent.lstat().st_mode) and not image.parent.is_symlink() and
                not getattr(image.parent.lstat(), 'st_file_attributes', 0) & 0x400, 'invalid subfolder')
        for n, path in enumerate((image, txt)):
            info = path.lstat()
            checked(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and info.st_size <= 128 * 1024 and
                    not getattr(info, 'st_file_attributes', 0) & 0x400, 'invalid file type/link/size')
            identifier = (info.st_dev, info.st_ino)
            checked(info.st_ino != 0 and identifier not in ids, 'missing or repeated filesystem identity')
            ids.add(identifier)
            totals[n] += info.st_size
        pixels, words = image.read_bytes(), txt.read_bytes()
        checked(digest(pixels) == pair.image_sha and digest(words) == pair.text_sha, 'pair hash changed')
        checked(words == caption(pair.index), 'caption changed including newline/UTF-8')
        verify_pixels(pixels, pair.index)
    checked(set(root.iterdir()) == {p.parent for p in expected} and
            {p for d in root.iterdir() for p in d.iterdir()} == expected, 'unexpected fixture entries')
    summary = '\n'.join(f'{p.index}:{p.image_sha}:{p.text_sha}' for p in pairs)
    return dict(pairs=COUNT, physically_distinct_files=len(ids), images_bytes=totals[0], txt_bytes=totals[1],
                pair_ledger_sha256=digest(summary.encode()), scope='reopened-generated-sources-only')


def smoke():
    with tempfile.TemporaryDirectory(prefix='bdm-v61-r2-pairs-') as tmp:
        source = Path(tmp) / 'sources'
        frozen = make_fixture(source)
        return verify(source, frozen)


if __name__ == '__main__':
    print(json.dumps(smoke(), sort_keys=True))
