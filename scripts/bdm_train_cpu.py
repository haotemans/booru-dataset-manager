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
        row = self.rows[index]
        b = row["bucket"]
        if not b:
            raise ValueError("sample has no admissible bucket at the requested resolution")
        text, language, fallback = pick(row, self.labels[row["id"]], self.args.seed, 0,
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
        return pixels, text, regions, {"id": row["id"], "language": language,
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


def train(data, args):
    import torch
    from diffusers import UNet2DConditionModel, DDPMScheduler, __version__ as diffusers_version
    from torch.utils.data import DataLoader
    torch.manual_seed(args.seed)
    torch.set_num_threads(1)
    torch.use_deterministic_algorithms(True)
    loader = DataLoader(data, batch_sampler=list(batches(data.rows, args.batch_size)),
                        num_workers=0, collate_fn=lambda rows: rows)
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
    for batch in itertools.islice(loader, args.steps):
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
        "before_sha256":before, "after_sha256":after, "steps":logs}


def main():
    os.environ["HF_HUB_OFFLINE"] = "1"
    p = argparse.ArgumentParser(description=__doc__)
    for key in ("bdm", "package", "languages"):
        p.add_argument("--"+key, required=True, type=Path)
    p.add_argument("--manifest-sha256", required=True)
    p.add_argument("--resolution", type=int, choices=(768,1024,1536,2048), default=768)
    p.add_argument("--zh-bps", type=int, required=True)
    p.add_argument("--fallback", choices=("error", "source"), default="error")
    p.add_argument("--seed", type=int, required=True)
    p.add_argument("--batch-size", type=int, default=2)
    p.add_argument("--steps", type=int, default=1)
    args = p.parse_args()
    if not (0 <= args.zh_bps <= 10000 and 0 <= args.seed <= 2**63-1 and
            1 <= args.batch_size <= 8 and 1 <= args.steps <= 32):
        p.error("invalid bounded training configuration")
    root = args.package.resolve(strict=True)
    result = subprocess.run([args.bdm.resolve(strict=True), "trainer-records", "--frozen-export", root,
        "--manifest-sha256", args.manifest_sha256, "--partition","train","--resolution",str(args.resolution)],
        stdout=subprocess.PIPE, check=True)
    bundle = json.loads(result.stdout)
    with args.languages.open("rb") as source:
        raw = source.read(16 * 1024**2+1)
    if len(raw) > 16 * 1024**2:
        raise ValueError("language supplement exceeds 16 MiB")
    labels = checked_supplement(bundle, json.loads(raw))
    log = train(FrozenSamples(root, bundle, labels, args), args)
    log.update(manifest_sha256=bundle["manifest_sha256"], dataset=bundle["dataset"],
               language_file_sha256=digest(raw))
    print(json_bytes(log).decode("utf-8"))


if __name__ == "__main__":
    main()
