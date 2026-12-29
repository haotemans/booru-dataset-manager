"""Offline worker. Only read the managed library. Persist features per final digest."""
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import sqlite3
import sys
import types


def rows(source, key):
    prefix, tag = key.split(":", 1)
    records = source.execute("""
        SELECT DISTINCT m.id, m.keep, m.metadata, coalesce(r.decision,'')
          FROM collections c JOIN collection_media cm ON c.id=cm.collection_id
          JOIN media m ON m.id=cm.media_id
          LEFT JOIN agent_reviews r ON r.media_id=m.id
            AND r.image_sha256=json_extract(m.metadata,'$.sha256')
         WHERE c.category=1 AND c.tag=? AND (c.provider='pixiv')=?
         ORDER BY m.id""", (tag, prefix == "pixiv"))
    result = []
    for ident, keep, raw, verdict in records:
        if verdict in ("reject", "recycled"):
            continue
        if not keep or verdict == "defer":
            return []
        item = json.loads(raw)
        post = item["post"]
        created = str(post.get("created_at") or "")[:4]
        year = int(created) if created.isdigit() and 1800 <= int(created) <= 2200 else None
        result.append((ident, item["sha256"], item["path"], year, post))
    return result


def signature(items, version):
    payload = [(i, digest, year) for i, digest, _, year, _ in items]
    return hashlib.sha256(json.dumps([version, payload]).encode()).hexdigest()


def open_index(path):
    db = sqlite3.connect(path, timeout=15)
    db.executescript("""
        CREATE TABLE IF NOT EXISTS features (
            version TEXT, digest TEXT, value BLOB NOT NULL, PRIMARY KEY(version,digest));
        CREATE TABLE IF NOT EXISTS timelines (artist TEXT PRIMARY KEY, report TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS corrections (
            artist TEXT, digest TEXT, year INTEGER, PRIMARY KEY(artist,digest));""")
    return db


def vectors(db, items, root, style, version, load):
    import numpy as np
    from PIL import Image
    model = None
    output = []
    extracted = 0
    for _, digest, filename, _, _ in items:
        row = db.execute("SELECT value FROM features WHERE version=? AND digest=?",
                         (version, digest)).fetchone()
        if row:
            with np.load(io.BytesIO(row[0]), allow_pickle=False) as a:
                output.append(style.StyleFeatures(a["g"], a["p"] if a["p"].size else None, a["s"]))
            continue
        if model is None:
            model = load()
        path = Path(filename).resolve(strict=True)
        if not path.is_relative_to(root) or style.digest(path) != digest:
            raise ValueError("Image no longer matches the final library version")
        with Image.open(path) as image:
            image.load()
            vec = model.vector(image.convert("RGB"))
        if style.digest(path) != digest:
            raise ValueError("Image changed during analysis")
        output.append(vec)
        buf = io.BytesIO()
        np.savez_compressed(buf, g=vec.global_vector, p=[] if vec.patches is None else vec.patches,
                            s=vec.surface)
        with db:
            db.execute("INSERT OR IGNORE INTO features VALUES(?,?,?)", (version, digest, buf.getvalue()))
        extracted += 1
    return output, extracted


