"""Offline human-gold vs BDM visual results. No inference, uploads or catalog access."""
import argparse
from collections import Counter
import hashlib
import json
import math
from pathlib import Path
import re
import sys


TARGETS = {
    "premium_illustration": 100, "low_completion": 50, "comic": 50,
    "high_quality_comic": 30, "expression_sheet": 30, "edge_watermark": 50,
    "complex_watermark": 30, "multi_character_variant": 50, "expression_variation": 40,
    "outfit_variation": 40, "oversize_or_extreme": 30,
}
V3_GROUPS = {
    "premium_illustration": 250, "ordinary_illustration": 100, "low_completion": 80,
    "comic": 80, "watermark_or_text": 100, "multi_character_variant": 100,
    "expression_sheet": 50, "variation": 120, "character_sheet": 50,
    "oversize_or_extreme": 70,
}
KINDS = ("synthetic", "authorized_test_images")
DECISIONS = ("keep", "reject", "defer")
DIMENSIONS = {"decision", "watermark", "eligible_for", "instances"}
GOLD = {"schema", "sample_kind", "image", "image_sha256", "groups", "accepted_crop_sha256"} | DIMENSIONS
OPTIONAL_GOLD = {"improved_crop_sha256"}
MAX_IMAGES = 4096
MAX_LINE = 4 << 20
MAX_INPUT = 64 << 20


def require(ok, message):
    if not ok:
        raise ValueError(message)


def is_sha(value):
    return isinstance(value, str) and re.fullmatch("[0-9a-f]{64}", value)


def image_digest(root, name):
    require(isinstance(name, str) and name and name[0] != "."
            and not any(c in name for c in ("/", "\\", ":"))
            and Path(name).suffix.lower() in (".jpg", ".jpeg", ".png", ".webp"),
            "expected a simple non-hidden image filename")
    path = root / name
    require(not path.is_symlink() and path.is_file() and path.resolve().parent == root,
            "missing or linked image")
    require(0 < path.stat().st_size <= 2 << 30, "image size out of bounds")
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        header = stream.read(12)
        require(header.startswith((b"\x89PNG\r\n\x1a\n", b"\xff\xd8\xff"))
                or (header[:4] == b"RIFF" and header[8:] == b"WEBP"), "invalid image signature")
        digest.update(header)
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def inventory(root):
    samples = {}
    for path in root.iterdir():
        if path.suffix.lower() not in (".jpg", ".jpeg", ".png", ".webp"):
            continue
        require(len(samples) < MAX_IMAGES, "too many images")
        digest = image_digest(root, path.name)
        require(digest not in samples, "duplicate image bytes; use multiple groups for one image")
        samples[digest] = path.name
    require(samples, "no eligible files in sample directory")
    return samples


def prepare(root, kind, destination, *, selection=None):
    samples = inventory(root) if selection is None else selection
    with destination.open("x", encoding="utf-8") as out:
        for digest, name in sorted(samples.items()):
            row = dict(schema="bdm-human-gold-v1", sample_kind=kind, image=name,
                       image_sha256=digest, groups=[], decision=None, watermark=None,
                       eligible_for=None, instances=None, accepted_crop_sha256=None)
            print(json.dumps(row, ensure_ascii=False), file=out)
    return dict(prepared=len(samples), sample_kind=kind, suggested_groups=TARGETS)


def unique_object(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), "duplicate JSON key")
    return obj


def rows(path, fingerprints, budget):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for number, line in enumerate(iter(lambda: stream.readline(MAX_LINE + 1), b""), 1):
            budget[0] -= len(line)
            require(number <= MAX_IMAGES and len(line) <= MAX_LINE and budget[0] >= 0,
                    "JSONL exceeds the evaluation limits")
            digest.update(line)
            row = json.loads(line.decode("utf-8"), object_pairs_hook=unique_object)
            require(isinstance(row, dict), "expected a JSON object on each line")
            yield row
    fingerprints.append(digest.hexdigest())


