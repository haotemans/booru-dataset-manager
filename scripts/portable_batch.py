"""Move one BDM curation batch offline without overwriting another library."""
from __future__ import annotations

import argparse
from contextlib import closing, contextmanager, redirect_stdout
from datetime import datetime, timezone
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil
import sqlite3
import sys
from tempfile import TemporaryDirectory
from uuid import uuid4

from modelscope_backup import (
    BACKUP_ID, DATABASE, VERSION, BackupError, ModelScope, backup_roots, catalog_version,
    configured_dataset, configured_site, file_info, object_key, valid_dataset, validated_entries,
    pinned_extension, recycle_objects, schema_objects, suspend_recycle_guards_on_copy,
    windows_extended_path, windows_token,
    windows_path_spelling, REFRESH_SCHEDULE_TABLE, refresh_schedule_objects,
)


MANIFEST = "batch.json"
FORMAT = "bdm-portable-batch-v1"

# Copy only records required to open the selected job. Do not carry daemon
# state, credentials, executable configuration or unrelated library records.
MEDIA_TABLES = {
    "media_sources": "media_id", "collection_media": "media_id",
    "analysis_jobs": "media_id", "text_artifacts": "media_id",
    "visual_features": "media_id", "visual_buckets": "media_id",
    "media_quality": "media_id", "agent_reviews": "media_id",
    "annotation_locks": "media_id",
}
OTHER_TABLES = {
    "schema_migrations", "collections", "media", "ingest_jobs",
    "ingest_outcomes", "import_journal", "tag_rules", "duplicate_candidates",
    "workflow_jobs", "api_rate_state", "deletion_journal", "audit_log",
    "agent_jobs", "agent_work", "agent_receipts", "agent_claims", "agent_handoffs",
    "agent_daemon", "agent_downloads", "agent_pipelines", "agent_pipeline_items",
    "annotation_versions",
    "agent_upload_intent", "agent_screen_cache",
}
SAFE_TABLES = OTHER_TABLES | MEDIA_TABLES.keys()

# V3 local checkpoints and host receipts are accepted only with the exact
# shipped table definitions. A portable job must not carry another machine's
# recovery cursor or dispatch history.
V3_LOCAL_TABLES = {
    "agent_standby": """CREATE TABLE agent_standby(
        job_id INTEGER PRIMARY KEY REFERENCES agent_jobs(id), revision INTEGER NOT NULL, policy TEXT,
        phase TEXT NOT NULL, cause TEXT NOT NULL, due INTEGER NOT NULL, message TEXT NOT NULL,
        updated INTEGER NOT NULL)""",
    "agent_provider_receipts": """CREATE TABLE agent_provider_receipts(
        request_id TEXT PRIMARY KEY REFERENCES agent_vision_attempts(request_id), profile TEXT NOT NULL,
        binding TEXT NOT NULL, sha TEXT NOT NULL, revision TEXT NOT NULL, locks TEXT NOT NULL,
        status TEXT NOT NULL, due INTEGER NOT NULL, checks INTEGER NOT NULL DEFAULT 0,
        updated INTEGER NOT NULL, operation TEXT NOT NULL, policy_revision INTEGER NOT NULL)""",
    "annotation_rollbacks": """CREATE TABLE annotation_rollbacks(
        id INTEGER PRIMARY KEY AUTOINCREMENT, request TEXT UNIQUE NOT NULL,
        target TEXT NOT NULL, report TEXT, at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)""",
    "desktop_edit_guard": """CREATE TABLE desktop_edit_guard(
        media_id INTEGER PRIMARY KEY REFERENCES media(id) ON DELETE CASCADE,
        owner TEXT NOT NULL, expires INTEGER NOT NULL)""",
    "desktop_artifact_cursor": """CREATE TABLE desktop_artifact_cursor (
        id INTEGER PRIMARY KEY CHECK(id=1), event_id INTEGER NOT NULL CHECK(event_id>=0))""",
    "desktop_repair_cursor": """CREATE TABLE desktop_repair_cursor (
        id INTEGER PRIMARY KEY CHECK(id=1), audit_id INTEGER NOT NULL CHECK(audit_id>=0))""",
    "agent_handoff_wait": """CREATE TABLE agent_handoff_wait(
        job_id INTEGER PRIMARY KEY REFERENCES agent_jobs(id), human INTEGER NOT NULL CHECK(human IN (0,1)),
        finish_inflight INTEGER NOT NULL DEFAULT 0 CHECK(finish_inflight IN (0,1)))""",
    "agent_vision_limits": """CREATE TABLE agent_vision_limits(
        job_id INTEGER PRIMARY KEY REFERENCES agent_jobs(id), revision INTEGER NOT NULL,
        calls INTEGER CHECK(calls>=0), microusd INTEGER CHECK(microusd>=0))""",
    "agent_vision_reservations": """CREATE TABLE agent_vision_reservations(
        request_id TEXT PRIMARY KEY REFERENCES agent_vision_attempts(request_id),
        microusd INTEGER NOT NULL CHECK(microusd>=0))""",
    "agent_vision_attempts": """CREATE TABLE agent_vision_attempts(
        request_id TEXT PRIMARY KEY NOT NULL, job_id INTEGER NOT NULL REFERENCES agent_jobs(id),
        work_id INTEGER NOT NULL, generation INTEGER NOT NULL, stage TEXT NOT NULL,
        requested_model TEXT NOT NULL, task TEXT NOT NULL, prompt_version TEXT NOT NULL,
        preview_bytes INTEGER NOT NULL, preparation_ms INTEGER NOT NULL, ready_wait_ms INTEGER NOT NULL,
        started_at INTEGER NOT NULL, state TEXT NOT NULL, outcome TEXT,
        UNIQUE(job_id,work_id,stage,generation))""",
}

