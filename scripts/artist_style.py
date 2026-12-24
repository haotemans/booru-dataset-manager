#!/usr/bin/env python3
"""Cluster a local BDM tag export by artist and propose training-era tags."""
import argparse
from collections import Counter, defaultdict
from contextlib import redirect_stdout
import hashlib
import html
import json
import os
from pathlib import Path
import re
import sys
import tempfile

if __package__:
    from .artist_dataset_preflight import evaluate
else:
    from artist_dataset_preflight import evaluate


YEAR_SMOOTHING = 4
CONTENT_STRENGTH = 0.35
RIDGE = 4.0
# Limit general tags to subject matter. Keep colour, lighting and medium in the embedding.
SUBJECTS = frozenset("""
solo 1girl 1boy 2girls 2boys multiple_girls multiple_boys no_humans group
outdoors indoors scenery sky cloud tree forest flower grass mountain field beach ocean water
rain snow river lake underwater city street building ruins window room bed classroom
animal bird cat dog horse butterfly fish wings tail horns weapon sword gun staff armor
dress uniform school_uniform kimono swimsuit hat umbrella glasses book food instrument
portrait upper_body full_body cowboy_shot close-up standing sitting lying walking flying
""".split())


def content_cues(post):
    characters = set((post.get("tag_string_character") or "").split())
    series = set((post.get("tag_string_copyright") or "").split()) - {"original"}
    subjects = SUBJECTS.intersection((post.get("tag_string_general") or "").split())
    return characters | series, subjects


def year_totals(rows):
    return Counter(row["danbooru_upload_year"] for row in rows)


def style_year(counts, totals):
    """Prefer high coverage of a year's work, discounting very small samples."""
    supported = [y for y in counts if counts[y] >= 2]
    if not supported:
        return max(counts)  # All singletons, retain the existing latest-year tie break.
    return max(supported, key=lambda y: (counts[y] / (totals[y] + YEAR_SMOOTHING), counts[y], y))


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def verified_file(root, relative, expected):
    path = root / relative
    if path.resolve(strict=True) != path or not path.is_file() or digest(path) != expected:
        raise ValueError(f"Unverified BDM export file: {relative}")
    return path


def read_export(root, artists, preflight):
    receipt = read_json(root / ".bdm-manifests/annotations-index.json")
    if receipt["schema"] != "bdm-annotation-index-receipt-v1" or receipt.get("pending_sha256"):
        raise ValueError("Expected a completed BDM annotations index")
    index = verified_file(root, "annotations.jsonl", receipt["sha256"])
    groups = defaultdict(list)
    skipped = []
    seen = set()
    with index.open(encoding="utf-8") as stream:
        for line in stream:
            row = json.loads(line)
            if row["schema"] != "bdm-annotations-v1":
                raise ValueError("Unknown BDM annotations format")
            post = row["source"]
            artist = post.get("tag_string_artist", "")
            post_id = post["id"]
            media_id = row["media_id"]
            if post.get("provider") != "danbooru" or type(post_id) is not int or post_id <= 0:
                reason = "not_danbooru"
            elif artist not in artists:
                reason = "unlisted_or_multiple_artists"
            elif row["exported_text_kind"] != "tags":
                reason = "requires_tag_export"
            else:
                year = preflight.get(artist, {}).get("candidate_years", {}).get(str(post_id))
                recovered = not post.get("created_at") and type(year) is int
                reason, candidate = evaluate(post, fallback_upload_year=year)
                if reason == "candidate" and year is not None and year != candidate["danbooru_upload_year"]:
                    raise ValueError(f"Conflicting upload years for post {post_id}")
            if reason != "candidate":
                skipped.append({"media_id": media_id, "reason": reason})
                continue
            name = row["image"]
            if (type(media_id) is not int or media_id <= 0
                    or not re.fullmatch(rf"media_{media_id}\.(?:jpg|jpeg|png|webp)", name)):
                raise ValueError("Use a flat, single-resolution BDM tag export")
            if post_id in seen:
                raise ValueError(f"Duplicate Danbooru post {post_id}")
            seen.add(post_id)
            verified_file(root, name, row["image_sha256"])
            text = verified_file(root, Path(name).with_suffix(".txt"), row["exported_text_sha256"])
            tags = [tag.strip() for tag in text.read_text(encoding="utf-8-sig").split(",") if tag.strip()]
            identity = "@" + artist.replace("_", " ")
            characters = {"@" + name.replace("_", " ") for name in post.get("tag_string_character", "").split()}
            ordinary = []
            for tag in tags:
                if tag.replace("_", " ") in characters:
                    ordinary.append(tag)
                elif tag.replace("_", " ") == identity[1:]:
                    continue
                elif tag.startswith(("@", "artist:")):
                    existing = tag.removeprefix("@artist ").removeprefix("artist:").removeprefix("@")
                    if existing.strip().replace("_", " ") != identity[1:]:
                        raise ValueError(f"Artist conflict in {text.name}")
                elif not re.fullmatch(r"(?:year\d{4}|style\d{4}_\d+)", tag, re.I):
                    ordinary.append(tag)
            groups[artist].append({
                "media_id": media_id, "post_id": post_id, "image": name,
                "image_sha256": row["image_sha256"], "tags_sha256": row["exported_text_sha256"],
                "danbooru_upload_year": candidate["danbooru_upload_year"],
                "year_source": "preflight" if recovered else "source.created_at",
                "content_cues": content_cues(post),
                "base_tags": [identity, *ordinary],
            })
    for rows in groups.values():
        rows.sort(key=lambda row: row["post_id"])
    return groups, skipped, receipt["sha256"]