def valid_terms(value):
    return (isinstance(value, list) and len(value) <= 64
            and all(isinstance(x, str) and x.strip() and len(x) <= 256 for x in value)
            and len(set(value)) == len(value))


def valid_box(box):
    return (isinstance(box, list) and len(box) == 4
            and all(type(x) is int and 0 <= x <= 1000 for x in box)
            and box[0] < box[2] and box[1] < box[3])


def watermark_presence(marks):
    if marks is None:
        return None
    require(isinstance(marks, list) and len(marks) <= 32, "invalid watermark list")
    boxes = set()
    for mark in marks:
        require(isinstance(mark, dict)
                and mark.get("kind") in ("watermark", "signature", "logo", "account", "qr_code", "source_label")
                and mark.get("impact") in ("retained", "edge_crop", "subject_overlap", "large_occlusion", "uncertain")
                and valid_box(mark.get("bbox")) and tuple(mark["bbox"]) not in boxes,
                "invalid watermark occurrence")
        boxes.add(tuple(mark["bbox"]))
    return bool(marks)


def validate_labels(row):
    require(row.get("decision") in (*DECISIONS, None), "invalid decision")
    require(row.get("watermark") is None or type(row["watermark"]) is bool, "invalid watermark")
    if row.get("eligible_for") is not None:
        require(valid_terms(row["eligible_for"]), "invalid eligibility list")
    if row.get("confidence") is not None:
        value = row["confidence"]
        require(type(value) in (float, int) and 0 <= value <= 1 and row.get("decision") is not None,
                "confidence must accompany a decision and be in 0..1")
    if row.get("instances") is None:
        return
    items = row["instances"]
    require(isinstance(items, list) and len(items) <= 64, "invalid instances")
    boxes = set()
    for instance in items:
        require(isinstance(instance, dict)
                and set(instance) <= {"instance_id", "bbox_1000_xyxy", "character_tag",
                                      "variant_tag", "tags", "caption"}, "invalid instance keys")
        box = instance.get("bbox_1000_xyxy")
        require(valid_box(box) and tuple(box) not in boxes,
                "missing, duplicate or invalid normalized box")
        boxes.add(tuple(box))
        for key in ("character_tag", "variant_tag"):
            if instance.get(key) is not None:
                require(valid_terms([instance[key]]), "invalid character or variant")
        require(not instance.get("variant_tag") or instance.get("character_tag"),
                "variant missing base identity")
        require(valid_terms(instance.get("tags", [])), "invalid instance attributes")


