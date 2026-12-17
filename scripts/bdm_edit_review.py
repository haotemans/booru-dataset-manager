"""Local bounded edit-pair review inbox. No network, model invocation or automatic approval."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys


def require(condition, message):
    if not condition:
        raise ValueError(message)


def call(args, request, *flags):
    command = [args.bdm, "edit_pair", "--catalog", args.catalog, "--project-root", args.project_root,
               "--library-root", args.library_root, "--input", "-", *flags]
    result = subprocess.run(command, input=json.dumps(request).encode(), capture_output=True, timeout=900)
    require(result.returncode in (0, 2), "BDM could not finish the request")
    reply = json.loads(result.stdout)
    require(isinstance(reply, dict), "expected an object from BDM")
    return result.returncode, reply


def queue_dir(args):
    root = args.queue.resolve(strict=True)
    library = args.library_root.resolve(strict=True)
    require(root.is_dir() and not args.queue.is_symlink()
            and not root.is_relative_to(library) and not library.is_relative_to(root),
            "use a separate existing queue directory outside the library")
    return root


def digest(path):
    require(not path.is_symlink() and path.is_file(), "missing or linked inspection image")
    value = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            value.update(block)
    return value.hexdigest()


def prepare(args):
    root = queue_dir(args)
    require(not any(root.iterdir()), "each page needs a new empty private queue directory")
    data = dict(action="discover", source=args.source, limit=args.limit, after=args.after)
    status, page = call(args, data)
    if status:
        return status, page
    tasks = []
    skipped = list(page["skipped"])
    for group in page["groups"]:
        for proposal in group["proposals"]:
            pair = proposal["inspect"]["pair"]
            if args.reverse:
                pair["media_ids"].reverse()
                pair["expected_sha256"].reverse()
            preview = root / f"pair-{len(tasks) + 1:02d}.png"
            code, proof = call(args, dict(action="inspect", pair=pair), "--output", preview)
            if code:
                skipped.append(dict(media_ids=pair["media_ids"], code=proof.get("code")))
                continue
            require(digest(preview) == proof["preview_sha256"], "stored preview differs from BDM")
            tasks.append(dict(preview=preview.name, pair=pair, decision="pending", review=None,
                              expected_plan_sha256=proof["plan_sha256"],
                              expected_preview_sha256=proof["preview_sha256"],
                              geometry=proof["plan"]["geometry"], difference=proof["plan"]["difference"]))
    document = dict(schema="bdm-edit-inbox-v1", source=args.source, next_after=page["next_after"],
                    skipped=skipped, tasks=tasks)
    with (root / "review.json").open("x", encoding="utf-8") as stream:
        json.dump(document, stream, indent=2)
    return 0, dict(prepared=len(tasks), skipped=len(skipped), scanned=page["scanned"],
                   next_after=page["next_after"], files_exported=0)


def unique(pairs):
    result = dict(pairs)
    require(len(result) == len(pairs), "duplicate review field")
    return result


def publish(args):
    root = queue_dir(args)
    path = root / "review.json"
    require(path.is_file() and not path.is_symlink(), "expected an unlinked review.json")
    with path.open("rb") as stream:
        body = stream.read((1 << 20) + 1)
    require(len(body) <= 1 << 20, "review.json exceeds one MiB")
    document = json.loads(body, object_pairs_hook=unique)
    require(document["schema"] == "bdm-edit-inbox-v1" and isinstance(document["tasks"], list)
            and len(document["tasks"]) <= 8, "invalid inbox or too many tasks")
    items = []
    for index, task in enumerate(document["tasks"], 1):
        if task["decision"] == "skip":
            continue
        require(task["decision"] == "approved" and isinstance(task["review"], dict),
                "inspect each pair and provide an independent review or explicitly skip it")
        preview = root / f"pair-{index:02d}.png"
        require(task["preview"] == preview.name and digest(preview) == task["expected_preview_sha256"],
                "changed review preview; prepare the page again")
        items.append({k: task[k] for k in ("pair", "expected_preview_sha256", "expected_plan_sha256", "review")})
    if not items:
        return 0, dict(published=0, files_exported=0)
    return call(args, dict(action="export_batch", store=str(args.store), items=items), "--allow-writes")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    prep = sub.add_parser("prepare")
    prep.add_argument("--source", choices=("indexed", "neighbors"), default="indexed")
    prep.add_argument("--after", nargs=2, type=int)
    prep.add_argument("--limit", type=int, choices=range(1, 9), default=4)
    prep.add_argument("--reverse", action="store_true", help="new inspection in the opposite direction")
    pub = sub.add_parser("publish", allow_abbrev=False)
    pub.add_argument("--store", type=Path, required=True)
    pub.add_argument("--allow-writes", action="store_true", required=True)
    for command in (prep, pub):
        for name in ("bdm", "catalog", "library-root", "project-root", "queue"):
            command.add_argument("--" + name, type=Path, required=True)
    args = parser.parse_args()
    try:
        require(all(value.is_absolute() for value in vars(args).values() if isinstance(value, Path)),
                "all paths must be absolute; only run a trusted BDM executable")
        status, reply = prepare(args) if args.command == "prepare" else publish(args)
        print(json.dumps(reply))
        return status
    except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError):
        print("Check inputs, BDM availability, approval, and the integrity of each preview. "
              "For interrupted publication retry the same reviewed batch.", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