def reduce_content(rows, data):
    """Shrink the component predicted by repeated content tags within one artist."""
    import numpy as np

    occurrences = defaultdict(list)
    for i, row in enumerate(rows):
        for channel, tags in enumerate(row.get("content_cues", ())):
            for tag in tags:
                occurrences[channel, tag].append(i)
    # Nested series and their characters may have identical membership. Count it once.
    columns = {}
    for (channel, _), ids in sorted(occurrences.items()):
        if 2 <= len(ids) <= len(rows) - 2:
            columns.setdefault(tuple(ids), 1.0 if channel == 0 else 0.5)
    if not columns:
        return data
    design = np.zeros((len(rows), len(columns)))
    for j, (ids, weight) in enumerate(columns.items()):
        design[list(ids), j] = weight
    design -= design.mean(axis=0)
    center = data.mean(axis=0)
    residual = data - center
    # Solve on the smaller axis. Ridge limits the effect of rare or correlated tags.
    if design.shape[1] <= len(rows):
        gram = design.T @ design
        fit = design @ np.linalg.solve(gram + RIDGE * np.eye(len(gram)), design.T @ residual)
    else:
        gram = design @ design.T
        fit = gram @ np.linalg.solve(gram + RIDGE * np.eye(len(gram)), residual)
    # Preserve each image's distance to the artist mean before cosine normalization.
    adjusted = residual - CONTENT_STRENGTH * fit
    length = np.linalg.norm(adjusted, axis=1, keepdims=True)
    adjusted = center + adjusted * (np.linalg.norm(residual, axis=1, keepdims=True) / np.maximum(length, 1e-12))
    norm = np.linalg.norm(adjusted, axis=1, keepdims=True)
    return np.where((norm > 1e-12) & (length > 1e-12), adjusted / np.maximum(norm, 1e-12), data)


def policy(threshold, minimum):
    return dict(algorithm="complete-cosine", min_similarity=threshold, min_samples=minimum,
                style_year="smoothed_year_coverage", year_smoothing=YEAR_SMOOTHING,
                content_adjustment="artist_tag_ridge", strength=CONTENT_STRENGTH, ridge=RIDGE)


def hierarchy(rows, vectors):
    import numpy as np
    from scipy.cluster.hierarchy import linkage
    from scipy.spatial.distance import pdist

    data = np.array(vectors, dtype=np.float64)
    if data.ndim != 2 or len(data) != len(rows) or not len(rows) or not np.isfinite(data).all():
        raise ValueError("Expected one finite feature vector per image")
    norms = np.linalg.norm(data, axis=1, keepdims=True)
    if np.any(norms < 1e-12) or not np.isfinite(norms).all():
        raise ValueError("Invalid feature norm")
    data /= norms
    data = reduce_content(rows, data)
    tree = linkage(pdist(data, "cosine"), method="complete") if len(rows) > 1 else None
    return data, tree


def cluster(rows, vectors, threshold, minimum):
    return cut_tree(rows, *hierarchy(rows, vectors), threshold, minimum)


