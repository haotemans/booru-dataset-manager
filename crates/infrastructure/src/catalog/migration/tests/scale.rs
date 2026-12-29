//! Repeatable v7 → v7+events benchmark. Synthetic metadata, no production files.
//! Run alone with TMPDIR on a volume with at least 2 GiB free.
use super::fixture;
use crate::catalog::SqliteCatalog;
use bdm_domain::ingest::StoredMedia;
use rusqlite::params;
use std::time::Instant;

fn measure(label: &str, mut sample: impl FnMut()) {
    let mut latencies = Vec::new();
    for _ in 0..21 {
        let start = Instant::now();
        sample();
        latencies.push(start.elapsed().as_micros());
    }
    let initial = latencies.remove(0);
    latencies.sort_unstable();
    println!(
        "{label}: first_us={initial} p50_us={} p95_us={} samples_us={latencies:?}",
        latencies[9], latencies[18]
    );
}

// Baseline query shape of agent/tools.rs::list before the one-statement page.
fn old_page(db: &SqliteCatalog, after: i64) -> Vec<StoredMedia> {
    let mut query = db.connection.prepare(
        "SELECT media_id FROM collection_media WHERE collection_id=?1 AND media_id>?2 ORDER BY media_id LIMIT ?3"
    ).unwrap();
    let ids: Vec<i64> = query
        .query_map(params![43, after, 24], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    ids.into_iter()
        .map(|id| db.media_by_id(id).unwrap().unwrap())
        .collect()
}

fn old_pending(db: &SqliteCatalog) -> Vec<i64> {
    let mut stmt = db.connection.prepare(
        "SELECT media_id FROM analysis_jobs WHERE state='pending' OR (?1 AND state='needs_model') ORDER BY media_id LIMIT ?2"
    ).unwrap();
    stmt.query_map(params![true, 64], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn write_roll_back(db: &SqliteCatalog) {
    let tx = db.connection.unchecked_transaction().unwrap();
    assert_eq!(
        tx.execute("UPDATE media SET keep=1-keep WHERE id<=1000", [])
            .unwrap(),
        1000
    );
    tx.rollback().unwrap();
}

#[test]
#[ignore = "100k + 1M synthetic SQLite metadata; writes temporary catalogs and verified backups"]
fn catalog_scale_v7_to_change_feed() {
    let template = serde_json::json!({
        "id": 0, "path": "fixture.png", "thumbnail": "fixture-thumb.png", "sha256": "0".repeat(64),
        "collections": [], "keep": false, "post": {
            "id": 1, "file_size": 1024, "image_width": 1024, "image_height": 1024,
            "tag_string": "artist sky", "tag_string_artist": "artist", "tag_string_character": "",
            "rating": "g", "is_deleted": false
        }
    })
    .to_string();
    for count in [100_000_i64, 1_000_000] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("catalog.sqlite3");
        let mut db = fixture(&path, 7);
        let tx = db.transaction().unwrap();
        tx.execute("UPDATE media SET metadata=?1 WHERE id=73", [&template])
            .unwrap();
        tx.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?1)
            INSERT INTO media(id,md5,metadata) SELECT i,printf('%032x',i),?2 FROM n WHERE i<>73",
            params![count, template],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO collection_media SELECT 43,id FROM media WHERE id<>73 ORDER BY id",
            [],
        )
        .unwrap();
        tx.execute("INSERT INTO analysis_jobs(media_id,state,reason)
            SELECT id, CASE WHEN id<=?1-64 THEN 'completed' WHEN id%2=1 THEN 'pending' ELSE 'needs_model' END,''
            FROM media ORDER BY id", [count]).unwrap();
        tx.commit().unwrap();
        drop(db);

        // Read the legacy schema directly for this controlled pre-migration baseline.
        let old = SqliteCatalog {
            annotation_source: Default::default(),
            connection: rusqlite::Connection::open(&path).unwrap(),
            media_lock: crate::coordination::media_lock(&path),
            style_notes: Default::default(),
        };
        let after = count - 24;
        let expected = old_page(&old, after);
        let ready = old_pending(&old);
        assert_eq!(expected.len(), 24);
        assert_eq!(ready.len(), 64);
        println!(
            "rows={count} sqlite={} file_bytes={}",
            rusqlite::version(),
            path.metadata().unwrap().len()
        );
        measure("v7_legacy_deep_page", || {
            assert_eq!(old_page(&old, after), expected)
        });
        measure("v7_legacy_ready", || assert_eq!(old_pending(&old), ready));
        measure("v7_legacy_1000_updates_rollback", || write_roll_back(&old));
        drop(old);

        let start = Instant::now();
        let db = SqliteCatalog::open(&path).unwrap();
        println!(
            "upgrade_and_open_ms={} backup_bytes={}",
            start.elapsed().as_millis(),
            path.with_extension("pre-v7.sqlite3")
                .metadata()
                .unwrap()
                .len()
        );
        measure("v7_events_deep_page", || {
            assert_eq!(db.media_page(Some(43), after, 24).unwrap(), expected)
        });
        measure("v7_events_ready", || {
            assert_eq!(db.pending_analysis_batch(64, true).unwrap(), ready)
        });
        measure("v7_events_1000_updates_rollback", || write_roll_back(&db));
        measure("v7_events_idle_read", || {
            assert_eq!(db.changes_since(0, 64).unwrap().head, 0)
        });
        for table in ["media", "collection_media", "analysis_jobs"] {
            assert_eq!(
                db.connection
                    .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                        .get::<_, i64>(0))
                    .unwrap(),
                count
            );
        }
    }
}
