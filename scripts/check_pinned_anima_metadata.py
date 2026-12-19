"""Opt-in model-free probe of the pinned sd-scripts actual dataset loader.

Argument 1 is library/finetuning_dataset.py in an installed upstream checkout.
Argument 2 is an existing JSON from the BDM native adapter. Never launches the
trainer, downloads a tokenizer or weights, or writes to the frozen export.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys

REVISION = "88ff6b5391e89822d0463df8769591273d0d28b1"
SOURCE_SHA256 = "3f94eeebf5310e6a037160a76b9d25ac50288fbca0379837ab0506b6f56a702c"


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("source", type=Path)
    p.add_argument("metadata", type=Path)
    p.add_argument("--resolution", type=int, default=1024, choices=(768, 1024, 1536, 2048))
    args = p.parse_args()
    source = args.source.resolve(strict=True)
    checkout = source.parent.parent
    if (source != checkout / "library" / "finetuning_dataset.py"
            or hashlib.sha256(source.read_bytes()).hexdigest() != SOURCE_SHA256):
        p.error("not the pinned upstream loader source")
    pinned = subprocess.check_output(["git", "-C", checkout, "rev-parse", "HEAD"], text=True).strip()
    dirty = subprocess.check_output(["git", "-C", checkout, "status", "--porcelain", "-uno"])
    if pinned != REVISION or dirty:
        p.error("not a clean pinned upstream worktree")
    os.environ["HF_HUB_OFFLINE"] = "1"
    os.environ["TRANSFORMERS_OFFLINE"] = "1"
    sys.path.insert(0, str(checkout))
    from library.config_util import BlueprintGenerator, ConfigSanitizer, generate_dataset_group_by_blueprint
    from library.finetuning_dataset import FineTuningDataset
    from library.utils import load_image, trim_and_resize_if_required

    meta = args.metadata.resolve(strict=True)
    expected = json.loads(meta.read_text(encoding="utf-8"))
    config = {"datasets": [{"resolution": [args.resolution, args.resolution], "batch_size": 1,
              "enable_bucket": True, "bucket_no_upscale": True, "bucket_reso_steps": 32,
              "subsets": [{"metadata_file": str(meta), "num_repeats": 1, "shuffle_caption": False,
                           "enable_wildcard": False, "enable_multiline_caption": False}]}]}
    bp = BlueprintGenerator(ConfigSanitizer(True, True, False, True)).generate(config, argparse.Namespace())
    train, val = generate_dataset_group_by_blueprint(bp.dataset_group)
    dataset, = train.datasets
    if (not isinstance(dataset, FineTuningDataset) or val is not None
            or dataset.num_train_images != len(expected) or set(dataset.image_data) != set(expected)):
        raise ValueError("upstream did not retain the exact BDM split and sample IDs")
    for key, row in expected.items():
        info = dataset.image_data[key]
        subset = dataset.image_to_subset[key]
        if (info.absolute_path != key or list(info.image_size) != row["image_size"]
                or dataset.process_caption(subset, info.caption) != row["caption"]):
            raise ValueError("upstream changed path, dimensions or literal caption")
        image = load_image(info.absolute_path)
        if list(image.shape[:2][::-1]) != row["image_size"]:
            raise ValueError("real decoded shape does not match metadata")
        prepared, _, _ = trim_and_resize_if_required(False, image, info.bucket_reso, info.resized_size)
        if list(prepared.shape[:2][::-1]) != list(info.bucket_reso):
            raise ValueError("upstream bucketing did not produce the reported geometry")
    print(json.dumps({"schema":"bdm-anima-loader-probe-v1", "upstream":pinned,
        "samples":len(expected), "batches":len(dataset), "decoded_and_bucketed":True,
        "tokenizer_or_model_ran":False}, sort_keys=True))


if __name__ == "__main__":
    main()
