"""Offline reference diffusion trainer for a trusted BDM dataset freeze.

No pretrained weights, network, installation, catalog writes or image sidecars.
The bounded CPU step uses Diffusers and PyTorch, not the Anima model.
"""
import argparse
import hashlib
import io
import itertools
import json
import os
from pathlib import Path
import re
import subprocess
import stat


def digest(data):
    return hashlib.sha256(data).hexdigest()


def json_bytes(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode()


def checked_image(root, sample):
    from PIL import Image
    key = sample["image"]
    if not re.fullmatch(rf"part-[0-9]{{6}}/images/media_{sample['id']}\.(png|jpe?g|webp)", key):
        raise ValueError("unknown image key")
    path = root / key
    if path.resolve(strict=True) != path:
        raise ValueError("linked image")
    # Hash and decode the same byte string: no path reopen between the two.
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0) | getattr(os, "O_BINARY", 0)
    with os.fdopen(os.open(path, flags), "rb") as handle:
        info = os.fstat(handle.fileno())
        if (not stat.S_ISREG(info.st_mode) or info.st_size > 64 * 1024**2
                or not os.path.samestat(path.stat(), info)):
            raise ValueError("image changed")
        raw = handle.read(64 * 1024**2 + 1)
    if len(raw) > 64 * 1024**2 or digest(raw) != sample["image_sha256"]:
        raise ValueError("changed/oversize image")
    with Image.open(io.BytesIO(raw)) as im:
        if (list(im.size) != sample["image_size"] or im.width * im.height > 32_000_000
                or getattr(im, "n_frames", 1) != 1 or im.getexif().get(274, 1) != 1):
            raise ValueError("unsupported orientation/size/animation")
        return im.convert("RGB")


def checked_supplement(bundle, labels):
    if set(labels) != {"schema", "manifest_sha256", "dataset", "members"} or (
            labels["schema"] != "bdm-language-supplement-v1"
            or labels["manifest_sha256"] != bundle["manifest_sha256"]
            or labels["dataset"] != bundle["dataset"]):
        raise ValueError("language supplement belongs to a different frozen scope")
    found = {}
    known = {r["id"]: r for r in bundle["samples"]}
    for entry in labels["members"]:
        if set(entry) - {"id", "image_sha256", "caption_sha256", "source_language", "translation"}:
            raise ValueError("unknown member field")
        row = known.get(entry["id"])
        if (row is None or entry["id"] in found or entry["source_language"] not in ("zh", "en")
                or entry["image_sha256"] != row["image_sha256"]
                or entry["caption_sha256"] != digest(row["caption"].encode())):
            raise ValueError("stale, repeated or out-of-scope language member")
        translation = entry.get("translation")
        if translation is not None and (not isinstance(translation, str) or not translation.strip()
                                         or len(translation.encode()) > 65536 or "\0" in translation):
            raise ValueError("invalid human-provided translation")
        found[entry["id"]] = entry
    if set(found) != set(known):
        raise ValueError("declare the source language of every sample; no global fallback")
    return found


def verified_records(bdm, root, manifest, resolution):
    result = subprocess.run([bdm.resolve(strict=True), "trainer-records", "--frozen-export", root,
        "--manifest-sha256", manifest, "--partition", "train", "--resolution", str(resolution)],
        stdout=subprocess.PIPE, check=True)
    data = json.loads(result.stdout)
    if data.get("schema") != "bdm-trainer-records-v1" or data.get("manifest_sha256") != manifest:
        raise ValueError("unexpected verified trainer bundle")
    return data


