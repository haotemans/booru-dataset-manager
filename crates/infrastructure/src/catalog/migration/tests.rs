use super::*;
use crate::catalog::SqliteCatalog;
use bdm_ports::CollectionRepository;
use rusqlite::TransactionBehavior;

// Pinned to the released LF-normalized SQL at a04bb332, not recomputed
// from the code under test. A modified old script must break this fixture.
const RELEASED: [&str; 7] = [
    "7a801250331f096d9d6867ef455fb02854c99bed9787145433311f0dce5135ac",
    "5b43c376c2194acb15d5387efeadced356745ffac5dbf1ec958051ed34535ca8",
    "16f8dbd5f003407a0ab44dce0b7e3115dfcc999126eacb99c75230c00596d7a8",
    "ae2e8e76b86879416c1c5e0288095cecca535bef0733924b2743e29dd7dd081d",
    "9860c43afeeeca5505d862d74b2062359f7eb1c3cce8a1c2fabac22b050b3009",
    "79d72baacc5b0bb9c8b0697046c3ee79d71702275ee7a4f731082c40052ad1c8",
    "f7c70bb315237dabcc351a1a20632913c2b94b389d8e35710b8728e388abf6e6",
];

fn fixture(path: &Path, n: usize) -> Connection {
    let db = Connection::open(path).unwrap();
    db.pragma_update(None, "foreign_keys", false).unwrap();
    for (i, checksum) in RELEASED[..n].iter().enumerate() {
        db.execute_batch(SCRIPTS[i]).unwrap();
        db.execute(
            "INSERT INTO schema_migrations(version,checksum) VALUES(?1,?2)",
            params![i + 1, checksum],
        )
        .unwrap();
    }
    db.execute_batch(
        "INSERT INTO collections(id,provider,source_tag_id,category,tag,remote_post_count)
         VALUES (43,'danbooru',87,1,'测试',9);",
    )
    .unwrap();
    if n >= 2 {
        db.execute_batch(
            "INSERT INTO media(id,md5,metadata,keep) VALUES(73,'synthetic','人工原文',1);
             INSERT INTO collection_media(collection_id,media_id) VALUES(43,73);",
        )
        .unwrap();
    }
    db
}

#[test]
fn every_released_schema_preserves_ids_data_and_checksums_across_reopen() {
    for n in 1..=RELEASED.len() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("图库.sqlite3");
        drop(fixture(&path, n));
        for _ in 0..2 {
            let repo = SqliteCatalog::open(&path).unwrap();
            let records = repo.list().unwrap();
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].id, 43);
            assert_eq!(records[0].name, "测试");
            require_current(&repo.connection).unwrap();
            if n >= 2 {
                let text: String = repo.connection.query_row(
                    "SELECT m.metadata FROM media m JOIN collection_media cm ON m.id=cm.media_id
                     WHERE m.id=73 AND m.keep=1 AND cm.collection_id=43",
                    [], |r| r.get(0)
                ).unwrap();
                assert_eq!(text, "人工原文");
            }
        }
        let backup = path.with_extension(format!("pre-v{n}.sqlite3"));
        if n < SCRIPTS.len() {
            let old =
                Connection::open_with_flags(backup, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            assert_eq!(version(&old), Ok(n as i64));
            verify(&old, &PLAN[..n]).unwrap();
        } else {
            assert!(!backup.exists());
        }
    }
}