def observation(row):
    # Typed work_finish contains its final assessment; the annotation *receipt*
    # alone is not the observed instances. Import those from view or export.
    if "assessment" in row:
        require(row.get("assessment_saved") is True and row.get("status") == "ok",
                "incomplete work_finish")
        row = row["assessment"]
    require(isinstance(row, dict), "invalid assessment")
    digest = row.get("image_sha256", row.get("sha256"))
    require(is_sha(digest) and row.get("sha256", digest) == digest,
            "missing, ambiguous or invalid observation image SHA")
    if row.get("schema") == "bdm-annotations-v1" or "annotation_details" in row:
        if row.get("schema") == "bdm-annotations-v1":
            require(row.get("annotation_matches_source_current") is True
                    and digest == row.get("source_current_sha256") == row.get("coordinate_sha256"),
                    "stale or transformed export")
        else:
            require(row.get("view") == "current" and row.get("tile_bbox_1000_xyxy") is None,
                    "only a full current view carries complete instance annotations")
        details = row.get("annotation_details")
        require(isinstance(details, dict) and details.get("image_sha256") == digest,
                "stale annotation details")
        training = details.get("training")
        require(isinstance(training, dict) and "instances" in training,
                "expected training instances, not an annotation receipt")
        fields = {"instances": training["instances"]}
    elif "stage" in row:
        require(row["stage"] == "final" and row.get("decision") in DECISIONS,
                "only final assessment results are eligible")
        fields = {"decision": row.get("assessed_decision", row["decision"])}
        require(fields["decision"] in DECISIONS, "invalid assessment binding")
        # A feedback queue's top-level decision is human corrected. Never
        # score that correction as a model prediction against the same gold.
        feedback = row.get("human_override")
        if feedback is not None:
            require(feedback["image_sha256"] == digest and feedback["media_id"] == row["id"]
                    and feedback["human_decision"] == row["decision"]
                    and feedback["original_decision"] in DECISIONS
                    and row.get("assessed_decision", feedback["original_decision"]) == feedback["original_decision"],
                    "invalid feedback binding")
            fields["decision"] = feedback["original_decision"]
        if row.get("curation") is not None:
            if row["curation"].get("confidence") is not None:
                fields["confidence"] = row["curation"]["confidence"]
            fields["watermark"] = watermark_presence(row["curation"].get("watermarks"))
        if row.get("curation_route") is not None:
            fields["eligible_for"] = row["curation_route"]["eligible_for"]
    else:
        require(set(row) <= DIMENSIONS | {"image_sha256", "crop_sha256", "confidence"}, "unknown result field")
        fields = {k: v for k, v in row.items() if k != "image_sha256"}
    require(fields, "no observed dimensions")
    validate_labels(fields)
    require(fields.get("crop_sha256") is None or is_sha(fields["crop_sha256"]),
            "invalid selected native preview SHA")
    return digest, fields


def validate_gold_labels(row):
    require(valid_terms(row["groups"]) and set(row["groups"]) <= (TARGETS.keys() | V3_GROUPS.keys()),
            "unknown or duplicate sample group")
    validate_labels(row)
    approved = row["accepted_crop_sha256"]
    require(approved is None or (valid_terms(approved) and all(map(is_sha, approved))),
            "invalid accepted native preview hashes")
    improved = row.get("improved_crop_sha256")
    if improved is not None:
        require(approved is not None and valid_terms(improved)
                and set(improved) <= set(approved) and row["image_sha256"] not in improved,
                "improved crops must be accepted native crops, not the original")


def load_gold(root, gold_file, fingerprints, budget):
    gold = {}
    for row in rows(gold_file, fingerprints, budget):
        require(set(row) - OPTIONAL_GOLD == GOLD and row["schema"] == "bdm-human-gold-v1"
                and row["sample_kind"] in KINDS, "bad gold row")
        digest = image_digest(root, row["image"])
        require(digest == row["image_sha256"] and digest not in gold, "changed or duplicate sample")
        validate_gold_labels(row)
        gold[digest] = row
    require(gold and len({item["sample_kind"] for item in gold.values()}) == 1,
            "empty gold set or mixed sample kinds")
    return gold


def label(root, gold_file, output):
    gold = load_gold(root, gold_file, [], [MAX_INPUT])
    print("Enter a JSON object with changed labels; Enter skips, q saves and stops.", file=sys.stderr)
    print("Groups:", ", ".join(sorted(TARGETS.keys() | V3_GROUPS.keys())), file=sys.stderr)
    updated = 0
    for row in gold.values():
        print(json.dumps(row, ensure_ascii=False), file=sys.stderr, flush=True)
        data = sys.stdin.buffer.readline(MAX_LINE + 1)
        require(len(data) <= MAX_LINE, "label input too large")
        if not data or data.strip() == b"q":
            break
        if not data.strip():
            continue
        fields = json.loads(data.decode("utf-8"), object_pairs_hook=unique_object)
        require(isinstance(fields, dict) and set(fields) <= DIMENSIONS | OPTIONAL_GOLD | {"accepted_crop_sha256", "groups"},
                "change labels only, not sample identity")
        row.update(fields)
        validate_gold_labels(row)
        updated += 1
    with output.open("x", encoding="utf-8") as out:
        for row in gold.values():
            print(json.dumps(row, ensure_ascii=False), file=out)
    return dict(updated=updated, samples=len(gold))


