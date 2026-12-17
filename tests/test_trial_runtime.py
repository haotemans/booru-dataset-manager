"""Run real BDM subprocesses on unique generated PNGs; no external model or personal gallery."""
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest
import zlib


SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"
MODEL = "mock-trial-host"


def fixture(n):
    def chunk(kind, payload):
        body = kind + payload
        return struct.pack(">I", len(payload)) + body + struct.pack(">I", zlib.crc32(body))
    rows = (b"\x00" + bytes([n % 256, n // 256, 45]) * 768) * 768
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 768, 768, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def mock_pipe(binary, root, job, count):
    config = root / "mock.json"
    config.write_text(json.dumps(dict(job_id=job, run_id="mock-fixture", allow_local_host=True,
                                      max_calls=count, workers=1, timeout_seconds=60)))
    cmd = [binary, "vision-run", "--catalog", root / "catalog.sqlite3", "--project-root", root,
           "--library-root", root / "library", "--input", config, "--allow-writes"]
    env = {k: v for k, v in os.environ.items() if k.upper() in {"PATH", "SYSTEMROOT"}}
    env.update({k: str(root) for k in ("HOME", "USERPROFILE", "TMP", "TEMP", "TMPDIR")})
    summary = None
    previews = set()
    with subprocess.Popen(cmd, cwd=root, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
        def send(**kwargs):
            child.stdin.write(json.dumps(kwargs).encode() + b"\n")
            child.stdin.flush()
        try:
            for line in child.stdout:
                frame = json.loads(line)
                if frame["event"] == "policy":
                    prefix = hashlib.sha256(frame["instructions"].encode()).hexdigest()
                    send(prefix_sha256=prefix, available_models=[MODEL])
                if frame["event"] == "infer":
                    preview = frame["display_preview"]
                    data = child.stdout.read(preview["byte_length"])
                    if (not data.startswith(b"\xff\xd8") or hashlib.sha256(data).hexdigest() != preview["sha256"]
                            or frame["media_id"] in previews or frame["operation"] != "work_assess"
                            or frame["model"] != MODEL):
                        raise ValueError("unexpected preview or route")
                    previews.add(frame["media_id"])
                    # Fictional structured decisions solely to exercise special-use routing.
                    send(request_id=frame["request_id"], inspected_preview_sha256=preview["sha256"],
                         model=MODEL, model_version="synthetic-v1",
                         payload=dict(decision="keep", retained_elements=[], style="synthetic",
                                      reason="Synthetic transport fixture only",
                                      curation=dict(artwork_type="expression_sheet", suitable_for=["contact_sheet"],
                                                    watermarks=[], strengths=["fixture"], defects=[],
                                                    confidence=0.95, scores={"completion": 80})))
                if frame["event"] == "summary":
                    summary = frame
            if child.wait(timeout=20) or not summary or len(previews) != count:
                raise ValueError(f"mock trial failed: {summary}")
        finally:
            if child.poll() is None:
                child.kill()
    return summary


@unittest.skipUnless(os.getenv("BDM_TEST_BIN"), "set BDM_TEST_BIN to a trusted BDM executable")
class Trial(unittest.TestCase):
    def test_native_cohorts_and_blind_evidence(self):
        binary = Path(os.environ["BDM_TEST_BIN"]).resolve(strict=True)
        fixture_count = int(os.environ.get("BDM_TRIAL_SYNTHETIC_SIZE", "20"))
        self.assertIn(fixture_count, (20, 100, 1000))
        with tempfile.TemporaryDirectory(prefix="bdm-trial-") as temp:
            root = Path(temp).resolve()
            images = root / "images"
            images.mkdir()
            for i in range(fixture_count):
                (images / f"{i}.png").write_bytes(fixture(i))

            def cli(op, *options, fail=False):
                result = subprocess.run([sys.executable, SCRIPTS / "bdm_visual_trial.py",
                                         op, "--bdm", binary, *options], cwd=root, capture_output=True, timeout=600)
                self.assertEqual(result.returncode, 2 if fail else 0, result.stderr)
                return json.loads(result.stderr if fail else result.stdout)

            seen, prior = set(), []
            for size in [s for s in (20, 100, 1000) if s <= fixture_count]:
                trial, template, observed = root / str(size), root / f"blank-{size}", root / f"observed-{size}"
                options = ["--images", images, "--size", str(size), "--trial", trial, "--kind", "synthetic",
                           "--preferred-model", MODEL, "--template", template]
                current = size - len(seen)
                info = cli("start", *options, *(["--prior", *prior] if prior else []))
                self.assertEqual(info["preflight"], {"triage": current})
                self.assertFalse(info["host_started"])
                cli("start", *options, fail=True)
                before = cli("report", "--trial", trial)
                self.assertEqual(before["screening"]["no_final_receipt"], current)
                self.assertIsNone(before["inference"]["calls"])
                summary = mock_pipe(binary, trial, info["job_id"], current)
                self.assertEqual(summary["accepted_receipts"], current)
                after = cli("report", "--trial", trial, "--observations", observed)
                self.assertFalse(after["production_verified"])
                self.assertEqual(after["inference"]["reported_models"], [MODEL])
                self.assertEqual(after["inference"]["host_usage"]["reports"], current)
                self.assertIsNone(after["inference"]["cache_hit_rate"])
                self.assertIsNone(after["inference"]["reported_cost_microusd"])
                self.assertEqual(after["screening"]["special_use"], current)
                self.assertEqual(after["screening"]["no_final_receipt"], 0)
                new = {json.loads(line)["image_sha256"] for line in observed.read_bytes().splitlines()}
                self.assertEqual(len(new), current)
                self.assertFalse(new & seen)
                seen |= new
                prior.append(trial)
                self.assertEqual(len(seen), size)
                score = subprocess.run([sys.executable, SCRIPTS / "bdm_visual_eval.py", "score",
                                        "--images", images, "--gold", template, "--observations", observed],
                                       cwd=root, check=True, capture_output=True, timeout=60)
                result = json.loads(score.stdout)
                self.assertEqual(result["observed_images"], current)
                self.assertEqual(result["labeled_images"], 0)
                self.assertIsNone(result["rates"]["premium_precision"]["rate"])
                cli("report", "--trial", trial, "--observations", observed, fail=True)
                print(f"synthetic cohort {size}: new={current}, mock receipts={summary['accepted_receipts']}, "
                      f"preflight_seconds={info['preparation_seconds']:.3f}", flush=True)
            meta = trial / "trial.json"
            state = json.loads(meta.read_bytes())
            state["plan_sha256"] = "0"*64
            meta.write_text(json.dumps(state))
            cli("report", "--trial", trial, fail=True)