# Overwrite recovery leaves an empty table. Accept only the Rust schema,
# never prune this journal: catalog_version blocks a pending entry first.
PINNED_TABLES = {
    **V3_LOCAL_TABLES,
    "overwrite_journal": """CREATE TABLE overwrite_journal(
        media_id INTEGER PRIMARY KEY REFERENCES media(id),
        previous TEXT NOT NULL, image BLOB, thumbnail BLOB NOT NULL)""",
}


def normalized_ddl(sql):
    return "".join(sql.lower().split())


# Pin precisely the extension DDL shipped by catalog/changes_v1.sql. In
# particular, a trigger must never become trusted by matching a name alone.
EVENT_SIGNATURE = "1871b968eec7522ab3711fa1d6e0125d3d7ba1f6e6d7ba541d9a36effd9b4c27"
EVENT_TABLE = "bdm_catalog_evt_v1"


# Only the three v8 guards, matched by their complete SQLite DDL. These
# may be suspended solely inside the existing transaction on a private copy.
MASTER_SIGNATURE = "b41cc95a60b5649e1f9af5f4834f5a6b6aed0f4973bf9ae8ac0a75f795cdbcce"

def master_guards(db, rows):
    objects = pinned_extension(rows, "training_master_", MASTER_SIGNATURE, "training-master")
    if db.execute("PRAGMA user_version").fetchone() == (8,) and not objects:
        raise BackupError("Missing v8 training-master protections.")
    return objects


def tables(db):
    rows = schema_objects(db)
    feed = pinned_extension(rows, "bdm_catalog_evt_", EVENT_SIGNATURE, "change-feed")
    recycle = recycle_objects(db, rows)
    schedules = refresh_schedule_objects(db)
    pinned = feed + recycle + schedules + master_guards(db, rows)
    rows = [row for row in rows if row not in pinned]
    if any(kind not in ("table", "index") or table not in SAFE_TABLES
           or (kind == "table" and not sql.lstrip().upper().startswith("CREATE TABLE "))
           for kind, _, table, sql in rows
           if table not in PINNED_TABLES):
        raise BackupError("Unknown BDM catalog structure. Use the matching app version.")
    for kind, name, table, sql in rows:
        if (kind == "index" and table == "agent_provider_receipts" and name == "agent_receipt_due"
                and normalized_ddl(sql) == normalized_ddl(
                    "CREATE INDEX agent_receipt_due ON agent_provider_receipts(status,due)")):
            continue
        if table in PINNED_TABLES and not (
            kind == "table" and name == table
            and normalized_ddl(sql) == normalized_ddl(PINNED_TABLES[table])
        ):
            raise BackupError("Unknown V3 local checkpoint structure.")
    return {name for kind, name, _, _ in rows + pinned if kind == "table"}


