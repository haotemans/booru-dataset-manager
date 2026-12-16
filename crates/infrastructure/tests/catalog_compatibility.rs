//! Public-entry regressions for legacy libraries. SQL only builds synthetic old
//! databases or inspects recovery points; migration goes through SqliteCatalog.
use bdm_config::{AppConfig, DownloadMediaPolicy};
use bdm_domain::sources::SourceProvider;
use bdm_infrastructure::catalog::SqliteCatalog;
use bdm_ports::{CatalogError, CollectionRepository};
use md5::Md5;
use rusqlite::{params, Connection, OpenFlags};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fs, path::Path, sync::Barrier, thread};

const V6: [&str; 6] = [
    include_str!("../src/migrations/001_collections.sql"),
    include_str!("../src/migrations/002_media.sql"),
    include_str!("../src/migrations/003_workflows.sql"),
    include_str!("../src/migrations/004_discovered_artists.sql"),
    include_str!("../src/migrations/005_download_queries.sql"),
    include_str!("../src/migrations/006_source_providers.sql"),
];
const CAPTION: &str = "人工标注，留空格  \r\nsecond line";
const ORIGINAL: &str = "原图 [一] #1.png";

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn legacy(path: &Path) -> Connection {
    let db = Connection::open(path).unwrap();
    db.pragma_update(None, "foreign_keys", false).unwrap();
    for (i, sql) in V6.iter().enumerate() {
        db.execute_batch(sql).unwrap();
        db.execute(
            "INSERT INTO schema_migrations(version, checksum) VALUES(?1, ?2)",
            params![i + 1, sha(sql.replace("\r\n", "\n").as_bytes())],
        )
        .unwrap();
    }
    db.execute_batch(
        "INSERT INTO collections(id,provider,source_tag_id,category,tag,remote_post_count)
         VALUES(13,'danbooru',42,1,'旧画师',3),(16,'gelbooru',42,1,'旧画师',5);",
    )
    .unwrap();
    db
}

fn read_only(path: &Path) -> Connection {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

fn assert_v6(path: &Path) {
    let db = read_only(path);
    let version: i64 = db
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 6);
    let steps: i64 = db
        .query_row("SELECT count(*) FROM schema_migrations", [], |r| r.get(0))
        .unwrap();
    assert_eq!(steps, 6);
}

#[test]
fn old_config_media_and_reviewed_caption_survive_upgrade_and_restore_to_a_copy() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("旧图库 (测试)");
    fs::create_dir(&root).unwrap();
    let config: AppConfig = serde_json::from_value(json!({
        "library_root": root, "minimum_width": 832, "minimum_height": 1216,
        "allow_unknown_dimensions": false
    }))
    .unwrap();
    assert_eq!(config.download_media, DownloadMediaPolicy::StaticImagesOnly);
    assert!(config.flatten_transparency);
    let path = Path::new(config.library_root.as_ref().unwrap()).join("收藏.sqlite3");
    let original = root.join(ORIGINAL);
    image::RgbImage::new(2, 3).save(&original).unwrap();
    let bytes = fs::read(&original).unwrap();
    let md5 = format!("{:x}", Md5::digest(&bytes));
    let txt = original.with_extension("txt");
    fs::write(&txt, CAPTION).unwrap();
    // Deliberately omit modern optional fields. The two providers reused
    // numeric post/tag IDs, but the legacy catalog stores only one file.
    let post = json!({
        "id": 77, "md5": md5, "file_ext": "png", "file_size": bytes.len(),
        "image_width": 2, "image_height": 3, "tag_string": "旧画师",
        "tag_string_artist": "旧画师", "tag_string_character": "",
        "rating": "g", "is_deleted": false
    });
    let media = json!({
        "id": 21, "post": post, "path": original, "thumbnail": root.join("预览.png"),
        "sha256": sha(&bytes), "collections": [], "keep": false
    });
    let db = legacy(&path);
    db.execute(
        "INSERT INTO media(id,md5,metadata,keep) VALUES(21,?1,?2,1)",
        params![md5, media.to_string()],
    )
    .unwrap();
    db.execute_batch("INSERT INTO collection_media VALUES(13,21),(16,21);")
        .unwrap();
    let mut second = post.clone();
    second["provider"] = json!(SourceProvider::Gelbooru);
    db.execute(
        "INSERT INTO media_sources(post_id,media_id,metadata,provider)
         VALUES(77,21,?1,'danbooru'),(77,21,?2,'gelbooru')",
        params![post.to_string(), second.to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state,reviewed)
         VALUES(21,'caption',?1,?2,'human','complete',1)",
        params![CAPTION, sha(CAPTION.as_bytes())],
    )
    .unwrap();
    drop(db);

    let check = |catalog: SqliteCatalog| {
        let images = catalog.list_media().unwrap();
        assert_eq!(images.len(), 1);
        let item = &images[0];
        assert_eq!(item.id, 21);
        assert_eq!(item.path, original);
        assert_eq!(item.sha256, sha(&bytes));
        assert_eq!(item.post.provider, SourceProvider::Danbooru);
        assert_eq!(item.collections, [13, 16].into());
        assert!(item.keep);
        assert_eq!(
            catalog.media_source_providers().unwrap()[&21],
            [SourceProvider::Danbooru, SourceProvider::Gelbooru].into()
        );
        let texts = catalog.list_artifacts().unwrap();
        assert_eq!(texts.len(), 1);
        assert_eq!(texts[0].media_id, 21);
        assert_eq!(texts[0].kind, "caption");
        assert_eq!(texts[0].content, CAPTION);
        assert!(texts[0].reviewed);
        assert_eq!(fs::read(&original).unwrap(), bytes);
        assert_eq!(fs::read(&txt).unwrap(), CAPTION.as_bytes());
    };
    check(SqliteCatalog::open(&path).unwrap());
    check(SqliteCatalog::connect_existing(&path, true).unwrap());

    let backup = path.with_extension("pre-v6.sqlite3");
    assert_v6(&backup);
    let before = fs::read(&backup).unwrap();
    let copy = temp.path().join("单独恢复.sqlite3");
    fs::copy(&backup, &copy).unwrap();
    check(SqliteCatalog::open(&copy).unwrap());
    assert_eq!(sha(&fs::read(&backup).unwrap()), sha(&before));
}