def load_inputs(root, gold_file, results):
    observed, fingerprints, budget = {}, [], [MAX_INPUT]
    gold = load_gold(root, gold_file, fingerprints, budget)
    for path in results:
        for raw in rows(path, fingerprints, budget):
            items = raw["images"] if "curation_queue" in raw else [raw]
            require(isinstance(items, list) and len(items) <= 24, "invalid queue page")
            for item in items:
                if isinstance(item, dict) and "sample_kind" in item:
                    require(item.pop("sample_kind") == next(iter(gold.values()))["sample_kind"],
                            "observation and gold sample kinds differ")
                digest, fields = observation(item)
                require(digest in gold, "result outside gold set")
                prior = observed.setdefault(digest, {})
                require(not prior.keys() & fields.keys(), "duplicate observation dimension")
                prior.update(fields)
    return gold, observed, fingerprints


def overlap(a, b):
    def area(box):
        return (box[2] - box[0]) * (box[3] - box[1])
    width = max(0, min(a[2], b[2]) - max(a[0], b[0]))
    height = max(0, min(a[3], b[3]) - max(a[1], b[1]))
    intersection = width * height
    return intersection / (area(a) + area(b) - intersection)


def score_instances(gold, observed, counts):
    # Geometry only: a swapped identity/costume must not change which boxes match.
    box = "bbox_1000_xyxy"
    labels = sorted(gold, key=lambda x: x[box])
    predictions = sorted(observed or [], key=lambda x: x[box])
    # Maximum-cardinality matching. Prefer a free high-IoU box before
    # reassigning an existing match along an augmenting path. A single greedy
    # pass can miss a second valid pairing when two people overlap.
    choices = []
    for label in labels:
        scores = [(overlap(label[box], prediction[box]), j) for j, prediction in enumerate(predictions)]
        choices.append([j for value, j in sorted(scores, key=lambda x: -x[0]) if value >= 0.5])
    owners = {}

    def assign(i, visited):
        for j in choices[i]:
            if j not in owners:
                owners[j] = i
                return True
        for j in choices[i]:
            if j not in visited:
                visited.add(j)
                if assign(owners[j], visited):
                    owners[j] = i
                    return True
        return False

    for i in range(len(labels)):
        assign(i, set())
    paired = {i: predictions[j] for j, i in owners.items()}
    counts["count_hits"] += int(observed is not None and len(labels) == len(predictions))
    counts["people"] += len(labels)
    counts["predicted_people"] += len(predictions)
    counts["localized"] += len(paired)
    errors = []
    if observed is None or len(labels) != len(paired) or len(labels) != len(predictions):
        errors.append("localization")
    for i, expected in enumerate(labels):
        actual = paired.get(i, {})
        identity_ok = not expected.get("character_tag") or actual.get("character_tag") == expected["character_tag"]
        if expected.get("character_tag"):
            counts["identities"] += 1
            counts["identified"] += int(identity_ok)
            if not identity_ok:
                errors.append("identity")
        if "tags" in expected or "variant_tag" in expected:
            counts["bindings"] += 1
            variant_ok = ("variant_tag" not in expected or
                          ("variant_tag" in actual and actual["variant_tag"] == expected["variant_tag"]))
            if "variant_tag" in expected:
                counts["variants"] += 1
                counts["variant_hits"] += int(bool(actual) and identity_ok and variant_ok)
            tags_ok = "tags" not in expected or set(expected["tags"]) == set(actual.get("tags", []))
            if "tags" in expected:
                wanted, got = set(expected["tags"]), set(actual.get("tags", []))
                counts["expected_attributes"] += len(wanted)
                counts["missing_attributes"] += len(wanted - got)
                # A wrong tag is not necessarily a swap. Count only unmatched
                # extras belonging to another independently labeled instance.
                if actual and len(labels) > 1 and all("tags" in person for person in labels):
                    others = {tag for j, person in enumerate(labels) if j != i for tag in person["tags"]}
                    counts["transfer_candidates"] += 1
                    counts["suspected_transfers"] += int(bool((got - wanted) & others))
            if actual and identity_ok and variant_ok and tags_ok:
                counts["bound"] += 1
            else:
                errors.append("binding")
    return errors


