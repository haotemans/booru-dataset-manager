use super::*;
use bdm_ports::CollectionRepository;

#[test]
fn existing_clients_publish_only_committed_rows_and_allow_bounded_replay() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("changes.sqlite3");
    let mut writer = SqliteCatalog::open(&path).unwrap();
    let reader = SqliteCatalog::connect_existing(&path, true).unwrap();
    let before = reader.changes_since(0, 256).unwrap();
    assert_eq!(before.head, 0);
    assert!(!before.snapshot_required);
    for (after, limit) in [(-1, 1), (0, 0), (0, 257), (0, usize::MAX)] {
        assert!(reader.changes_since(after, limit).is_err());
    }
    let tx = writer.connection.transaction().unwrap();
    tx.execute(
        "INSERT INTO collections(category,tag) VALUES (0,'rolled_back')",
        [],
    )
    .unwrap();
    assert_eq!(reader.changes_since(0, 256).unwrap(), before);
    tx.rollback().unwrap();
    assert_eq!(reader.changes_since(0, 256).unwrap(), before);

    let key = writer
        .add_query("never_publish_the_name")
        .unwrap()
        .record
        .id;
    let first = reader.changes_since(0, 1).unwrap();
    assert_eq!(first.events.len(), 1);
    assert_eq!(first.events[0].entity_id, key);
    assert_eq!(first.events[0].operation, "insert");
    assert_eq!(first.events[0].topic, "collection");
    assert!(!serde_json::to_string(&first)
        .unwrap()
        .contains("never_publish"));
    assert_eq!(first, reader.changes_since(0, 1).unwrap());

    // A raw v7 writer is oblivious to the feed. Its mutations are still sequenced.
    let legacy = Connection::open(&path).unwrap();
    legacy.execute_batch(
        "INSERT INTO media(id,md5,metadata) VALUES(77,'test','private path');
         INSERT INTO collection_media VALUES(1,77);
         INSERT INTO media_sources(post_id,media_id,metadata) VALUES(42,77,'secret');
         INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state)
           VALUES(77,'tags','private tags','sha','person','complete');
         INSERT INTO agent_reviews(media_id,image_sha256,decision,report) VALUES(77,'abc','reject','private review');
         INSERT INTO media_quality(media_id,provenance) VALUES(77,'private model');
         UPDATE media SET keep=1 WHERE id=77;"
    ).unwrap();
    drop(reader);
    let reader = SqliteCatalog::connect_existing(&path, true).unwrap();
    let mut cursor = first.head;
    let mut topics = Vec::new();
    loop {
        let page = reader.changes_since(cursor, 2).unwrap();
        assert!(!page.snapshot_required);
        assert!(page.events.len() <= 2);
        assert!(!serde_json::to_string(&page).unwrap().contains("private"));
        for event in page.events {
            cursor += 1;
            assert_eq!(event.id, cursor);
            assert_eq!(event.entity_id, 77);
            topics.push(event.topic);
        }
        assert_eq!(page.next_cursor, cursor);
        if cursor == page.head {
            break;
        }
    }
    assert_eq!(
        topics,
        [
            "media",
            "membership",
            "source",
            "annotation",
            "review",
            "quality",
            "media"
        ]
    );
    assert!(reader.changes_since(cursor, 256).unwrap().events.is_empty());
    assert!(
        reader
            .changes_since(cursor + 1, 256)
            .unwrap()
            .snapshot_required
    );
}

#[test]
fn task_updates_notify_the_job_not_the_private_lease_and_heartbeat_does_not_flood() {
    let db = SqliteCatalog::in_memory().unwrap();
    db.connection.execute_batch(
        "INSERT INTO media(id,md5,metadata) VALUES(77,'test','{}');
         INSERT INTO workflow_jobs(id,kind,metadata) VALUES(3,'test','{}');
         INSERT INTO agent_jobs VALUES(3,'request','hash','{}','{}','running');
         INSERT INTO agent_work(id,job_id,media_id,sha,revision,stage) VALUES(11,3,77,'abc','v1','triage');
         INSERT INTO agent_handoffs(job_id,human) VALUES(3,1);
         UPDATE agent_work SET lease='private lease',generation=generation+1,owner='private owner' WHERE id=11;",
    ).unwrap();
    let page = db.changes_since(0, 256).unwrap();
    assert_eq!(page.events.len(), 6);
    assert!(page.events[1..].iter().all(|e| e.entity_id == 3));
    assert_eq!(page.events[4].topic, "handoff");
    assert_eq!(page.events[5].topic, "work");
    assert!(!serde_json::to_string(&page).unwrap().contains("private"));
    db.connection
        .execute("UPDATE agent_work SET expires=123 WHERE id=11", [])
        .unwrap();
    assert_eq!(db.changes_since(page.head, 256).unwrap().head, page.head);
}

#[test]
fn trimming_and_holes_require_a_snapshot_and_failed_events_roll_back_the_mutation() {
    let mut db = SqliteCatalog::in_memory().unwrap();
    db.connection
        .execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<9000)
         INSERT INTO media(id,md5,metadata) SELECT i,i,'{}' FROM n;",
        )
        .unwrap();
    let gap = db.changes_since(0, 256).unwrap();
    assert!(gap.snapshot_required);
    assert_eq!(gap.next_cursor, gap.head);
    assert_eq!(gap.head, 9000);
    assert!(gap.events.is_empty());
    let count: i64 = db
        .connection
        .query_row("SELECT count(*) FROM bdm_catalog_evt_v1", [], |r| r.get(0))
        .unwrap();
    assert!((8192..8256).contains(&count));
    let start = gap.head - count;
    assert_eq!(db.changes_since(start, 256).unwrap().events.len(), 256);
    assert!(db.changes_since(start - 1, 1).unwrap().snapshot_required);

    db.connection
        .execute_batch(
            "DELETE FROM bdm_catalog_evt_v1 WHERE id=8999;
         CREATE TRIGGER fail_event BEFORE INSERT ON bdm_catalog_evt_v1
         BEGIN SELECT RAISE(ABORT,'injected write failure'); END;",
        )
        .unwrap();
    let hole = db.changes_since(8997, 3).unwrap();
    assert!(hole.snapshot_required && hole.events.is_empty());
    assert!(db.add_query("not_committed").is_err());
    assert!(db.list().unwrap().is_empty());
}

#[test]
fn changed_extension_is_not_treated_as_a_new_or_empty_feed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("changes.sqlite3");
    let db = SqliteCatalog::open(&path).unwrap();
    db.connection
        .execute_batch("DROP TRIGGER bdm_catalog_evt_media_update")
        .unwrap();
    assert!(db.changes_since(0, 1).is_err());
    drop(db);
    assert!(matches!(
        SqliteCatalog::open(&path),
        Err(CatalogError::Schema)
    ));
}