def groups(style, items, features, threshold=None, minimum=3):
    entries = [{"image": str(i), "post_id": i, "media_id": i,
                "content_cues": style.content_cues(p), "danbooru_upload_year": y,
                "base_tags": ["artist"]} for i, _, _, y, p in items]
    # Unknowns participate in linkage but never cast a vote, even in a neighbouring cut.
    data, tree = style.hierarchy(entries, features)
    cutoff = style.select_threshold(tree, minimum, threshold)["threshold"]
    central = style.partition(tree, cutoff)
    from collections import Counter
    def counts(group):
        return Counter(items[i][3] for i in group if items[i][3])
    totals = counts(range(len(items)))
    windows = []
    for delta in style.VOTE_OFFSETS:
        scale = round(cutoff + delta, 10)
        if 0 <= scale <= 1:
            partition = central if not delta else style.partition(tree, scale)
            eligible = [g for g in partition if len(g) >= minimum and counts(g)]
            windows.append((style.group_index(eligible, minimum),
                            {g: style.style_year(counts(g), totals) for g in eligible}))
    result = []
    for group in central:
        hist = counts(group)
        year = None
        if len(group) >= minimum and hist and sum(hist.values()) >= 2:
            estimate, confidence = style.vote_year(group, hist, totals, windows)
            if confidence["agreement"] >= 0.5 and hist[estimate] >= 2:
                year = estimate
        ids = sorted(group)
        subset = data[ids]
        scores = subset @ subset.mean(axis=0)
        ranked = sorted(range(len(ids)), key=lambda k: -scores[k])
        result.append(dict(year=year, members=[[items[i][0],items[i][1]] for i in ids],
                           representatives=[items[ids[k]][0] for k in ranked[:3]], manual=False))
    return result


def analyze(source, database, key, root, version, style, loader, threshold=None, minimum=3):
    items = rows(source, key)
    if not items:
        return {"state": "incomplete"}
    stamp = signature(items, [version,threshold,minimum])
    saved = database.execute("SELECT report FROM timelines WHERE artist=?", (key,)).fetchone()
    if saved and json.loads(saved[0])["signature"] == stamp:
        return {"state": "cached", "extracted": 0}
    values, extracted = vectors(database, items, root, style, version, loader)
    parts = groups(style, items, values, threshold, minimum)
    if signature(rows(source, key), [version,threshold,minimum]) != stamp:
        return {"state": "changed"}
    with database:
        database.execute("BEGIN IMMEDIATE")
        manual = dict(database.execute("SELECT digest,year FROM corrections WHERE artist=?", (key,)))
        for group in parts:
            years = {manual[h] for _, h in group["members"] if h in manual}
            if years:
                group.update(year=years.pop() if len(years)==1 else None, manual=True)
        parts.sort(key=lambda g: (-(g["year"] or 0), -len(g["members"])))
        data = json.dumps({"signature": stamp, "groups": parts}, separators=(",", ":"))
        database.execute("INSERT OR REPLACE INTO timelines VALUES(?,?)", (key,data))
    return {"state":"complete", "extracted":extracted, "groups":len(parts)}


def main():
    request = json.load(sys.stdin)
    # Load exactly the shipped implementation, independent of the current directory.
    preflight = types.ModuleType("artist_dataset_preflight")
    sys.modules[preflight.__name__] = preflight
    exec(compile(request["preflight"], "artist_dataset_preflight.py", "exec"), preflight.__dict__)
    style = types.ModuleType("artist_style")
    sys.modules[style.__name__] = style
    exec(compile(request["style"], "artist_style.py", "exec"), style.__dict__)
    home = Path(os.environ.get("LOCALAPPDATA", Path.home()/".local/share"))/"BDM/artist-style"
    checkpoint = home/"model/model.safetensors"
    version = ":".join(["1",str(checkpoint.stat().st_size),str(checkpoint.stat().st_mtime_ns),
                        style.digest(home/"model/config.json"),style.digest(home/"kaloscope/model_loading.py")])
    db = Path(request["catalog"]).resolve(strict=True)
    root = Path(request["root"]).resolve(strict=True)
    with contextlib.closing(sqlite3.connect(db.as_uri()+"?mode=ro", uri=True)) as source:
        with contextlib.closing(open_index(db.with_suffix(".artist-index"))) as database:
            with contextlib.redirect_stdout(sys.stderr):
                reply = analyze(source,database,request["artist"],root,version,style,
                                lambda: style.Kaloscope(home/"kaloscope",home/"model"),
                                request.get("threshold"),request["minimum"])
    print(json.dumps(reply))


if __name__ == "__main__":
    main()