#[test]
fn concurrent_legacy_open_preserves_one_rollback_point_and_one_query() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("catalog.sqlite3");
    drop(legacy(&path));
    let start = Barrier::new(4);
    let results = thread::scope(|s| {
        let workers: Vec<_> = (0..4)
            .map(|_| {
                s.spawn(|| {
                    start.wait();
                    let mut catalog = SqliteCatalog::open(&path).unwrap();
                    catalog.add_query("blue sky").unwrap()
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(results.iter().filter(|r| r.created).count(), 1);
    assert!(results.iter().all(|r| r.record.id == results[0].record.id));
    assert_eq!(
        SqliteCatalog::connect_existing(&path, true)
            .unwrap()
            .list()
            .unwrap()
            .len(),
        3
    );
    let backup = path.with_extension("pre-v6.sqlite3");
    assert_v6(&backup);
    let count: i64 = read_only(&backup)
        .query_row("SELECT count(*) FROM collections", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 2);
    assert_eq!(
        fs::read_dir(temp.path())
            .unwrap()
            .filter(|entry| entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("catalog.pre-v6."))
            .count(),
        1
    );
}

#[test]
fn orphan_aborts_table_rebuild_without_rewriting_or_discarding_the_link() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("catalog.sqlite3");
    let db = legacy(&path);
    db.execute_batch("INSERT INTO collection_media VALUES(13,999);")
        .unwrap();
    drop(db);
    let before = sha(&fs::read(&path).unwrap());
    assert!(matches!(
        SqliteCatalog::open(&path),
        Err(CatalogError::Schema)
    ));
    assert_eq!(sha(&fs::read(&path).unwrap()), before);
    assert_v6(&path);
    let orphan: i64 = read_only(&path)
        .query_row(
            "SELECT media_id FROM collection_media WHERE collection_id=13",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(orphan, 999);
}

#[test]
fn unknown_future_and_non_sqlite_files_are_never_repaired_in_place() {
    let temp = tempfile::tempdir().unwrap();
    let future = temp.path().join("future.sqlite3");
    legacy(&future)
        .execute_batch("PRAGMA user_version=2147483647")
        .unwrap();
    let damaged = temp.path().join("damaged.sqlite3");
    fs::write(&damaged, b"not an sqlite file").unwrap();
    for path in [&future, &damaged] {
        let before = sha(&fs::read(path).unwrap());
        for attempt in [
            SqliteCatalog::connect_existing(path, true),
            SqliteCatalog::connect_existing(path, false),
            SqliteCatalog::open(path),
        ] {
            assert!(attempt.is_err());
        }
        assert_eq!(sha(&fs::read(path).unwrap()), before);
    }
}
