"""Read-only artist gallery analysis. Only explicit year lookup contacts Danbooru."""
import hashlib
import io
import json
import os
from pathlib import Path
import re
import sqlite3
import tempfile

if __package__:
    from . import artist_dataset_preflight as preflight, artist_style as style
else:
    import artist_dataset_preflight as preflight
    import artist_style as style


def local_path(path):
    # BDM on Windows persists canonical extended paths for imported originals.
    value = str(path)
    if os.name == "nt" and value.startswith("\\\\?\\"):
        value = value[4:]
        if value.startswith("UNC\\"):
            value = "\\\\" + value[4:]
    return Path(value).resolve(strict=True)


def upload_years(report, artist):
    info = report["artists"][artist]
    return {**info.get("outside_window_years", {}), **info["candidate_years"]}


def candidates(catalog, library, artist, years, lookup):
    if not re.fullmatch(r"[^\s,:]+", artist) or artist.startswith(("-", "~")):
        raise ValueError("请选择单个 Danbooru 画师")
    root = local_path(library)
    db = sqlite3.connect(local_path(catalog).as_uri() + "?mode=ro", uri=True)
    try:
        db.execute("PRAGMA query_only=ON")
        sources = [(mid, json.loads(raw)) for mid, raw in db.execute("""
            SELECT id,metadata FROM media WHERE keep=1
            AND json_extract(metadata,'$.post.tag_string_artist')=?
            AND coalesce(json_extract(metadata,'$.post.provider'),'danbooru')='danbooru'
            AND json_extract(metadata,'$.post.id')>0
            AND json_extract(metadata,'$.post.rating')='g'
            ORDER BY json_extract(metadata,'$.post.id'),id""", (artist,))]
    finally:
        db.close()
    if not sources:
        raise ValueError("该画师没有保留的单画师 Danbooru General 作品")
    if lookup and any(not m["post"].get("created_at") for _, m in sources):
        years = upload_years(preflight.run([artist], max_posts=2000), artist)
    rows, paths, skipped = [], {}, []
    seen = set()
    for mid, media in sources:
        post = media["post"]
        fallback = years.get(str(post["id"]))
        reason, info = preflight.evaluate(post, fallback_upload_year=fallback)
        if reason == "candidate" and post["id"] in seen:
            reason = "duplicate_post"
        if reason != "candidate":
            skipped.append({"media_id": mid, "reason": reason,
                            "danbooru_upload_year": info.get("danbooru_upload_year")})
            continue
        if fallback is not None and fallback != info["danbooru_upload_year"]:
            raise ValueError(f"作品 #{mid} 的上传年份不一致")
        source = local_path(media["path"])
        if not source.is_relative_to(root) or not source.is_file():
            raise ValueError(f"作品 #{mid} 不在当前图库目录内")
        seen.add(post["id"])
        name = f"media_{mid}.jpg"
        paths[name] = source
        rows.append(dict(media_id=mid, post_id=post["id"], image=name, image_sha256=media["sha256"],
                         danbooru_upload_year=info["danbooru_upload_year"],
                         year_source="source.created_at" if post.get("created_at") else "preflight",
                         content_cues=style.content_cues(post),
                         base_tags=["@" + artist.replace("_", " ")]))
    if not rows:
        raise ValueError("无符合要求的作品。旧图库可勾选联网补查上传年份。")
    return rows, paths, skipped


def extract(rows, paths, stage, model, progress):
    vectors = []
    for index, row in enumerate(rows, 1):
        with checked_image(row, paths) as image:
            vectors.append(model.vector(image))
            save_preview(image, stage / row["image"])
        progress(f"提取画风特征  {index} / {len(rows)}")
    return vectors


def checked_image(row, paths):
    from PIL import Image
    content = paths[row["image"]].read_bytes()
    if hashlib.sha256(content).hexdigest() != row["image_sha256"]:
        raise ValueError(f"作品 #{row['media_id']} 已变更，请重新载入图库")
    image = Image.open(io.BytesIO(content))
    if getattr(image, "is_animated", False):
        image.close()
        raise ValueError("暂不支持动图")
    return image


def save_preview(image, target):
    image.thumbnail((560, 560))
    image.convert("RGB").save(target, quality=88)


def branch_data(rows, data, tree):
    """Precompute labels for every slider cut without exposing vectors or source tags."""
    import numpy as np

    if tree is None:
        return []
    totals = style.year_totals(rows)
    members = {i: [i] for i in range(len(data))}
    branches = []
    for a, b, distance, _ in tree:
        left, right = int(a), int(b)
        ids = sorted(members.pop(left) + members.pop(right))
        subset = data[ids]
        scores = subset @ subset.mean(axis=0)
        top = [ids[i] for i in np.argsort(-scores, kind="stable")[:3]]
        members[len(data) + len(branches)] = ids
        counts = style.year_totals(rows[i] for i in ids)
        branches.append([left, right, float(distance), top, style.style_year(counts, totals)])
    return branches


def report_data(artist, rows, skipped, vectors, metadata, threshold, minimum):
    details = {}
    data, tree = style.hierarchy(rows, vectors, details)
    stages = style.cut_tree(rows, data, tree, threshold, minimum, details)
    for group in stages:
        # The gallery does not read reviewed training texts or issue training exports.
        for member in group["members"]:
            del member["training_tags"]
    return dict(schema="bdm-artist-gallery-v1", artist=artist, model=metadata,
                policy=style.policy(details["selection"]["threshold"], minimum),
                adjustments={artist: details},
                artists={artist: stages}, skipped=skipped, branches=branch_data(rows, data, tree))


def write_report(stage, report):
    raw = json.dumps(report, ensure_ascii=False, separators=(",", ":"), allow_nan=False)
    (stage / "styles.json").write_text(raw, encoding="utf-8")
    template = Path(__file__).with_name("artist_timeline.html").read_text(encoding="utf-8")
    (stage / "timeline.html").write_text(template.replace("__BDM_DATA__", raw.replace("<", "\\u003c")),
                                         encoding="utf-8")


def run(args, progress, loader=style.Kaloscope):
    if (args.min_similarity is not None and not 0 <= args.min_similarity <= 1) or args.min_samples < 2:
        raise ValueError("相似度应为 0–1，最小组大小至少为 2")
    output = args.output.resolve()
    if output.exists() or output.is_relative_to(local_path(args.library_root)):
        raise ValueError("请为报告选择图库之外的新目录")
    years = {}
    if args.preflight:
        years = upload_years(style.read_json(args.preflight), args.artist)
    progress("正在核对上传年份" if args.lookup_years else "读取本地图库")
    rows, paths, skipped = candidates(args.catalog, args.library_root, args.artist, years, args.lookup_years)
    progress(f"加载 Kaloscope · {len(rows)} 张")
    model = loader(args.kaloscope, args.model_dir)
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as tmp:
        stage = Path(tmp) / "report"
        examples = stage / "examples"
        examples.mkdir(parents=True)
        vectors = extract(rows, paths, examples, model, progress)
        progress("生成画风时间轴")
        report = report_data(args.artist, rows, skipped, vectors, model.metadata,
                             args.min_similarity, args.min_samples)
        write_report(stage, report)
        if output.exists():
            raise FileExistsError(output)
        stage.rename(output)
    groups = report["artists"][args.artist]
    return {"images": len(rows), "threshold": report["policy"]["min_similarity"],
            "groups": sum(bool(g["style_year"]) for g in groups),
            "review": sum(len(g["members"]) for g in groups if not g["style_year"]),
            "skipped": len(skipped), "output": str(output)}