def rate(num, den):
    return dict(numerator=num, denominator=den, rate=num / den if den else None)


def wilson95(num, den):
    """Descriptive score interval, not an independence claim for related images."""
    if not den:
        return None
    z = 1.959963984540054
    p = num / den
    shift = z*z / den
    center = (p + shift / 2) / (1 + shift)
    radius = z * math.sqrt((p * (1-p) + shift / 4) / den) / (1 + shift)
    return [0.0 if not num else center - radius, 1.0 if num == den else center + radius]


def calibration(samples):
    # Compare the final pipeline recommendation, *not* any human override,
    # to independent gold. Confidence is self-reported, not probabilistic.
    bins = [[] for _ in range(10)]
    for g, o in samples:
        confidence = o.get("confidence")
        if confidence is not None and g["decision"] and o.get("decision"):
            bins[min(9, int(confidence * 10))].append((confidence, g["decision"] == o["decision"]))
    table = []
    for index, bucket in enumerate(bins):
        if not bucket:
            continue
        total = len(bucket)
        hits = sum(hit for _, hit in bucket)
        table.append(dict(bin_lower=index / 10, mean_confidence=sum(v for v, _ in bucket) / total,
                          agreement=rate(hits, total), interval95=wilson95(hits, total)))
    return dict(scored=sum(map(len, bins)), bins=table, automatic_policy_change=False)


def metrics(samples):
    c, confusion = Counter(), Counter()
    errors = {}
    for g, o in samples:
        problems = []
        for key in DIMENSIONS:
            if g[key] is not None:
                c[key + "_gold"] += 1
                c[key + "_unknown"] += int(o.get(key) is None)
        truth, result = g["decision"], o.get("decision")
        confusion[(truth or "unknown") + ":" + (result or "unknown")] += 1
        c["deferred"] += int(result == "defer")
        c["unknown"] += int(result is None)
        if truth:
            c[truth] += 1
            c[truth + "_observed"] += int(result is not None)
            c["predicted_keep"] += int(result == "keep")
            if truth != result:
                problems.append("decision")
        if g["watermark"] is not None:
            present = o.get("watermark")
            c["mark_correct"] += int(present is g["watermark"])
            c["mark"] += int(g["watermark"])
            c["predicted_mark"] += int(present is True)
            c["mark_hit"] += int(g["watermark"] and present is True)
            if g["watermark"] != present:
                problems.append("watermark")
        if g["eligible_for"] is not None:
            general = {"foundation", "aesthetic", "text_to_image"}
            expected = set(g["eligible_for"]) - general
            actual = set(o.get("eligible_for") or []) - general
            c["special"] += len(expected)
            c["predicted_special"] += len(actual)
            c["special_hit"] += len(expected & actual)
            if o.get("eligible_for") is None or expected != actual:
                problems.append("special_use")
        if g["accepted_crop_sha256"] is not None:
            c["crop_gold"] += 1
            if o.get("crop_sha256") is None:
                c["crop_unknown"] += 1
            if o.get("crop_sha256") in g["accepted_crop_sha256"]:
                c["accepted"] += 1
            else:
                problems.append("crop")
        if g.get("improved_crop_sha256") is not None and o.get("crop_sha256") is not None:
            c["compared_crops"] += 1
            c["improved"] += int(o["crop_sha256"] in g["improved_crop_sha256"])
        if g["instances"] is not None:
            problems += score_instances(g["instances"], o.get("instances"), c)
        if problems:
            errors[g["image_sha256"]] = sorted(set(problems))
    report = dict(
        samples=len(samples),
        labeled_images=sum(any(g[key] is not None for key in DIMENSIONS | {"accepted_crop_sha256"})
                           for g, _ in samples),
        confusion=dict(confusion),
        coverage={key: dict(labeled=c[key + "_gold"], missing_result=c[key + "_unknown"])
                  for key in sorted(DIMENSIONS | {"crop"})},
        rates=dict(
            premium_precision=rate(confusion["keep:keep"], c["predicted_keep"]),
            premium_recall=rate(confusion["keep:keep"], c["keep"]),
            false_keep=rate(confusion["reject:keep"], c["reject_observed"]),
            false_reject_recommendation=rate(confusion["keep:reject"], c["keep_observed"]),
            deferred=rate(c["deferred"], len(samples)), unknown_decision=rate(c["unknown"], len(samples)),
            watermark_accuracy=rate(c["mark_correct"], c["watermark_gold"] - c["watermark_unknown"]),
            watermark_precision=rate(c["mark_hit"], c["predicted_mark"]),
            watermark_recall=rate(c["mark_hit"], c["mark"]),
            special_use_precision=rate(c["special_hit"], c["predicted_special"]),
            special_use_recall=rate(c["special_hit"], c["special"]),
            crop_acceptance=rate(c["accepted"], c["crop_gold"] - c["crop_unknown"]),
            crop_improvement=rate(c["improved"], c["compared_crops"]),
            person_count_accuracy=rate(c["count_hits"], c["instances_gold"]),
            variant_accuracy=rate(c["variant_hits"], c["variants"]),
            instance_attribute_omission=rate(c["missing_attributes"], c["expected_attributes"]),
            suspected_attribute_transfer=rate(c["suspected_transfers"], c["transfer_candidates"]),
            person_precision=rate(c["localized"], c["predicted_people"]),
            person_recall=rate(c["localized"], c["people"]),
            identity_accuracy=rate(c["identified"], c["identities"]),
            attribute_binding_accuracy=rate(c["bound"], c["bindings"])),
        review_by_image_sha256=errors)
    # Keep the V2 rate objects byte-schema compatible for downstream users.
    report["wilson95"] = {k: wilson95(v["numerator"], v["denominator"])
                          for k, v in report["rates"].items()}
    report["confidence_diagnostic"] = calibration(samples)
    return report