@contextmanager
def rewrite_copy(db, job):
    """Temporarily suspend exact pinned recycle triggers on a private staged DB.

    Scoping a transferred job deletes unselected rows and rebasing changes paths.
    Neither action is allowed to publish a copy with suspended protections.
    """
    with db:
        db.execute("BEGIN IMMEDIATE")
        present, state = select_batch(db, job)
        guards = master_guards(db, schema_objects(db))
        with suspend_recycle_guards_on_copy(db):
            for _, name, _, _ in guards:
                db.execute(f'DROP TRIGGER "{name}"')
            yield present, state
            for _, _, _, ddl in guards:
                db.execute(ddl)
        tables(db)


def connect(path, *, readonly=False):
    db = (sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)
          if readonly else sqlite3.connect(path))
    db.execute("PRAGMA trusted_schema=OFF")
    db.execute("PRAGMA secure_delete=ON")
    return db


def transfer_limits(db, present, job):
    """Drop host receipts on the copy without replenishing either allowance."""
    if "agent_vision_limits" not in present:
        return
    db.execute("DELETE FROM agent_vision_limits WHERE job_id<>?", (job,))
    caps = db.execute("SELECT calls,microusd FROM agent_vision_limits WHERE job_id=?", (job,)).fetchone()
    if caps is None:
        return
    if not {"agent_vision_reservations", "agent_vision_attempts"} <= present:
        raise BackupError("Incomplete visual budget records.")
    calls, amount = caps
    for cost, bound in db.execute(
        "SELECT json_extract(a.outcome,'$.usage.cost_microusd'),r.microusd "
        "FROM agent_vision_attempts a LEFT JOIN agent_vision_reservations r USING(request_id) "
        "WHERE a.job_id=? AND a.state<>'not_executed'", (job,),
    ):
        if calls is not None:
            calls = max(0, calls - 1)
        if amount is not None:
            used = cost if cost is not None else bound
            if type(used) is not int or used < 0 or (bound is not None and used > bound):
                raise BackupError("Reconcile the visual cost before transferring this batch.")
            amount = max(0, amount - used)
    db.execute("UPDATE agent_vision_limits SET calls=?,microusd=? WHERE job_id=?", (calls, amount, job))


def select_batch(db, job):
    present = tables(db)
    if not {"agent_jobs", "agent_work", "media"} <= present:
        raise BackupError("No Agent curation tasks are available.")
    row = db.execute("SELECT state,plan FROM agent_jobs WHERE id=?", (job,)).fetchone()
    if row is None or json.loads(row[1]).get("mode") != "curate":
        raise BackupError("Choose an existing Agent curation job.")
    if db.execute(
        "SELECT 1 FROM agent_work WHERE job_id=? AND (busy<>0 OR stage IN ('recovery_required','local_running'))",
        (job,),
    ).fetchone():
        raise BackupError("Finish or reconcile the in-flight step before exporting.")
    if "agent_vision_attempts" in present and db.execute(
        "SELECT 1 FROM agent_vision_attempts WHERE job_id=? "
        "AND state IN ('prepared','sent','unconfirmed','host_timeout','charged_lost','settled') LIMIT 1",
        (job,),
    ).fetchone():
        raise BackupError("Reconcile unresolved visual dispatches before transferring this batch.")
    if "agent_handoff_wait" in present and db.execute(
        "SELECT 1 FROM agent_handoff_wait WHERE job_id=?", (job,),
    ).fetchone():
        raise BackupError("Finish or cancel the pending handoff before transferring this batch.")
    transfer_limits(db, present, job)
    db.execute("CREATE TEMP TABLE keep_media (id INTEGER PRIMARY KEY)")
    db.execute("CREATE TEMP TABLE keep_runs (id INTEGER PRIMARY KEY)")
    db.execute("INSERT INTO keep_media SELECT DISTINCT media_id FROM agent_work WHERE job_id=?", (job,))
    if not db.execute("SELECT 1 FROM keep_media").fetchone():
        raise BackupError("The selected batch has no images.")
    if "agent_pipelines" in present:
        db.execute("INSERT INTO keep_runs SELECT download_id FROM agent_pipelines WHERE job_id=?", (job,))
        if "agent_upload_intent" in present and db.execute(
            "SELECT 1 FROM agent_upload_intent WHERE run IN keep_runs"
        ).fetchone():
            raise BackupError("Reconcile the pending Google upload before exporting.")
        if "agent_pipeline_items" in present:
            db.execute("INSERT OR IGNORE INTO keep_media SELECT media FROM agent_pipeline_items WHERE run IN keep_runs")
    if db.execute("SELECT 1 FROM keep_media WHERE id NOT IN (SELECT id FROM media)").fetchone():
        raise BackupError("The batch references a missing image. Repair the source catalog first.")
    return present, row[0]