def cut_tree(rows, data, tree, threshold, minimum):
    """Complete linkage bounds the distance between every pair, including chain endpoints."""
    import numpy as np
    from scipy.cluster.hierarchy import fcluster

    totals = year_totals(rows)
    labels = [1] if tree is None else fcluster(tree, 1 - threshold, criterion="distance")
    members = defaultdict(list)
    for i, label in enumerate(labels):
        members[label].append(i)
    result = []
    for indices in members.values():
        subset = data[indices]
        # Mean cosine to all members ranks actual images by centrality.
        scores = subset @ subset.mean(axis=0)
        ranked = [indices[i] for i in np.argsort(-scores, kind="stable")]
        years = Counter(rows[i]["danbooru_upload_year"] for i in indices)
        year = style_year(years, totals)
        result.append({
            "style_year": year if len(indices) >= minimum else None,
            "year_support": {"in_group": years[year], "in_artist": totals[year]} if len(indices) >= minimum else None,
            "upload_years": dict(sorted(years.items())),
            "representatives": [rows[i]["image"] for i in ranked[:3]],
            "members": [rows[i].copy() for i in indices],
        })
    result.sort(key=lambda g: (g["style_year"] or 9999, g["members"][0]["post_id"]))
    counts = Counter(group["style_year"] for group in result)
    ordinal = Counter()
    for group in result:
        year = group["style_year"]
        tokens = []
        if year:
            tokens.append(f"year{year}")
            if counts[year] > 1:
                ordinal[year] += 1
                tokens.append(f"style{year}_{ordinal[year]}")
        group["style_tags"] = tokens
        group["status"] = "proposed" if year else "insufficient_samples"
        for row in group["members"]:
            row.pop("content_cues", None)
            artist_tag, *tags = row.pop("base_tags")
            row["training_tags"] = ", ".join([artist_tag, *tokens, *tags]) if year else None
    return result


class Kaloscope:
    """Use the local upstream model loader and its configured image transform."""
    def __init__(self, source, model_dir):
        import torch

        source = source.resolve(strict=True)
        if not (source / "model_loading.py").is_file():
            raise ValueError("--kaloscope must point to a trusted Kaloscope checkout")
        sys.path.insert(0, str(source))
        from model_loading import load_model_bundle

        torch.set_num_threads(min(torch.get_num_threads(), 4))
        self.bundle = load_model_bundle(model_dir=model_dir, device="cpu")
        self.metadata = {key: self.bundle[key] for key in ("model_type", "feature_source", "input_size", "device")}
        self.metadata.update(checkpoint_sha256=digest(Path(self.bundle["checkpoint"])),
                             config_sha256=digest(model_dir / "config.json"),
                             loader_sha256=digest(source / "model_loading.py"))

    def vector(self, image):
        import torch
        with torch.inference_mode():
            batch = self.bundle["transform"](image).unsqueeze(0)
            feature = self.bundle["model"](batch, return_features=True)
            return feature[0].float().cpu().numpy()

    def extract(self, root, rows):
        from PIL import Image

        vectors = []
        for row in rows:
            with Image.open(root / row["image"]) as image:
                if getattr(image, "is_animated", False):
                    raise ValueError("Animated input is unsupported")
                vectors.append(self.vector(image))
        return vectors


