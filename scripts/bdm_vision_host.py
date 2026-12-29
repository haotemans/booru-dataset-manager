"""Host-owned Python adapter for BDM's private vision-run pipes.

Import from a trusted SDK process. No provider client, arbitrary executable
discovery, endpoint, consent, credentials, or inference is implied by BDM.
The host must implement the two callbacks; there is no default upload path.
"""

import hashlib
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory


_MAX_HEADER = 2 * 1024 * 1024


def _read(stream):
    line = stream.readline(_MAX_HEADER + 1)
    if not line.endswith(b"\n") or len(line) > _MAX_HEADER:
        raise RuntimeError("Missing or oversized BDM frame; reconcile dispatches")
    frame = json.loads(line)
    if not isinstance(frame, dict):
        raise RuntimeError("Bad BDM frame")
    return frame


def _send(stream, frame):
    line = json.dumps(frame, allow_nan=False).encode() + b"\n"
    if len(line) > _MAX_HEADER:
        raise RuntimeError("Oversized host response")
    stream.write(line)
    stream.flush()


def _absolute(path):
    path = Path(path)
    if not path.is_absolute():
        raise ValueError("All BDM paths must be absolute")
    return path.resolve(strict=True)


def run(*, bdm, catalog, project_root, library_root, job_id, run_id, model,
        max_calls, approve, infer, timeout_seconds=120, joint_finish=False,
        max_cost_microusd=None):
    """Run one narrowly scoped serial batch in the user's trusted host.

    approve(scope) must present this exact batch and require fresh approval.
    infer(policy, header, jpeg) must check per-call spending/transfer limits,
    inspect the given current image and return the actual protocol response
    including request ID and inspected SHA. The host retains its own credentials
    and must implement its own cancellation, provider timeout and deduplication.
    max_cost_microusd is a per-call upper bound the host must enforce,
    including a joint response. Omit it if the host cannot guarantee a cap.
    Exceptions abort the session without automatic retry.
    """
    if (type(job_id) is not int or job_id < 1 or type(max_calls) is not int
            or (max_cost_microusd is not None and (
                type(max_cost_microusd) is not int or not 0 <= max_cost_microusd <= 4294967295))
            or not 1 <= max_calls <= 10000 or type(timeout_seconds) is not int
            or not 1 <= timeout_seconds <= 300 or type(joint_finish) is not bool
            or not isinstance(run_id, str) or not isinstance(model, str)
            or not model or len(model) > 96 or model.lower() == "unknown"):
        raise ValueError("Invalid run scope")
    exe, db, root, library = map(_absolute, (bdm, catalog, project_root, library_root))
    if not exe.is_file() or not db.is_file() or not root.is_dir() or not library.is_dir():
        raise ValueError("Invalid BDM paths")
    # A user may switch, restore or relocate a gallery while the confirmation
    # dialog is open. The same job number in a different catalog is not consent.
    resources = (exe, db, root, library)
    identities = tuple(path.stat() for path in resources)

    def confirm_identity():
        for path, original in zip(resources, identities):
            if (not original.st_ino or path.resolve(strict=True) != path
                    or not os.path.samestat(original, path.stat())):
                raise PermissionError("BDM scope changed; obtain fresh batch approval")

    args = ["--catalog", db, "--project-root", root, "--library-root", library]
    env = {k: os.environ[k] for k in ("SystemRoot", "TEMP", "TMP") if k in os.environ}
    probe = subprocess.run([exe, "job_status", *args, "--input", "-"],
                           input=json.dumps({"job_id": job_id, "limit": 1}).encode(),
                           env=env, capture_output=True, check=True, timeout=30)
    status = json.loads(probe.stdout)
    if (status.get("job_id") != job_id or status.get("state") != "running"
            or status.get("handoff") != "agent"
            or status.get("handoff_pending") is not None
            or status["plan"]["mode"] not in ("curate", "annotate")):
        raise ValueError("A running Agent-owned visual job is required")
    confirm_identity()
    scope = dict(job_id=job_id, run_id=run_id, catalog=str(db), model=model,
                 max_cost_microusd=max_cost_microusd,
                 max_calls=max_calls, joint_finish=joint_finish, cost=None,
                 purpose=status["plan"]["mode"], outputs=status["plan"]["outputs"],
                 overwrite=status["plan"]["overwrite"], effects=status["plan"]["effects"],
                 library_root=str(library), job_images=status["progress"]["total"],
                 data="Current JPEG, task context, source tag vocabulary and identities")
    if approve(scope) is not True:
        raise PermissionError("Batch not approved; no preview dispatched")

    confirm_identity()
    config = dict(job_id=job_id, run_id=run_id, max_calls=max_calls,
                  allow_local_host=True, workers=1, timeout_seconds=timeout_seconds,
                  joint_finish=joint_finish)
    with TemporaryDirectory(prefix="bdm-host-") as tmp:
        file = Path(tmp).resolve() / "run.json"
        file.write_text(json.dumps(config), encoding="utf-8")
        with subprocess.Popen([exe, "vision-run", *args, "--input", file, "--allow-writes"],
                              env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.DEVNULL) as child:
            try:
                policy = _read(child.stdout)
                prefix = hashlib.sha256(policy["instructions"].encode()).hexdigest()
                if (policy["event"] != "policy" or policy["schema"] != "bdm-vision-host-v1"
                        or policy["prefix_sha256"] != prefix):
                    raise RuntimeError("Unexpected policy")
                hello = dict(prefix_sha256=prefix, available_models=[model], joint_finish=joint_finish)
                if max_cost_microusd is not None:
                    hello["max_cost_microusd_by_model"] = {model: max_cost_microusd}
                _send(child.stdin, hello)
                seen = set()
                while True:
                    header = _read(child.stdout)
                    if header["event"] == "summary":
                        if (child.wait(timeout=30) == 0) != header["ok"]:
                            raise RuntimeError("Inconsistent BDM exit; inspect job_status")
                        return header
                    if header["event"] == "receipt":
                        continue
                    if (header["event"] != "infer" or header["job_id"] != job_id
                            or header.get("max_cost_microusd") != max_cost_microusd
                            or header["model"] != model or len(seen) >= max_calls
                            or header["request_id"] in seen
                            or header["vision_context"]["prefix_sha256"] != prefix
                            or (header.get("joint_finish") and not joint_finish)):
                        raise RuntimeError("Dispatch outside approved scope")
                    seen.add(header["request_id"])
                    preview = header["display_preview"]
                    length = preview["byte_length"]
                    if type(length) is not int or not 1 <= length <= 8 * 1024 * 1024:
                        raise RuntimeError("Invalid preview size")
                    jpeg = child.stdout.read(length)
                    if (len(jpeg) != length or not jpeg.startswith(b"\xff\xd8")
                            or hashlib.sha256(jpeg).hexdigest() != preview["sha256"]):
                        raise RuntimeError("Preview integrity failure")
                    # No synthesized usage, model, request ID or image inspection.
                    confirm_identity()
                    reply = infer(policy, header, jpeg)
                    confirm_identity()
                    if reply["request_id"] != header["request_id"]:
                        raise RuntimeError("Provider reply belongs to another request")
                    _send(child.stdin, reply)
            finally:
                if child.poll() is None:
                    child.kill()