def score(root, gold_file, results):
    gold, observed, fingerprints = load_inputs(root, gold_file, results)
    pairs = [(g, observed.get(sha, {})) for sha, g in gold.items()]
    report = metrics(pairs)
    report.update(schema="bdm-visual-evaluation-v1", sample_kind=pairs[0][0]["sample_kind"],
                  gold_sha256=fingerprints[0], observation_files_sha256=fingerprints[1:],
                  host_execution_verified=False, human_provenance_verified=False,
                  observed_images=len(observed), groups={}, v3_groups={},
                  interval_method="Wilson 95%, per measured unit; related units may not be independent")
    for group, target in (V3_GROUPS | TARGETS).items():
        subset = [pair for pair in pairs if group in pair[0]["groups"]]
        entry = dict(samples=len(subset), target=target, missing=max(0, target - len(subset)))
        if subset:
            summary = metrics(subset)
            entry.update(labeled_images=summary["labeled_images"], rates=summary["rates"],
                         coverage=summary["coverage"], wilson95=summary["wilson95"],
                         confidence_diagnostic=summary["confidence_diagnostic"])
        if group in TARGETS:
            report["groups"][group] = entry
        if group in V3_GROUPS:
            quota = V3_GROUPS[group]
            report["v3_groups"][group] = dict(entry, target=quota, missing=max(0, quota-len(subset)))
    return report