def publish(root, output, report, training):
    from PIL import Image
    import shutil

    page = ['<!doctype html><html lang="zh"><meta charset="utf-8"><title>画风时间轴</title>',
            '<style>body{margin:3em auto;max-width:960px;padding:0 1em;font:16px/1.6 system-ui;'
            'background:#faf9f5;color:#263d42}article{border-top:1px solid #becbc7;padding:1em 0}'
            'img{height:180px;max-width:100%;object-fit:contain}figure{display:inline-block;margin:0 1em 0 0}'
            'summary{cursor:pointer}h2{color:#157061}</style><h1>画风时间轴</h1>',
            '<p>按上传年覆盖率选标签，对少样本年份做平滑。只有单张支持时请特别核对。'
            '样本不足的组不进入训练。</p>']
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as work:
        stage = Path(work) / "result"
        thumbs = stage / "examples"
        thumbs.mkdir(parents=True)
        if training:
            (stage / "train").mkdir()
        for artist, groups in report["artists"].items():
            page.append(f"<h2>@{html.escape(artist)}</h2>")
            for group in groups:
                label = ", ".join(group["style_tags"]) or "待复核"
                years = " · ".join(f"{y} 年 {n} 张" for y, n in group["upload_years"].items())
                page.append(f'<article><strong>{label}</strong>　{years}<p>')
                support = group["year_support"]
                if support:
                    page.append(f'本组含 {group["style_year"]} 年的 {support["in_group"]} / '
                                f'{support["in_artist"]} 张入选作品。</p><p>')
                for name in group["representatives"]:
                    with Image.open(root / name) as image:
                        image.thumbnail((320, 240))
                        image.convert("RGB").save(thumbs / (name + ".jpg"))
                    page.append(f'<figure><img alt="{name}" src="examples/{name}.jpg">'
                                f'<figcaption>{name}</figcaption></figure>')
                page.append(f'</p><details><summary>全部 {len(group["members"])} 张</summary>')
                for row in group["members"]:
                    name = row["image"]
                    page.append(f'<div>{name} · 上传于 {row["danbooru_upload_year"]}</div>')
                    if training and row["training_tags"]:
                        target = stage / "train" / name
                        shutil.copyfile(root / name, target)
                        if digest(target) != row["image_sha256"]:
                            raise ValueError(f"Image changed during export: {name}")
                        target.with_suffix(".txt").write_text(row["training_tags"], encoding="utf-8")
                page.append("</details></article>")
        page.append("</html>")
        (stage / "timeline.html").write_text("\n".join(page), encoding="utf-8")
        (stage / "styles.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
        if output.exists():
            raise FileExistsError(output)
        stage.rename(output)


def run(args, loader=Kaloscope):
    root = args.export.resolve(strict=True)
    output = args.output.resolve()
    if output.exists() or output.is_relative_to(root):
        raise ValueError("Choose a new output directory outside the BDM export")
    artists = read_json(args.artists)["verified_artist_tags"]
    if (not isinstance(artists, list) or not artists
            or not all(isinstance(tag, str) and re.fullmatch(r"[^\s,]+", tag) for tag in artists)
            or len(set(artists)) != len(artists)):
        raise ValueError("Expected unique verified artist tags")
    preflight = read_json(args.preflight)["artists"] if args.preflight else {}
    groups, skipped, fingerprint = read_export(root, set(artists), preflight)
    if not groups:
        raise ValueError(f"No eligible images. Check allowlist, tag export and dates: "
                         f"{dict(Counter(item['reason'] for item in skipped))}")
    with redirect_stdout(sys.stderr):
        model = loader(args.kaloscope, args.model_dir)
        result = {}
        for artist, rows in sorted(groups.items()):
            vectors = model.extract(root, rows)
            result[artist] = cluster(rows, vectors, args.min_similarity, args.min_samples)
    report = {
        "schema": "bdm-artist-style-v1", "index_sha256": fingerprint, "model": model.metadata,
        "policy": policy(args.min_similarity, args.min_samples),
        "artists": result, "skipped": skipped, "training_export": args.write_training,
    }
    publish(root, output, report, args.write_training)
    accepted = sum(len(g["members"]) for stages in result.values() for g in stages if g["style_year"])
    return {"artists": len(result), "proposed": accepted, "skipped": len(skipped),
            "review": sum(map(len, groups.values())) - accepted, "output": str(output)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    home = Path(os.environ.get("LOCALAPPDATA", Path.home() / ".local/share")) / "BDM/artist-style"
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--export", type=Path, help="Flat BDM tags export directory")
    source.add_argument("--catalog", type=Path, help="Read-only gallery analysis using catalog.sqlite3")
    parser.add_argument("--artists", type=Path, help="Verified artist allowlist JSON for --export")
    parser.add_argument("--library-root", type=Path, help="Current gallery media root")
    parser.add_argument("--artist", help="One exact Danbooru artist tag for --catalog")
    parser.add_argument("--lookup-years", action="store_true", help="Look up missing dates on Danbooru by artist")
    parser.add_argument("--progress", action="store_true", help="Report gallery progress on stderr")
    parser.add_argument("--preflight", type=Path, help="Optional preflight report for older exports")
    parser.add_argument("--kaloscope", type=Path, default=home / "kaloscope", help="Trusted local Kaloscope code")
    parser.add_argument("--model-dir", type=Path, default=home / "model", help="Trusted checkpoint and config.json")
    parser.add_argument("--min-similarity", type=float, required=True, help="Minimum pairwise cosine (0..1)")
    parser.add_argument("--min-samples", type=int, default=3)
    parser.add_argument("--output", type=Path, required=True, help="New report directory")
    parser.add_argument("--write-training", action="store_true", help="Also create train/ image + TXT pairs")
    parser.add_argument("--allow-writes", action="store_true", required=True)
    args = parser.parse_args()
    if not 0 <= args.min_similarity <= 1 or args.min_samples < 2:
        parser.error("Expected similarity in [0,1] and min-samples >= 2")
    if args.catalog and (not args.artist or not args.library_root or args.artists or args.write_training):
        parser.error("--catalog requires --artist and --library-root and only supports analysis")
    if args.export and (not args.artists or args.artist or args.library_root or args.lookup_years):
        parser.error("--export requires --artists and does not accept gallery options")
    if args.lookup_years and args.preflight:
        parser.error("Choose one source of missing years")
    try:
        if args.catalog:
            if __package__:
                from . import artist_style_gallery
            else:
                import artist_style_gallery

            def progress(message):
                if args.progress:
                    print(message, file=sys.stderr, flush=True)

            with redirect_stdout(sys.stderr):
                result = artist_style_gallery.run(args, progress)
        else:
            result = run(args)
        print(json.dumps(result))
    except (OSError, ValueError, KeyError, TypeError, ImportError, RuntimeError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
