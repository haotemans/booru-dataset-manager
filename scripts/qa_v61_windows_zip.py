"""Validate an official BDM Windows ZIP offline against independent Actions metadata."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import tempfile
from zipfile import ZipFile

if __package__:
    from . import bdm_windows_package as pkg
else:
    import bdm_windows_package as pkg


def inspect(archive, expected_sha, expected_build, execute=False):
    """Allow only package payload names in a new private directory. No user gallery."""
    if not re.fullmatch('[0-9a-f]{64}', expected_sha):
        raise ValueError('Supply the ZIP digest from Actions.')
    if execute and os.name != 'nt':
        raise ValueError('Running the official package requires Windows.')
    with archive.open('rb') as stream, tempfile.TemporaryDirectory(prefix='bdm-v61-zip-') as temp:
        if hashlib.file_digest(stream, 'sha256').hexdigest() != expected_sha:
            raise ValueError('ZIP digest differs from Actions.')
        stream.seek(0)
        root = Path(temp).resolve() / 'package'
        root.mkdir()
        wanted = set(pkg.PAYLOAD) | {'SHA256SUMS'}
        used = set()
        size = 0
        with ZipFile(stream) as z:
            infos = z.infolist()
            if len(infos) > len(wanted) + 1:
                raise ValueError('Unexpected package members.')
            (root / 'scripts').mkdir()
            for i in infos:
                name = i.filename
                if name in used or i.flag_bits & 1:
                    raise ValueError('Repeated/encrypted member.')
                used.add(name)
                mode = stat.S_IFMT(i.external_attr >> 16)
                if name == 'scripts/' and i.is_dir() and mode in (stat.S_IFDIR, 0):
                    continue
                size += i.file_size
                if name not in wanted or mode not in (0, stat.S_IFREG) or size > (512 << 20):
                    raise ValueError('Unexpected package member, type or size.')
                with z.open(i) as source, (root / name).open('xb') as dst:
                    shutil.copyfileobj(source, dst)
        if used - {'scripts/'} != wanted:
            raise ValueError('Incomplete official package.')
        # ZIP digest is externally pinned; BUILD is separately bound to expected run.
        digest = pkg.sha256(root / 'SHA256SUMS')
        pkg.verify(root, expected_build, digest)
        receipt = {'scope': 'verified_windows_package', 'build': expected_build,
                   'zip_sha256': expected_sha, 'manifest_sha256': digest,
                   'desktop_sha256': pkg.sha256(root / 'bdm-desktop.exe'),
                   'cli_sha256': pkg.sha256(root / 'bdm.exe'), 'physical_acceptance': 'NOT_TESTED'}
        if execute:
            with tempfile.TemporaryDirectory(prefix='fixture-', dir=temp) as scratch:
                receipt['cli_fixture'] = pkg.check_gallery_cli(root / 'bdm.exe', Path(scratch))
            pkg.verify(root, expected_build, digest)
        return receipt


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('zip', type=Path)
    p.add_argument('--sha256', required=True, help='Independent ZIP digest from Actions')
    p.add_argument('--commit', required=True, help='CI checkout SHA (merge SHA for pull_request)')
    p.add_argument('--head', required=True, help='Exact PR head, or checkout SHA for dispatch/push')
    p.add_argument('--run', required=True, type=int)
    p.add_argument('--attempt', required=True, type=int)
    p.add_argument('--event', required=True, choices=('push', 'workflow_dispatch', 'pull_request'))
    p.add_argument('--run-cli', action='store_true', help='Windows only; package CLI gallery smoke, not desktop')
    a = p.parse_args()
    if (not all(re.fullmatch('[0-9a-f]{40}', v) for v in (a.commit, a.head)) or
            min(a.run, a.attempt) < 1 or (a.event != 'pull_request' and a.head != a.commit)):
        p.error('Invalid Actions provenance.')
    build = dict(repository='haotemans/booru-dataset-manager', commit=a.commit, head=a.head,
                 run_id=a.run, attempt=a.attempt, event=a.event)
    print(json.dumps(inspect(a.zip, a.sha256, build, a.run_cli), sort_keys=True))


if __name__ == '__main__':
    main()