def edit_evaluation(args):
    """Use a separate human review of published, directed edits, not the exporter's review."""
    root = args.packages.resolve(strict=True)
    samples, pairs, hashes, budget = {}, set(), [], [MAX_INPUT]
    for path in root.iterdir():
        if not re.fullmatch(r"edit-[0-9a-f]{64}", path.name):
            continue
        require(len(samples) < MAX_IMAGES and not path.is_symlink() and path.resolve().parent == root,
                "too many or linked packages")
        manifest = path / "edit_pairs.jsonl"
        require(manifest.is_file() and not manifest.is_symlink(), "invalid manifest")
        row, = rows(manifest, hashes, budget)
        require(row["schema"] == "bdm-edit-pair-v1" and row["source"] == "source.png"
                and row["target"] == "target.png", "unexpected package format")
        item = dict(schema="bdm-blind-edit-v1", sample_kind=args.kind, package=path.name,
                    manifest_sha256=hashes[-1])
        for side in ("source", "target"):
            digest = image_digest(path.resolve(), row[side])
            require(digest == row[side+"_sha256"], "edit image changed")
            item[side+"_sha256"] = digest
        pair = item["source_sha256"], item["target_sha256"]
        require(pair not in pairs and pair[0] != pair[1], "duplicate directed edit or identical images")
        pairs.add(pair)
        for field in ("instruction_short", "instruction_long"):
            require(isinstance(row[field], str) and row[field].strip(), "empty instruction")
            item[field] = row[field]
        samples[path.name] = item
    require(samples, "no published edit packages")
    if args.action == "edit-blind":
        with args.gold.open("x", encoding="utf-8") as out:
            for key in sorted(samples):
                print(json.dumps(dict(samples[key], instruction_correct=None), ensure_ascii=False), file=out)
        return dict(prepared=len(samples), sample_kind=args.kind)
    total, correct, reviewed = len(samples), 0, 0
    for row in rows(args.gold, hashes, [MAX_INPUT]):
        label_value = row.pop("instruction_correct")
        require(row == samples.pop(row["package"], None), "duplicate, foreign or changed package")
        require(label_value is None or type(label_value) is bool, "expected true, false or null")
        if label_value is not None:
            reviewed += 1
            correct += int(label_value)
    require(not samples, "missing package; leave unreviewed judgments null")
    return dict(schema="bdm-edit-evaluation-v1", sample_kind=args.kind, directed_pairs=total,
                unreviewed=total-reviewed, instruction_accuracy=rate(correct, reviewed),
                wilson95=wilson95(correct, reviewed), gold_sha256=hashes[-1],
                human_provenance_verified=False, host_execution_verified=False)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    new, evaluate = commands.add_parser("prepare"), commands.add_parser("score")
    mark = commands.add_parser("label")
    mark.add_argument("--save-as", type=Path, required=True)
    for command in [new, evaluate, mark]:
        command.add_argument("--images", type=Path, required=True, help="dedicated flat sample directory")
        command.add_argument("--gold", type=Path, required=True, help="human labels JSONL")
    new.add_argument("--kind", choices=KINDS, required=True)
    evaluate.add_argument("--observations", type=Path, nargs="+", required=True)
    for action in ("edit-blind", "edit-score"):
        command = commands.add_parser(action)
        command.add_argument("--packages", type=Path, required=True, help="root of published edit-*/ packages")
        command.add_argument("--gold", type=Path, required=True, help="independent edit judgments JSONL")
        command.add_argument("--kind", choices=KINDS, required=True)
    args = parser.parse_args()
    try:
        if args.action.startswith("edit-"):
            report = edit_evaluation(args)
        else:
            report = image_evaluation(args)
    except (KeyError, ValueError, OSError, AttributeError, TypeError, RecursionError) as error:
        message = str(error) if type(error) is ValueError else type(error).__name__
        print(json.dumps({"error": message}), file=sys.stderr)
        return 2
    print(json.dumps(report, sort_keys=True))
    return 0


def image_evaluation(args):
    root = args.images.resolve(strict=True)
    if args.action == "prepare":
        return prepare(root, args.kind, args.gold)
    if args.action == "label":
        return label(root, args.gold, args.save_as)
    return score(root, args.gold, args.observations)


if __name__ == "__main__":
    sys.exit(main())