def prune_snapshot(db, job, present, state):
    def keep(table, condition, args=()):
        if table in present:
            db.execute(f"DELETE FROM {table} WHERE NOT ({condition})", args)

    for table in (REFRESH_SCHEDULE_TABLE, "annotation_versions", "agent_claims", "agent_daemon", "agent_screen_cache",
                  "agent_upload_intent", "api_rate_state", "agent_receipts", *V3_LOCAL_TABLES):
        if table != "agent_vision_limits":
            keep(table, "0")
    for table, column in MEDIA_TABLES.items():
        keep(table, f"{column} IN keep_media")
    keep("duplicate_candidates", "first_id IN keep_media AND second_id IN keep_media")
    keep("audit_log", """CASE WHEN json_valid(metadata) THEN
        coalesce(json_extract(metadata,'$.job_id')=?,0)
        OR coalesce(json_extract(metadata,'$.download_id') IN keep_runs,0)
        OR coalesce((action IN ('agent_annotation','agent_assessment','agent_review_cancel',
            'agent_image_edit','agent_crop','agent_restore','agent_overwrite_media','agent_duplicate_decision')
            AND coalesce(json_extract(metadata,'$.media_id'),json_extract(metadata,'$.id')) IN keep_media),0)
        ELSE 0 END""", (job,))
    keep("agent_handoffs", "job_id=?", (job,))
    keep("agent_pipeline_items", "run IN keep_runs")
    keep("agent_pipelines", "download_id IN keep_runs")
    keep("agent_downloads", "id IN keep_runs")
    keep("ingest_outcomes", "job_id IN keep_runs")
    keep("ingest_jobs", "id IN keep_runs")
    keep("agent_work", "job_id=?", (job,))
    keep("agent_jobs", "id=?", (job,))
    keep("workflow_jobs", "id=?", (job,))
    keep("media", "id IN keep_media")
    keep("collections", """id IN (SELECT collection_id FROM collection_media
        UNION SELECT collection_id FROM ingest_jobs)""")
    db.execute("""UPDATE agent_work SET lease=NULL, owner=NULL, expires=0,
                  generation=generation+1, viewed=NULL, preview=NULL""")
    if state in {"running", "queued"}:
        db.execute("UPDATE agent_jobs SET state='paused'")
        db.execute("UPDATE workflow_jobs SET metadata=json_set(metadata,'$.state','paused')")
        state = "paused"
    return state


def media_paths(item):
    image = Path(windows_path_spelling(item["path"]))
    yield item, "path", image, item["sha256"], False
    yield item, "thumbnail", Path(windows_path_spelling(item["thumbnail"])), None, False
    edit = item.get("edit") or {}
    if edit.get("mask"):
        yield edit, "mask", Path(windows_path_spelling(edit["mask"])), None, False
    archive = edit.get("source_archive")
    if archive:
        yield archive, "path", Path(windows_path_spelling(archive["path"])), archive["sha256"], False
    elif not item.get("training_master"):
        ext = item["post"]["file_ext"]
        if ext in {"png", "jpg", "jpeg", "webp"}:
            source_sha = item.get("source_sha256")
            yield None, None, image.with_name(f"downloaded-original.{ext}"), source_sha, not source_sha or source_sha == item["sha256"]
    for suffix in (".raw_tags.txt", ".tags.txt", ".txt"):
        yield None, None, image.with_suffix(suffix), None, True