def paired_labels(primary, counterpart, source_language):
    """Read two explicit freezes of reviewed member captions. Never infer a translation."""
    if (source_language not in ("zh", "en") or primary["partition"] != "train"
            or counterpart["partition"] != primary["partition"]
            or primary["dataset"]["id"] == counterpart["dataset"]["id"]):
        raise ValueError("expected two explicitly selected, different dataset scopes in train")
    main = {r["id"]: r for r in primary["samples"]}
    peer = {r["id"]: r for r in counterpart["samples"]}
    if (len(main) != len(primary["samples"]) or len(peer) != len(counterpart["samples"])
            or not main or set(main) != set(peer)):
        raise ValueError("dataset membership or partition differs")
    out = {}
    for mid, row in main.items():
        other = peer[mid]
        if (not row.get("dataset_caption") or not other.get("dataset_caption")
                or not row.get("cohort_id") or any(row[key] != other[key] for key in
                    ("image_sha256", "image_size", "cohort_id", "regions", "bucket"))):
            raise ValueError(f"member {mid}: caption origin or exact image/annotation/cohort differs")
        for record in (row, other):
            caption = record["caption"]
            if not caption.strip() or len(caption.encode()) > 65536 or "\0" in caption:
                raise ValueError(f"member {mid}: blank or oversized member caption")
        out[mid] = {"source_language": source_language, "translation": other["caption"]}
    return out


def pick(row, entry, seed, epoch, zh_bps, fallback):
    sample_key = json_bytes(["bdm-language-v1", seed, epoch, row["id"], row["image_sha256"]])
    # Multiply-high maps the full 64-bit range onto basis points.
    draw = int.from_bytes(hashlib.sha256(sample_key).digest()[:8], "big") * 10000 >> 64
    desired = "zh" if draw < zh_bps else "en"
    if entry["source_language"] == desired:
        return row["caption"], desired, False
    if entry.get("translation") is not None:
        return entry["translation"], desired, False
    if fallback == "source":
        return row["caption"], entry["source_language"], True
    raise ValueError("requested language missing on this member")


