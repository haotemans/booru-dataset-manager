"""Execute only the pinned sd-scripts JSON/path and caption loader statements.

No model or trainer import. Supply the official file from the documented commit.
The executable slices below are the real pinned AST nodes, not reimplemented
parsing. The fixture intentionally fails immediately if loader falls back to a
glob, requires an unsupported path, or drops a literal empty caption.
"""
import argparse
import ast
import hashlib
import json
import logging
import os
from pathlib import Path
import tempfile
from types import SimpleNamespace
from typing import Optional

BLOB_SHA = "41f725f043890b89005bdda05d69d7a1b4895cc6"


def load_scoped_metadata(source, json_path, image_dir):
    raw = source.read_bytes()
    actual = hashlib.sha1(b"blob " + str(len(raw)).encode() + b"\0" + raw, usedforsecurity=False).hexdigest()
    if actual != BLOB_SHA:
        raise ValueError("Not the pinned upstream finetuning_dataset.py blob")
    upstream = ast.parse(raw)
    caption_function = next(n for n in upstream.body if isinstance(n, ast.FunctionDef) and n.name == "build_finetuning_caption")
    loader = next(n for n in upstream.body if isinstance(n, ast.ClassDef) and n.name == "FineTuningDataset")
    constructor = next(n for n in loader.body if isinstance(n, ast.FunctionDef) and n.name == "__init__")
    subset_loop = next(n for n in constructor.body if isinstance(n, ast.For) and isinstance(n.target, ast.Name) and n.target.id == "subset")
    # Exact AST statement positions in blob BLOB_SHA: JSON read, image key
    # resolution, and value reaching the caption rule in FineTuningDataset.
    read = next(n for n in subset_loop.body if n.lineno == 140)
    paths = next(n for n in subset_loop.body if n.lineno == 175)
    rows = next(n for n in subset_loop.body if n.lineno == 211)

    def no_fallback(*_args, **_kwargs):
        raise AssertionError("Unexpected filename fallback or wildcard")

    subset = SimpleNamespace(metadata_file=str(json_path), image_dir=str(image_dir),
        enable_multiline_caption=False, enable_wildcard=False)
    context = dict(FineTuningSubset=type(subset), Optional=Optional, subset=subset, os=os,
        logger=logging.getLogger("sd-scripts-loader"), json=json, image_dirs=set(),
        glob_images=no_fallback, split_caption_candidates=no_fallback)
    body = [caption_function, read, paths]
    exec(compile(ast.Module(body=body, type_ignores=[]), str(source), "exec"), context)
    found = {}
    # For each configured sample use the loader's exact assignments and builder
    # expression; model cache policy and ImageInfo creation aren't executed.
    assignments = [n for n in rows.body if n.lineno in {212, 213, 214, 215, 216, 232}]
    for image_key in context["metadata"]:
        context["image_key"] = image_key
        exec(compile(ast.Module(body=assignments, type_ignores=[]), str(source), "exec"), context)
        found[image_key] = {
            "caption": context["caption"],
            "image_size": context["image_size"],
            "path": context["abs_path"],
        }
    return found


def main():
    p = argparse.ArgumentParser()
    p.add_argument("source", type=Path)
    p.add_argument("--metadata", type=Path)
    p.add_argument("--image-dir", type=Path)
    args = p.parse_args()
    if (args.metadata is None) != (args.image_dir is None):
        p.error("Provide both --metadata and --image-dir, or use the built-in loader-only check")
    if args.metadata:
        expected = json.loads(args.metadata.read_text(encoding="utf-8"))
        result = load_scoped_metadata(args.source, args.metadata, args.image_dir)
        assert set(expected) == set(result)
        for key, row in result.items():
            assert row["caption"] == expected[key]["caption"] and row["image_size"] == expected[key]["image_size"]
            assert Path(row["path"]).resolve(strict=True) == (args.image_dir / key).resolve(strict=True)
        print(f"{len(result)} actual conversion records parse exactly with pinned upstream JSON/path/caption logic")
    with tempfile.TemporaryDirectory() as path:
        root = Path(path)
        image = root / "part-000001" / "images" / "media_83.png"
        image.parent.mkdir(parents=True)
        image.write_bytes(b"Path-resolution sentinel; no image decode or training performed")
        metadata = root / "captions.json"
        for text in ["", "原样 UTF-8 — English\n第二行。"]:
            key = image.relative_to(root).as_posix()
            metadata.write_text(json.dumps({key: {"caption": text, "image_size": [80, 60]}}, ensure_ascii=False), encoding="utf-8")
            result = load_scoped_metadata(args.source, metadata, root)
            assert result[key]["caption"] == text and Path(result[key]["path"]) == image
    print("Pinned upstream accepts one exact UTF-8 or empty caption; no model, wildcard or fallback used.")


if __name__ == "__main__":
    main()