def portable_path(path, roots):
    if not path.is_absolute() or ".." in path.parts:
        raise BackupError("Media metadata contains an invalid path.")
    for index, root in enumerate(roots):
        if path.is_relative_to(root) and path.resolve() == root.resolve() / path.relative_to(root):
            return f"{'library' if index == 0 else f'library-{index}'}/{path.relative_to(root).as_posix()}"
    raise BackupError("A requested media file is outside its configured library roots.")


def snapshot_files(db, roots, stage):
    files = {}
    for media_id, raw in db.execute("SELECT id,metadata FROM media").fetchall():
        item = json.loads(raw)
        paths = list(media_paths(item))
        if paths[0][2].parent.joinpath(".repair-journal.json").exists():
            raise BackupError("Recover the pending edit before exporting.")
        for obj, key, path, expected, optional in paths:
            rel = portable_path(path, roots)
            if optional and not path.exists():
                continue
            if not path.is_file():
                raise BackupError("A required image or edit file is missing.")
            info = file_info(path)
            if expected and info["sha256"] != expected:
                raise BackupError("An image no longer matches the catalog checksum.")
            if rel not in files:
                files[rel] = (path, info)
            if obj is not None:
                obj[key] = rel
        db.execute("UPDATE media SET metadata=? WHERE id=?", (json.dumps(item, ensure_ascii=False), media_id))
    # VACUUM still needs room to rebuild the catalog after copying media.
    require_space(stage.parent, sum(info["size"] for _, info in files.values())
                  + 2 * (stage / DATABASE).stat().st_size)
    for rel, (path, info) in files.items():
        out = stage / rel
        out.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, out)
        if file_info(out) != info:
            raise BackupError("A media file changed while it was being exported.")
    return files


def publish(stage, destination):
    # Claim the destination name before publishing, so even an empty pre-existing
    # user directory is never replaced. Consumers only accept a complete marker.
    destination.mkdir()
    try:
        for child in sorted(stage.iterdir(), key=lambda p: 2 if p.name == MANIFEST else int(p.name == DATABASE)):
            os.replace(child, destination / child.name)
    except BaseException:
        shutil.rmtree(destination)
        raise