#[test]
fn append_after_v7_applies_only_the_missing_step_and_rolls_back_bad_versions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("catalog.sqlite3");
    let mut db = fixture(&path, 7);
    db.execute_batch(
        "CREATE INDEX retained_v7_index ON collections(tag);
         INSERT INTO collections(provider,category,tag) VALUES('pixiv',1,'artist');",
    )
    .unwrap();
    // An isolated test migration, never installed in a user's catalog.
    let mut plan: Vec<_> = SCRIPTS[..7].iter().copied().map(Migration::new).collect();
    plan.push(Migration::new(
        "CREATE TABLE future(id INTEGER); PRAGMA user_version=9;",
    ));
    {
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        assert_eq!(apply_plan(&tx, &plan), Err(CatalogError::Schema));
    }
    assert_eq!(version(&db), Ok(7));
    verify(&db, &PLAN[..7]).unwrap();
    plan[7] = Migration::new("CREATE TABLE future(id INTEGER); PRAGMA user_version=8;");
    for _ in 0..2 {
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        apply_plan(&tx, &plan).unwrap();
        tx.commit().unwrap();
        assert_eq!(version(&db), Ok(8));
        verify(&db, &plan).unwrap();
    }
    // A replay of v7 would drop the existing index on the rebuilt table.
    let tag: String = db
        .query_row(
            "SELECT tag FROM collections INDEXED BY retained_v7_index WHERE provider='pixiv'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tag, "artist");
    let backup = Connection::open_with_flags(
        path.with_extension("pre-v7.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    assert_eq!(version(&backup), Ok(7));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn incompatible_or_corrupted_history_rejected_by_startup_and_fast_connections() {
    for bad in [
        "PRAGMA user_version=2147483647",
        "PRAGMA user_version=-1",
        "UPDATE schema_migrations SET checksum='changed' WHERE version=7",
        "DELETE FROM schema_migrations WHERE version=4",
        "INSERT INTO schema_migrations(version,checksum) VALUES(2147483647,'unknown')",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.sqlite3");
        let db = SqliteCatalog::open(&path).unwrap();
        db.connection.execute_batch(bad).unwrap();
        drop(db);
        let before = digest(&path).unwrap();
        for attempt in [
            SqliteCatalog::open(&path),
            SqliteCatalog::connect_existing(&path, false),
            SqliteCatalog::connect_existing(&path, true),
        ] {
            assert!(matches!(attempt, Err(CatalogError::Schema)), "{bad}");
        }
        assert_eq!(digest(&path).unwrap(), before);
        assert!(!path.with_extension("pre-v7.sqlite3").exists());
    }
}

#[test]
fn failed_table_rebuild_leaves_v6_untouched_and_allows_retry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("catalog.sqlite3");
    let db = fixture(&path, 6);
    db.execute_batch("CREATE TABLE media_sources_v7(blocker TEXT)")
        .unwrap();
    drop(db);
    let before = digest(&path).unwrap();
    assert!(matches!(
        SqliteCatalog::open(&path),
        Err(CatalogError::Schema)
    ));
    assert_eq!(digest(&path).unwrap(), before);
    let db = Connection::open(&path).unwrap();
    assert_eq!(version(&db), Ok(6));
    verify(&db, &PLAN[..6]).unwrap();
    db.execute_batch("DROP TABLE media_sources_v7").unwrap();
    drop(db);
    let repo = SqliteCatalog::open(&path).unwrap();
    assert_eq!(repo.list().unwrap()[0].id, 43);
}

#[test]
fn wal_snapshot_preserves_committed_rows_without_clobbering_stale_backup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("catalog.sqlite3");
    let stale = path.with_extension("pre-v6.sqlite3");
    fs::write(&stale, b"unrelated prior snapshot").unwrap();
    let writer = fixture(&path, 6);
    writer
        .execute_batch(
            "PRAGMA journal_mode=WAL;
         UPDATE collections SET tag='committed-in-wal' WHERE id=43;",
        )
        .unwrap();
    let repo = SqliteCatalog::open(&path).unwrap();
    assert_eq!(repo.list().unwrap()[0].name, "committed-in-wal");
    assert_eq!(fs::read(&stale).unwrap(), b"unrelated prior snapshot");
    let backup = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|item| {
            item != &stale
                && item
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("catalog.pre-v6.")
        })
        .unwrap();
    let copy = Connection::open_with_flags(backup, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert_eq!(version(&copy), Ok(6));
    let tag: String = copy
        .query_row("SELECT tag FROM collections WHERE id=43", [], |r| r.get(0))
        .unwrap();
    assert_eq!(tag, "committed-in-wal");
}

#[test]
fn future_schema_is_rejected_even_when_a_writer_holds_the_lock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("catalog.sqlite3");
    let writer = fixture(&path, 7);
    writer
        .execute_batch("PRAGMA user_version=2147483647; BEGIN IMMEDIATE;")
        .unwrap();
    assert!(matches!(
        SqliteCatalog::open(&path),
        Err(CatalogError::Schema)
    ));
    writer.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn orphaned_journal_is_not_attached_to_a_new_backup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("catalog.sqlite3");
    drop(fixture(&path, 6));
    let journal = path.with_extension("pre-v6.sqlite3-journal");
    fs::write(&journal, b"unrelated pending transaction").unwrap();
    SqliteCatalog::open(&path).unwrap();
    assert_eq!(fs::read(journal).unwrap(), b"unrelated pending transaction");
    assert!(!path.with_extension("pre-v6.sqlite3").exists());
    assert_eq!(
        fs::read_dir(dir.path())
            .unwrap()
            .map(|item| item.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("catalog.pre-v6.") && name.ends_with(".sqlite3"))
            .count(),
        1
    );
}