def project(box, plan, target):
    # Reject a crop that would cut annotated content rather than teaching a
    # full transcript against a fragment. No normalization of OCR strings.
    edges = []
    for i, v in enumerate(box):
        axis = i % 2
        pos = v * plan["resized"][axis] - 1000 * plan["offset"][axis]
        extent = 1000 * plan["output"][axis]
        if not 0 <= pos <= extent:
            raise ValueError("bucket clips a labelled region; review a different crop")
        n = pos * target[axis]
        edges.append(n // extent if i < 2 else (n + extent - 1) // extent)
    return edges


class FrozenSamples:
    def __init__(self, root, bundle, labels, args):
        self.root, self.rows, self.labels, self.args = root, bundle["samples"], labels, args

    def __len__(self):
        return len(self.rows)

    def __getitem__(self, index):
        import numpy as np
        import torch
        from PIL import Image
        epoch, index = index
        row = self.rows[index]
        b = row["bucket"]
        if not b:
            raise ValueError("sample has no admissible bucket at the requested resolution")
        text, language, fallback = pick(row, self.labels[row["id"]], self.args.seed, epoch,
                                        self.args.zh_bps, self.args.fallback)
        iw, ih = b["output"]
        x, y = b["offset"]
        image = checked_image(self.root, row).resize(b["resized"], Image.Resampling.LANCZOS)
        image = image.crop((x, y, x+iw, y+ih))
        # Preserve bucket aspect on a small CPU model grid. Coordinates undergo
        # exactly the same scale and centre trim as decoded pixels.
        target = tuple(max(4, round(8 * n/max(iw, ih))*4) for n in (iw, ih))
        image = image.resize(target, Image.Resampling.LANCZOS)
        pixels = torch.from_numpy(np.asarray(image).copy()).permute(2, 0, 1).float()/127.5-1
        regions = [(project(r["bbox_1000_xyxy"], b, target), r["text"], r["kind"])
                   for r in row["regions"]]
        return pixels, text, regions, {"id": row["id"], "epoch": epoch, "language": language,
            "fallback": fallback, "caption_sha256": digest(text.encode()), "bucket": [iw, ih],
            "grid": list(target), "regions": [{"box": box, "kind": kind, "text_sha256": digest(t.encode())}
                                                for box, t, kind in regions]}


def batches(rows, size):
    buckets = {}
    for i, row in enumerate(rows):
        if row["bucket"] is None:
            raise ValueError("ineligible bucket; no silent exclusion")
        buckets.setdefault(tuple(row["bucket"]["output"]), []).append(i)
    for key in sorted(buckets):
        ids = buckets[key]
        for at in range(0, len(ids), size):
            yield ids[at:at+size]


def epoch_batches(rows, size, seed, epoch):
    """Immutable epoch/index tickets, usable by any (even spawned) worker."""
    def order(domain, values):
        return digest(json_bytes([domain, seed, epoch, *values]))

    groups = {}
    for i, row in enumerate(rows):
        if row["bucket"] is None:
            raise ValueError("ineligible bucket; no silent exclusion")
        groups.setdefault(tuple(row["bucket"]["output"]), []).append(i)
    ordered = []
    for key, indexes in sorted(groups.items()):
        indexes.sort(key=lambda i: (order("bdm-index-v1", [rows[i]["id"], rows[i]["image_sha256"]]), i))
        for offset in range(0, len(indexes), size):
            batch = indexes[offset:offset+size]
            ordered.append((order("bdm-batch-v1", [key, [rows[i]["id"] for i in batch]]),
                            [(epoch, i) for i in batch]))
    return [group for _, group in sorted(ordered)]


def schedule(rows, args):
    process, cursors = [], []
    for epoch in range(args.epoch, args.epoch + args.epochs):
        groups = epoch_batches(rows, args.batch_size, args.seed, epoch)
        start = args.batch_offset if epoch == args.epoch else 0
        if not 0 <= start < len(groups):
            raise ValueError("batch offset is outside the deterministic epoch")
        for pos in range(start, len(groups)):
            process.append(groups[pos])
            cursors.append({"epoch": epoch, "batch_offset": pos + 1} if pos + 1 < len(groups)
                           else {"epoch": epoch + 1, "batch_offset": 0})
            if len(process) == args.steps:
                return process, cursors
    return process, cursors


def collate(rows):
    return rows


def train(data, args):
    import torch
    from diffusers import UNet2DConditionModel, DDPMScheduler, __version__ as diffusers_version
    from torch.utils.data import DataLoader
    torch.manual_seed(args.seed)
    torch.set_num_threads(1)
    torch.use_deterministic_algorithms(True)
    tickets, cursors = schedule(data.rows, args)
    loader = DataLoader(data, batch_sampler=tickets, num_workers=args.workers,
                        multiprocessing_context="spawn" if args.workers else None,
                        prefetch_factor=1 if args.workers else None, collate_fn=collate,
                        generator=torch.Generator().manual_seed(args.seed))
    # A random-initialized, trainable UTF-8 encoder. Whole strings participate;
    # this mini model does not claim pretrained multilingual understanding.
    emb = torch.nn.Embedding(256, 8)
    model = UNet2DConditionModel(in_channels=11, out_channels=3, layers_per_block=1,
        block_out_channels=(16, 32), down_block_types=("CrossAttnDownBlock2D", "DownBlock2D"),
        up_block_types=("UpBlock2D", "CrossAttnUpBlock2D"), cross_attention_dim=8,
        attention_head_dim=4, norm_num_groups=4)
    params = list(itertools.chain(model.parameters(), emb.parameters()))
    opt = torch.optim.AdamW(params, lr=0.001)
    sched = DDPMScheduler(num_train_timesteps=32, prediction_type="epsilon")

    def state():
        h = hashlib.sha256()
        for p in params:
            h.update(p.detach().contiguous().numpy().tobytes())
        return h.hexdigest()

    def encode(text):
        raw = text.encode()
        if not raw or len(raw) > 65536:
            raise ValueError("empty/oversize training text")
        # Four ordered bins, even for short tokens; every byte is represented.
        return torch.stack([emb(torch.tensor(list(part or raw))).mean(0)
                            for part in (raw[len(raw)*i//4:len(raw)*(i+1)//4] for i in range(4))])

    logs = []
    before = state()
    for batch, cursor in zip(loader, cursors, strict=True):
        pixels = torch.stack([row[0] for row in batch])
        caption = torch.stack([encode(row[1]) for row in batch])
        spatial = torch.zeros(len(batch), 8, *pixels.shape[-2:])
        for i, (_, _, regions, _) in enumerate(batch):
            for (x1, y1, x2, y2), text, kind in regions:
                value = encode(kind + ": " + text).mean(0)
                mask = torch.zeros_like(spatial[i, 0])
                mask[y1:y2, x1:x2] = 1
                spatial[i] = spatial[i] + mask * value[:, None, None]
        noise = torch.randn_like(pixels)
        ts = torch.randint(0, sched.config.num_train_timesteps, (len(batch),))
        noisy = sched.add_noise(pixels, noise, ts)
        predicted = model(torch.cat((noisy, spatial), dim=1), ts, caption).sample
        loss = torch.nn.functional.mse_loss(predicted, noise)
        opt.zero_grad()
        loss.backward()
        if not torch.isfinite(loss) or not all(p.grad is None or torch.isfinite(p.grad).all() for p in params):
            raise ValueError("non-finite training step")
        opt.step()
        logs.append({"step": len(logs)+1, "loss": loss.item(), "samples": [r[3] for r in batch]})
    after = state()
    if not logs or after == before:
        raise ValueError("no weight update")
    return {"schema":"bdm-cpu-diffusion-step-v1", "model":"random-init-diffusers-conditional-unet",
        "torch":torch.__version__, "diffusers":diffusers_version, "device":"cpu", "seed":args.seed,
        "zh_basis_points":args.zh_bps, "fallback":args.fallback, "requested_max_steps":args.steps,
        "before_sha256":before, "after_sha256":after, "steps":logs, "next_cursor":cursor, "workers":args.workers,
        "resume_semantics":"sample cursor only; model and optimizer start fresh"}


def anima_metadata(root, bundle, labels, args):
    """Pinned sd-scripts FineTuningDataset JSON metadata, no sidecars or GPU."""
    result = {}
    for row in bundle["samples"]:
        if row["bucket"] is None:
            raise ValueError(f"member {row['id']}: no BDM training bucket")
        if row["regions"] and not args.allow_global_only:
            raise ValueError("Anima does not consume BDM region/OCR records; require --allow-global-only")
        text, _, _ = pick(row, labels[row["id"]], args.seed, args.epoch, args.zh_bps, args.fallback)
        # The native loader processes literal captions. Decline inputs for
        # which its text transforms may change member text or select a variant.
        if text != text.strip() or "\r" in text or "\n" in text or "|||" in text:
            raise ValueError(f"member {row['id']}: Anima bridge requires a single trimmed caption")
        # Reverify and decode the exact bytes, rather than trusting an existing
        # path or stale header. The external trainer reopens files separately;
        # treat its input package as immutable for the training run.
        checked_image(root, row)
        result[str(root / row["image"])] = {"caption":text, "image_size":row["image_size"]}
    return result


def main():
    os.environ["HF_HUB_OFFLINE"] = "1"
    p = argparse.ArgumentParser(description=__doc__)
    for key in ("bdm", "package"):
        p.add_argument("--"+key, required=True, type=Path)
    p.add_argument("--manifest-sha256", required=True)
    p.add_argument("--languages", type=Path, help="legacy externally labelled supplement")
    p.add_argument("--source-language", choices=("zh", "en"))
    p.add_argument("--counterpart-package", type=Path)
    p.add_argument("--counterpart-manifest-sha256")
    p.add_argument("--resolution", type=int, choices=(768,1024,1536,2048), default=768)
    p.add_argument("--zh-bps", type=int, required=True)
    p.add_argument("--fallback", choices=("error", "source"), default="error")
    p.add_argument("--seed", type=int, required=True)
    p.add_argument("--batch-size", type=int, default=2)
    p.add_argument("--steps", type=int, default=1)
    p.add_argument("--epoch", type=int, default=0)
    p.add_argument("--epochs", type=int, default=1)
    p.add_argument("--batch-offset", type=int, default=0)
    p.add_argument("--resume-plan-sha256")
    p.add_argument("--workers", type=int, choices=range(0, 3), default=0)
    p.add_argument("--format", choices=("cpu", "anima-sd-scripts"), default="cpu")
    p.add_argument("--allow-global-only", action="store_true")
    args = p.parse_args()
    if not (0 <= args.epoch < 2**31 and 1 <= args.epochs <= 8 and args.batch_offset >= 0
            and 0 <= args.zh_bps <= 10000 and 0 <= args.seed <= 2**63-1 and
            1 <= args.batch_size <= 8 and 1 <= args.steps <= 32):
        p.error("invalid bounded training configuration")
    root = args.package.resolve(strict=True)
    bundle = verified_records(args.bdm, root, args.manifest_sha256, args.resolution)
    pair_args = (args.source_language, args.counterpart_package, args.counterpart_manifest_sha256)
    if args.languages and not any(pair_args):
        with args.languages.open("rb") as source:
            raw = source.read(16 * 1024**2+1)
        if len(raw) > 16 * 1024**2:
            raise ValueError("language supplement exceeds 16 MiB")
        labels = checked_supplement(bundle, json.loads(raw))
        provenance = {"language_file_sha256":digest(raw)}
    elif not args.languages and all(pair_args):
        other_root = args.counterpart_package.resolve(strict=True)
        peer = verified_records(args.bdm, other_root, args.counterpart_manifest_sha256, args.resolution)
        labels = paired_labels(bundle, peer, args.source_language)
        provenance = {"counterpart_manifest_sha256":peer["manifest_sha256"],
                      "counterpart_dataset":peer["dataset"], "source_language":args.source_language}
    else:
        p.error("provide either one legacy supplement or all explicitly paired freeze parameters")
    plan = digest(json_bytes(["bdm-cpu-plan-v2", bundle["manifest_sha256"], bundle["dataset"],
        provenance, args.seed, args.zh_bps, args.resolution, args.batch_size, args.fallback]))
    if (args.batch_offset or args.resume_plan_sha256 is not None) and args.resume_plan_sha256 != plan:
        p.error("resuming an offset requires the same verified sampler plan digest")
    if args.format == "anima-sd-scripts":
        if args.languages or args.batch_offset or args.epochs != 1:
            p.error("Anima export requires paired freezes and materializes one complete epoch")
        output = anima_metadata(root, bundle, labels, args)
        serialized = json_bytes(output) + b"\n"
        receipt = {"schema":"bdm-anima-global-metadata-v1", "epoch":args.epoch,
            "seed":args.seed, "zh_basis_points":args.zh_bps, "samples":len(output),
            "region_contract":"not exported; the input freeze is unchanged",
            "metadata_sha256":digest(serialized), "manifest_sha256":bundle["manifest_sha256"],
            "sampler_plan_sha256":plan, "dataset":bundle["dataset"], **provenance}
        import sys
        print(json_bytes(receipt).decode("utf-8"), file=sys.stderr)
        # UTF-8 bytes without platform-dependent newline conversion so the
        # receipt can be verified against the resulting metadata file.
        sys.stdout.buffer.write(serialized)
        return
    log = train(FrozenSamples(root, bundle, labels, args), args)
    log.update(manifest_sha256=bundle["manifest_sha256"], dataset=bundle["dataset"],
               sampler_plan_sha256=plan, **provenance)
    print(json_bytes(log).decode("utf-8"))


if __name__ == "__main__":
    main()