def export_batch(data, job_id, destination, libraries=()):
    source = data.resolve()
    destination = destination.parent.resolve() / destination.name
    db_path = source / DATABASE
    if not db_path.is_file() or destination.exists() or destination.is_symlink():
        raise BackupError("Choose an existing BDM catalog and a new export directory.")
    roots = [Path(windows_path_spelling(str(root))) for root in backup_roots(source, libraries)]
    destination.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(prefix=".bdm-batch-", dir=destination.parent) as tmp:
        stage = Path(tmp)
        catalog = stage / DATABASE
        with closing(connect(db_path, readonly=True)) as live:
            version = live.execute("PRAGMA data_version").fetchone()
            pages = live.execute("PRAGMA page_count").fetchone()[0]
            page_size = live.execute("PRAGMA page_size").fetchone()[0]
            require_space(destination.parent, 3 * pages * page_size)
            with closing(connect(catalog)) as db:
                live.backup(db)
                db.execute("PRAGMA journal_mode=DELETE")
                schema = catalog_version(db)
                with rewrite_copy(db, job_id) as (present, state):
                    state = prune_snapshot(db, job_id, present, state)
                    files = snapshot_files(db, roots, stage)
                    if EVENT_TABLE in present:
                        # Erase both old identifiers and events created by pruning.
                        # The staged copy is a new catalog, never a continuation.
                        db.execute("DELETE FROM bdm_catalog_evt_v1")
                        db.execute("DELETE FROM sqlite_sequence WHERE name=?", (EVENT_TABLE,))
                    catalog_version(db)
                db.execute("VACUUM")
            if (any(file_info(path) != info for path, info in files.values())
                    or live.execute("PRAGMA data_version").fetchone() != version):
                raise BackupError("The source catalog or files changed. Close BDM and retry.")
        now = datetime.now(timezone.utc)
        identifier = now.strftime("%Y%m%dT%H%M%SZ-") + uuid4().hex[:12]
        manifest = {
            "kind": FORMAT, "format": VERSION, "id": identifier, "schema": schema,
            "job_id": job_id, "state": state, "roots": [f"root-{i}" for i in range(len(roots))],
            "files": {key: info for key, (_, info) in files.items()} | {DATABASE: file_info(catalog)},
        }
        validated_entries(manifest, identifier)
        (stage / MANIFEST).write_text(json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        publish(stage, destination)
    return manifest


def imported_paths(entries):
    # Keep v1 bundle keys intact, but use one on-disk root in the received copy.
    used = {name.split("/")[1].casefold() for name in entries if name.startswith("library/")}
    base = "bdm-transferred-roots"
    folder = base
    suffix = 0
    while folder.casefold() in used:
        suffix += 1
        folder = f"{base}-{suffix}"
    mapped = {}
    for name in entries:
        prefix, sep, rest = name.partition("/")
        mapped[name] = (f"library/{folder}/{prefix}/{rest}"
                        if sep and prefix.startswith("library-") else name)
    return mapped


def require_space(directory, required):
    free = shutil.disk_usage(directory).free
    if free < required:
        raise BackupError(f"批次暂存空间不足：{directory} 至少需要 {required:,} 字节，可用 {free:,} 字节。")


def checked_source(bundle, name):
    source = bundle / name
    if not source.is_file() or source.resolve() != source:
        raise BackupError("The batch has a missing file or unsafe link.")
    return source


def verify_file(path, name, info):
    if not path.is_file() or file_info(path) != info:
        raise BackupError(f"Portable batch checksum mismatch: {name}")


def read_manifest(bundle):
    path = bundle / MANIFEST
    if path.is_symlink() or not path.is_file() or path.stat().st_size > 32 * 1024 * 1024:
        raise BackupError("Invalid batch manifest.")
    manifest = json.loads(path.read_text(encoding="utf-8"))
    if (not isinstance(manifest, dict) or manifest.get("kind") != FORMAT or not BACKUP_ID.fullmatch(manifest.get("id", ""))
            or type(manifest.get("job_id")) is not int or manifest["job_id"] < 1
            or not isinstance(manifest.get("files"), dict)
            or not isinstance(manifest.get("roots"), list)
            or not 1 <= len(manifest["roots"]) <= 64
            or manifest["roots"] != [f"root-{i}" for i in range(len(manifest["roots"]))]
            or any(not isinstance(info, dict) or type(info.get("size")) is not int
                   or not isinstance(info.get("sha256"), str)
                   for info in manifest["files"].values())):
        raise BackupError("Invalid batch manifest.")
    return manifest, validated_entries(manifest, manifest["id"])


def rebase_batch_catalog(stage, destination, manifest, entries, mapped):
    with closing(connect(stage / DATABASE)) as db:
        schema = catalog_version(db)
        with rewrite_copy(db, manifest["job_id"]) as (present, state):
            if (schema != manifest["schema"] or state != manifest["state"]
                    or state in {"running", "queued"}
                    or db.execute("SELECT COUNT(*) FROM agent_jobs").fetchone() != (1,)
                    or db.execute("SELECT 1 FROM agent_work WHERE lease IS NOT NULL OR owner IS NOT NULL").fetchone()
                    or db.execute("SELECT 1 FROM media WHERE id NOT IN keep_media").fetchone()):
                raise BackupError("Catalog and manifest do not describe one portable, stopped batch.")
            for name in ("agent_claims", "agent_daemon", "agent_receipts", "agent_upload_intent",
                         "desktop_edit_guard", EVENT_TABLE, REFRESH_SCHEDULE_TABLE):
                if name in present and db.execute(f"SELECT 1 FROM {name}").fetchone():
                    raise BackupError("The package contains active session state.")
            for media_id, raw in db.execute("SELECT id,metadata FROM media").fetchall():
                item = json.loads(raw)
                for obj, key, path, expected, optional in list(media_paths(item)):
                    rel = path.as_posix()
                    info = entries.get(rel)
                    if optional and info is None:
                        continue
                    if info is None or rel == DATABASE or (expected and expected != info["sha256"]):
                        raise BackupError("The catalog references an unverified file.")
                    if obj is not None:
                        absolute = str(destination.joinpath(*mapped[rel].split("/")))
                        obj[key] = windows_extended_path(absolute) if os.name == "nt" else absolute
                db.execute("UPDATE media SET metadata=? WHERE id=?", (json.dumps(item, ensure_ascii=False), media_id))
            catalog_version(db)


def prepare_destination(destination, bundle=None):
    destination = destination.parent.resolve() / destination.name
    if (destination.exists() or destination.is_symlink()
            or (bundle is not None and destination.is_relative_to(bundle))):
        raise BackupError("Choose a new data directory outside the batch folder.")
    destination.parent.mkdir(parents=True, exist_ok=True)
    return destination


def restore_payload(stage, destination, manifest, entries, transfer):
    # Payload plus space for SQLite's rollback journal while rewriting paths.
    require_space(destination.parent, sum(i["size"] for i in entries.values()) + entries[DATABASE]["size"])
    mapped = imported_paths(entries)
    for name, info in entries.items():
        target = stage / mapped[name]
        target.parent.mkdir(parents=True, exist_ok=True)
        transfer(name, info, target)
        verify_file(target, name, info)
    (stage / "library").mkdir(exist_ok=True)
    rebase_batch_catalog(stage, destination, manifest, entries, mapped)
    publish(stage, destination)
    return manifest


def import_batch(bundle, destination):
    if bundle.name == MANIFEST:
        if bundle.is_symlink():
            raise BackupError("Choose a regular batch.json file.")
        bundle = bundle.parent
    bundle = bundle.resolve()
    manifest, entries = read_manifest(bundle)
    destination = prepare_destination(destination, bundle)

    def copy(name, info, target):
        shutil.copyfile(checked_source(bundle, name), target)

    with TemporaryDirectory(prefix=".bdm-batch-", dir=destination.parent) as tmp:
        return restore_payload(Path(tmp), destination, manifest, entries, copy)


def backup_workspace(bundle, required):
    # Prefer the export volume. Read-only media may need the system temp folder.
    for directory in (bundle.parent, None):
        try:
            workspace = TemporaryDirectory(prefix=".bdm-batch-verify-", dir=directory)
        except OSError:
            if directory is None:
                raise
            continue
        try:
            require_space(Path(workspace.name).parent, required)
        except (OSError, BackupError):
            workspace.cleanup()
            if directory is None:
                raise
            continue
        return workspace


def repository_backup(bundle, remote):
    if bundle.name == MANIFEST:
        bundle = bundle.parent
    bundle = bundle.resolve()
    manifest, entries = read_manifest(bundle)
    biggest = max(info["size"] for info in entries.values())
    required = max(biggest, 2 * entries[DATABASE]["size"], 2 * (bundle / MANIFEST).stat().st_size)
    with backup_workspace(bundle, required) as tmp:
        scratch = Path(tmp)
        # Validate every file and rehearse the catalog rewrite before uploading.
        # Only the catalog needs a writable copy; media are verified in place.
        for name, info in entries.items():
            source = checked_source(bundle, name)
            if name == DATABASE:
                shutil.copyfile(source, scratch / DATABASE)
                source = scratch / DATABASE
            verify_file(source, name, info)
        rebase_batch_catalog(scratch, scratch / "verified", manifest, entries, imported_paths(entries))
        (scratch / DATABASE).unlink()

        readback = scratch / "readback.bin"
        verified = set()
        for name, info in entries.items():
            key = object_key(info)
            if key in verified:
                continue
            if not remote.fetch(key, readback, info, missing_ok=True):
                # Never upload directly from a mutable source. Keep only one
                # verified object at a time, freeing it before remote readback.
                snapshot = scratch / "upload.bin"
                shutil.copyfile(checked_source(bundle, name), snapshot)
                verify_file(snapshot, name, info)
                remote.upload(key, snapshot)
                snapshot.unlink()
                remote.fetch(key, readback, info)
            readback.unlink()
            verified.add(key)
        manifest_file = scratch / MANIFEST
        shutil.copyfile(bundle / MANIFEST, manifest_file)
        staged_manifest, _ = read_manifest(scratch)
        if staged_manifest != manifest:
            raise BackupError("The local manifest changed during upload.")
        info = file_info(manifest_file)
        key = f"portable-batches/{manifest['id']}/{MANIFEST}"
        if not remote.fetch(key, readback, info, missing_ok=True):
            remote.upload(key, manifest_file)
            remote.fetch(key, readback, info)
    return manifest


def repository_import(remote, batch_id, destination, manifest_path=None):
    if manifest_path is not None:
        if manifest_path.name != MANIFEST:
            raise BackupError("Choose a batch.json manifest.")
        supplied, _ = read_manifest(manifest_path.parent)
        if batch_id and batch_id != supplied["id"]:
            raise BackupError("The supplied manifest is for a different batch.")
        batch_id = supplied["id"]
    if not batch_id or not BACKUP_ID.fullmatch(batch_id):
        raise BackupError("Choose an exported batch ID or batch.json.")
    destination = prepare_destination(destination)
    with TemporaryDirectory(prefix=".bdm-batch-fetch-", dir=destination.parent) as tmp:
        stage = Path(tmp)
        path = stage / MANIFEST
        remote.fetch(f"portable-batches/{batch_id}/{MANIFEST}", path,
                     file_info(manifest_path) if manifest_path else None)
        manifest, entries = read_manifest(stage)
        if manifest["id"] != batch_id:
            raise BackupError("The repository manifest ID did not match the requested batch.")
        path.unlink()

        def download(name, info, target):
            remote.fetch(object_key(info), target, info)

        return restore_payload(stage, destination, manifest, entries, download)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", type=Path)
    parser.add_argument("--json", action="store_true")
    commands = parser.add_subparsers(dest="command", required=True)
    export = commands.add_parser("export")
    export.add_argument("--data", type=Path, required=True)
    export.add_argument("--job", type=int, required=True)
    export.add_argument("--library", type=Path, action="append", default=[])
    export.add_argument("--destination", type=Path, required=True)
    recover = commands.add_parser("import")
    recover.add_argument("--bundle", type=Path, required=True)
    recover.add_argument("--destination", type=Path, required=True)
    push = commands.add_parser("repo-backup")
    push.add_argument("--bundle", type=Path, required=True)
    pull = commands.add_parser("repo-import")
    pull.add_argument("--id")
    pull.add_argument("--manifest", type=Path)
    pull.add_argument("--destination", type=Path, required=True)
    for repository in (push, pull):
        repository.add_argument("--dataset")
        repository.add_argument("--revision", default="master")
        repository.add_argument("--site", choices=("modelscope.cn", "modelscope.ai"))
    args = parser.parse_args()
    try:
        if args.command == "export":
            result = export_batch(args.data, args.job, args.destination, args.library)
        elif args.command == "import":
            result = import_batch(args.bundle, args.destination)
        else:
            dataset = args.dataset or (configured_dataset(args.config) if args.config else None)
            token = os.getenv("MODELSCOPE_TOKEN", "").strip()
            if not dataset or not valid_dataset(dataset):
                raise BackupError("请先保存私有魔搭数据集。")
            if not token and args.config and os.name == "nt":
                token = windows_token(dataset)
            if not token:
                raise BackupError("请先保存魔搭令牌，或在本地设置 MODELSCOPE_TOKEN。")
            site = args.site or (configured_site(args.config) if args.config else None)
            with redirect_stdout(sys.stderr):
                remote = ModelScope(dataset, args.revision, token, site=site)
                result = (repository_backup(args.bundle, remote) if args.command == "repo-backup"
                          else repository_import(remote, args.id, args.destination, args.manifest))
        report = {"batch_id": result["id"], "job_id": result["job_id"], "state": result["state"]}
        if hasattr(args, "destination"):
            report["destination"] = str(args.destination.absolute())
        print(json.dumps(report, ensure_ascii=False))
    except Exception as exc:
        # SDK errors may include signed URLs; do not print remote exception text.
        message = str(exc) if isinstance(exc, BackupError) else f"批次操作失败（{type(exc).__name__}）。"
        if args.json:
            print(json.dumps({"error": message}, ensure_ascii=False))
        else:
            print(f"BDM batch: {message}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