#[test]
fn change_feed_upgrade_snapshots_v7_wal_once_and_preserves_linked_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("catalog.sqlite3");
    let writer = fixture(&path, 7);
    writer
        .execute_batch(
            "PRAGMA journal_mode=WAL;
         UPDATE collections SET tag='saved-in-wal' WHERE id=43;",
        )
        .unwrap();
    let legacy = SqliteCatalog::connect_existing(&path, true).unwrap();
    assert!(matches!(
        legacy.changes_since(0, 1),
        Err(bdm_ports::IngestError::Feedback {
            code: "catalog_events_unavailable",
            ..
        })
    ));
    let backup = path.with_extension("pre-events-v1.sqlite3");
    assert!(!backup.exists());
    drop(legacy);
    for _ in 0..2 {
        let db = SqliteCatalog::open(&path).unwrap();
        assert_eq!(version(&db.connection), Ok(7));
        assert_eq!(db.list().unwrap()[0].name, "saved-in-wal");
        let linked: String = db
            .connection
            .query_row(
                "SELECT metadata FROM media JOIN collection_media cm ON media.id=cm.media_id
            WHERE cm.collection_id=43 AND media.id=73 AND media.keep=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(linked, "人工原文");
        assert_eq!(db.changes_since(0, 1).unwrap().head, 0);
    }
    let copy = Connection::open_with_flags(backup, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert_eq!(version(&copy), Ok(7));
    verify(&copy, &PLAN).unwrap();
    assert!(!super::super::changes::installed(&copy).unwrap());
    let tag: String = copy
        .query_row("SELECT tag FROM collections WHERE id=43", [], |r| r.get(0))
        .unwrap();
    assert_eq!(tag, "saved-in-wal");
    assert_eq!(
        fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|x| x.file_name().to_string_lossy().contains("pre-events-v1"))
            .count(),
        1
    );
}

#[test]
fn unavailable_feed_backup_slot_aborts_before_installation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("catalog.sqlite3");
    drop(fixture(&path, 7));
    let first = path.with_extension("pre-events-v1.sqlite3");
    let before = digest(&path).unwrap();
    // Exhaust the fallback slot without guessing SQLite backup file bytes.
    let tx_db = Connection::open(&path).unwrap();
    let tx = tx_db.unchecked_transaction().unwrap();
    snapshot(&tx, &PLAN, "test-rollback").unwrap();
    let sha = digest(&path.with_extension("test-rollback.sqlite3")).unwrap();
    drop(tx);
    drop(tx_db);
    fs::write(&first, "other backup").unwrap();
    let alternate = first.with_extension(format!("{sha}.sqlite3"));
    fs::write(&alternate, "do not overwrite").unwrap();
    assert!(matches!(
        SqliteCatalog::open(&path),
        Err(CatalogError::Storage)
    ));
    assert_eq!(digest(&path).unwrap(), before);
    assert_eq!(fs::read(&first).unwrap(), b"other backup");
    assert_eq!(fs::read(&alternate).unwrap(), b"do not overwrite");
    assert!(!super::super::changes::installed(&Connection::open(&path).unwrap()).unwrap());
}

#[test]
fn rollback_space_includes_pages_committed_only_to_wal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("catalog.sqlite3");
    let writer = fixture(&path, 6);
    writer
        .execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
             CREATE TABLE local_notes(id INTEGER PRIMARY KEY, body BLOB);
             INSERT INTO local_notes VALUES(1, zeroblob(1048576));",
        )
        .unwrap();
    let planned = rollback_image_bytes(&writer).unwrap();
    assert!(planned > fs::metadata(&path).unwrap().len());
    let catalog = SqliteCatalog::open(&path).unwrap();
    assert_eq!(catalog.list().unwrap()[0].name, "测试");
    assert_eq!(
        fs::metadata(path.with_extension("pre-v6.sqlite3"))
            .unwrap()
            .len(),
        planned
    );
}

mod scale;
