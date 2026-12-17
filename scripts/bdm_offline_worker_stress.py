"""Run BDM's existing synthetic worker cohort with fail-closed socket isolation (Linux)."""
import argparse
import ctypes
import errno
import hashlib
import json
import os
from pathlib import Path
import re
import resource
import signal
import socket
import subprocess
import sys
import time


def sha256(path):
    with path.open('rb') as data:
        return hashlib.file_digest(data, 'sha256').hexdigest()


def block_network():
    # All workers, the daemon and the Python test inherit this kernel filter. No
    # other process is modified. Refuse to run if the filter cannot be installed.
    library = ctypes.CDLL('libseccomp.so.2')
    library.seccomp_init.argtypes = [ctypes.c_uint32]
    library.seccomp_init.restype = ctypes.c_void_p
    library.seccomp_syscall_resolve_name.argtypes = [ctypes.c_char_p]
    library.seccomp_rule_add.argtypes = [ctypes.c_void_p, ctypes.c_uint32, ctypes.c_int, ctypes.c_uint]
    library.seccomp_load.argtypes = [ctypes.c_void_p]
    library.seccomp_release.argtypes = [ctypes.c_void_p]
    ctx = library.seccomp_init(0x7fff0000)  # SCMP_ACT_ALLOW
    if not ctx:
        raise RuntimeError('cannot create test socket filter')
    try:
        for name in (b'socket', b'connect', b'sendto'):
            nr = library.seccomp_syscall_resolve_name(name)
            if nr < 0 or library.seccomp_rule_add(ctx, 0x50000 | errno.EPERM, nr, 0) != 0:
                raise RuntimeError('cannot deny ' + name.decode())
        if library.seccomp_load(ctx) != 0:
            raise RuntimeError('cannot activate test socket filter')
    finally:
        library.seccomp_release(ctx)
    try:
        with socket.socket(socket.AF_INET):
            pass
    except PermissionError as exc:
        if exc.errno == errno.EPERM:
            return
        raise
    raise RuntimeError('socket guard inactive')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bdm', type=Path, required=True)
    parser.add_argument('--binary-sha256', required=True)
    parser.add_argument('--size', type=int, choices=(20, 100, 1000), default=1000)
    args = parser.parse_args()
    exe = args.bdm.resolve(strict=True)
    if not re.fullmatch('[0-9a-f]{64}', args.binary_sha256) or sha256(exe) != args.binary_sha256:
        parser.error('unexpected BDM executable SHA-256')
    cpus = sorted(os.sched_getaffinity(0))[:3]
    os.sched_setaffinity(0, cpus)
    soft, hard = resource.getrlimit(resource.RLIMIT_AS)
    limit = min(x for x in (soft, hard, 2 << 30) if x != resource.RLIM_INFINITY)
    resource.setrlimit(resource.RLIMIT_AS, (limit, limit))
    block_network()
    root = Path(__file__).resolve().parents[1]
    test = root / 'tests' / 'test_worker_stress_runtime.py'
    print(json.dumps(dict(kind='preflight', socket_guard='EPERM', cpu_count=len(cpus),
                          per_process_address_bytes=limit, binary_sha256=args.binary_sha256,
                          test_sha256=sha256(test), size=args.size)), flush=True)
    start = time.monotonic()
    env = {'PATH': os.defpath, 'BDM_TEST_BIN': str(exe), 'BDM_WORKER_STRESS_SIZE': str(args.size)}
    with subprocess.Popen([sys.executable, '-B', str(test), '-v'], cwd=root, env=env,
                          close_fds=True, start_new_session=True) as p:
        try:
            p.wait(timeout=1000)
        except (subprocess.TimeoutExpired, KeyboardInterrupt):
            # Only this runner's child session; never leave an orphaned fixture daemon.
            try:
                os.killpg(p.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            raise
    unchanged = sha256(exe) == args.binary_sha256
    print(json.dumps(dict(kind='runner_exit', exit=p.returncode, executable_unchanged=unchanged,
                          elapsed_seconds=round(time.monotonic() - start, 3),
                          largest_child_rss_kib=resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss)))
    return p.returncode if unchanged else 1


if __name__ == '__main__':
    sys.exit(main())
