"""Offline 1,000-input copy-mode gate. No input gallery, catalog or cleanup path is accepted.

Run: python -B scripts/qa_v61_import.py <trusted-bdm>. Emits aggregate JSON only.
This measures CLI preflight, publishing, deduplication and raw source retention;
it does not measure the training-master encoder, desktop or physical hardware.
"""
import argparse
import base64
from collections import Counter
from contextlib import closing
from dataclasses import dataclass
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

# Deterministic 19x23 solid-color inputs: static JPEG + lossless WebP, two-frame
# lossless WebP and APNG. Generated offline with Pillow; no runtime dependency.
SAMPLES = {
    'jpeg': '/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/2wBDAQkJCQwLDBgNDRgyIRwhMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjL/wAARCAAXABMDASIAAhEBAxEB/8QAFQABAQAAAAAAAAAAAAAAAAAAAAX/xAAUEAEAAAAAAAAAAAAAAAAAAAAA/8QAFgEBAQEAAAAAAAAAAAAAAAAAAAQF/8QAFBEBAAAAAAAAAAAAAAAAAAAAAP/aAAwDAQACEQMRAD8AjAImcAAAAAA//9k=',
    'webp': 'UklGRh4AAABXRUJQVlA4TBEAAAAvEoAFAAdQvTa1qf+BiOh/AAA=',
    'anim_webp': 'UklGRoYAAABXRUJQVlA4WAoAAAACAAAAEgAAFgAAQU5JTQYAAAAAAAAAAABBTk1GKgAAAAAAAAAAABIAABYAAGQAAAJWUDhMEQAAAC8SgAUAB1C9NrWp/4GI6H8AAEFOTUYoAAAAAAAAAAAAEgAAFgAAZAAAAFZQOEwQAAAALxKABQAHENVvWf8DEdH/AA==',
}
# The APNG includes both frame controls and a separately compressed second frame.
SAMPLES['apng'] = ('iVBORw0KGgoAAAANSUhEUgAAABMAAAAXCAIAAABmo+ONAAAACGFjVEwAAAACAAAAAPONk3A'
                   'AAAAaZmNUTAAAAAAAAAATAAAAFwAAAAAAAAAAAAEACgAAWxFGlgAAAB1JREFUeJxj9K3yZSA'
                   'LMJGnbVTnqM5RnaM6h7ROABl6AULKtQhIAAAAGmZjVEwAAAABAAAAEwAAABcAAAAAAAAA'
                   'AAABAAoAAMBirEIAAAAhZmRBVAAAAAJ4nGP8xZDKQBZgIk/bqM5RnaM6R3UOaZ0AoFoB'
                   'jWnQ9JgAAAAASUVORK5CYII=')


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def png(index, w, h, alpha=False):
    def chunk(tag, raw):
        return struct.pack('>I', len(raw)) + tag + raw + struct.pack('>I', zlib.crc32(tag + raw))

    rgb = index.to_bytes(3, 'big')
    row = ((rgb + b'\x00' if alpha else rgb) * (w // 2)
           + (rgb + b'\x7f' if alpha else rgb) * (w - w // 2))
    return (b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 6 if alpha else 2, 0, 0, 0))
            + chunk(b'IDAT', zlib.compress((b'\x00' + row) * h)) + chunk(b'IEND', b''))


@dataclass(frozen=True)
class Sample:
    path: Path
    kind: str
    dims: tuple | None
    digest: str
    text: bytes | None


def materialize(directory):
    rows = []
    for i in range(1000):
        slot = i % 50
        kind, dims, ext = 'png', (32, 33), 'png'
        if slot < 2:
            kind, dims = ('wide', (4096, 8)) if slot == 0 else ('tall', (8, 4096))
        elif slot == 2:
            kind = 'alpha'
        elif 3 <= slot <= 6:
            kind = ('jpeg', 'webp', 'anim_webp', 'apng')[slot - 3]
            ext = {'jpeg': 'jpg', 'webp': 'webp', 'anim_webp': 'webp', 'apng': 'png'}[kind]
            dims = None if kind in ('anim_webp', 'apng') else (19, 23)
        elif slot == 7:
            kind, dims = 'damaged', None
        elif slot == 9:
            kind = 'same_bytes_different_txt'
        if kind in SAMPLES:
            data = base64.b64decode(SAMPLES[kind], validate=True)
        elif kind == 'damaged':
            data = b'\x89PNG\r\n\x1a\n'  # incomplete, not an expensive/dangerous payload
        else:
            data = png(i - 1 if slot == 9 else i, *dims, alpha=(kind == 'alpha'))
        path = directory / f'素材 {i:04d}.{ext}'
        path.write_bytes(data)
        text = None if slot == 10 else b'' if slot == 11 else f'角色甲と乙, 左は「あ」; Right star. {i}\r\n'.encode()
        if text is not None:
            path.with_suffix('.txt').write_bytes(text)
        rows.append(Sample(path, kind, dims, sha(data), text))
    return rows


def child_env(root):
    # No inherited BDM settings, credentials, optional providers or real ledger.
    env = {k: v for k, v in os.environ.items() if k.upper() in ('SYSTEMROOT', 'WINDIR')}
    env.update({k: str(root) for k in ('HOME', 'USERPROFILE', 'TMPDIR', 'TMP', 'TEMP',
                                        'APPDATA', 'LOCALAPPDATA', 'XDG_CONFIG_HOME', 'XDG_CACHE_HOME',
                                        'XDG_STATE_HOME', 'XDG_DATA_HOME')})
    return env


def run(binary):
    with tempfile.TemporaryDirectory(prefix='bdm-v61-qa-') as temp:
        root = Path(temp).resolve()
        db, lib, src = root / 'qa.sqlite3', root / 'library', root / '合成输入'
        lib.mkdir()
        src.mkdir()
        rows = materialize(src)
        env = child_env(root)

        def call(op, args, write=False, ok=True):
            cmd = [binary, op, '--catalog', db, '--project-root', root, '--library-root',
                   lib, '--input', '-']
            if write:
                cmd.append('--allow-writes')
            p = subprocess.run(cmd, input=json.dumps(args).encode(), capture_output=True,
                               timeout=150, cwd=root, env=env)
            require(p.returncode == (0 if ok else 2), f'{op}: unexpected exit {p.returncode}')
            return json.loads(p.stdout)

        def read(sql):
            with closing(sqlite3.connect(db.as_uri() + '?mode=ro', uri=True)) as conn:
                return conn.execute(sql).fetchall()

        def media_counts():
            return [read(f'SELECT count(*) FROM {table}')[0][0]
                    for table in ('media', 'media_sources', 'collection_media', 'collections', 'import_journal')]

        require(call('init', {}, True)['initialized'], 'new catalog not ready')
        args = dict(reason='synthetic copy gate', model='offline', minimum_short_side=1,
                    flatten_transparency=False)
        first = rows[0]
        seed = call('import_local', dict(args, paths=[str(first.path)], collection='qa_fixture'), True)
        require(seed['imported_count'] == 1, 'seed failed')
        args['collection_id'] = seed['collection_id']
        stored = {first.digest}
        tally = Counter()
        for start in range(0, 1000, 50):
            batch = rows[start:start + 50]
            payload = dict(args, paths=[str(r.path) for r in batch], dry_run=True)
            before = media_counts()
            mixed = call('import_local', payload, True)
            require(not mixed['can_import'] and mixed['plan_sha256'] is None, 'mixed batch not blocked')
            require(len(mixed['plan']['items']) == len(batch), 'missing preview receipt')
            seen = set()
            for row, item in zip(batch, mixed['plan']['items']):
                expected = ('invalid_image' if row.dims is None else
                            'managed_duplicate' if row.digest in stored else
                            'batch_duplicate' if row.digest in seen else 'new')
                require(item['status'] == expected, f'{row.kind}: {item["status"]} != {expected}')
                require(Path(item['path']) == row.path and item['txt_present'] == (row.text is not None),
                        'path or TXT receipt mismatch')
                if row.dims is not None:
                    require(tuple(item['dimensions']) == row.dims and item['source_sha256'] == row.digest,
                            f'{row.kind}: wrong dimensions or digest')
                    seen.add(row.digest)
                tally[expected] += 1
            require(media_counts() == before, 'preview changed catalog counts')
            clean = dict(args, paths=[str(r.path) for r in batch if r.dims is not None])
            plan = call('import_local', dict(clean, dry_run=True), True)
            require(plan['can_import'] and plan['plan_sha256'], 'valid split was rejected')
            receipt = call('import_local', dict(clean, expected_plan_sha256=plan['plan_sha256']), True)
            require(receipt['imported_count'] == len(seen - stored)
                    and receipt['duplicate_count'] == len(clean['paths']) - len(seen - stored)
                    and receipt['txt_imported'] is False and receipt['source_cleanup'] == 'disabled',
                    'copy receipt failed')
            stored.update(seen)
            print(json.dumps(dict(completed_inputs=start + len(batch), originals=len(stored))),
                  file=sys.stderr, flush=True)

        # Each directory has three original.* TXT sidecars as well as a preview.
        # Bind exactly one byte-identical image to its own recorded source folder,
        # rather than treating every file named original.* as a source image.
        expected = {}
        for row in rows:
            if row.dims is not None:
                key = hashlib.md5(row.path.read_bytes(), usedforsecurity=False).hexdigest()
                expected[key] = ('original' + row.path.suffix, row.digest)
        entries = list((lib / 'originals').iterdir())
        require(len(entries) == len(expected) == len(stored)
                and {p.name for p in entries} == expected.keys(), 'managed directory mismatch')
        for folder in entries:
            image_name, digest = expected[folder.name]
            require({p.name for p in folder.iterdir()} ==
                    {image_name, 'original.txt', 'original.raw_tags.txt', 'original.tags.txt', 'preview.png'},
                    'unexpected managed image, preview or sidecar layout')
            image = folder / image_name
            require(image.is_file() and image.stat().st_nlink == 1 and sha(image.read_bytes()) == digest,
                    'stored image differs from its own generated source')
        require(read('SELECT count(*) FROM media') == [(len(stored),)] and
                read('SELECT count(*) FROM import_journal') == [(0,)], 'catalog count or journal mismatch')
        require(read('PRAGMA quick_check') == [('ok',)] and not read('PRAGMA foreign_key_check'), 'invalid catalog')
        for row in rows:
            text = row.path.with_suffix('.txt')
            require(sha(row.path.read_bytes()) == row.digest and
                    (not text.exists() if row.text is None else text.read_bytes() == row.text), 'source changed')
        require(len(list(src.iterdir())) == len(rows) + sum(r.text is not None for r in rows), 'source tree changed')
        return dict(scope='copy_only_local_cli', samples=len(rows), preflight=dict(tally), originals=len(stored),
                    kinds=dict(Counter(r.kind for r in rows)), absent_txt=sum(r.text is None for r in rows),
                    empty_txt=sum(r.text == b'' for r in rows), database_check='ok',
                    binary_sha256=file_digest(binary), physical_acceptance='NOT_TESTED')


def file_digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    print(json.dumps(run(parser.parse_args().binary.resolve(strict=True)), sort_keys=True))
