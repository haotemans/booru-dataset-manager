use super::*;
use crate::{
    ingest::LocalImportSpec,
    workflow_tests::{fixture, Fixture},
};
use bdm_ports::{CollectionRepository, IngestRepository};
use std::{cell::Cell, path::PathBuf, sync::atomic::AtomicBool};

thread_local! {
    static EXIT_AT: Cell<&'static str> = const { Cell::new("") };
}

pub(super) fn interrupt_at(step: &str) {
    if EXIT_AT.get() == step {
        // Child process only; skip all destructors including the open SQL
        // transaction. Its parent owns and removes the isolated fixture.
        std::process::exit(91);
    }
}

fn pending(repo: &SqliteCatalog) -> String {
    repo.connection
        .query_row("SELECT metadata FROM import_journal", [], |r| r.get(0))
        .unwrap()
}

fn staged(root: &Path, token: &str) -> PathBuf {
    let Journal::PublishV1 { staging, .. } = serde_json::from_str(token).unwrap();
    root.join(staging)
}

#[test]
fn process_exit_at_each_publication_boundary_recovers_exactly_once() {
    const CHILD: &str = "BDM_TEST_PUBLICATION_BOUNDARY";
    if let Ok(step) = std::env::var(CHILD) {
        let root = std::env::current_dir().unwrap();
        let source = root.join("输入.png");
        let mut catalog =
            SqliteCatalog::connect_existing(&root.join("catalog.sqlite3"), false).unwrap();
        EXIT_AT.set(match step.as_str() {
            "claimed" => "claimed",
            "promoted" => "promoted",
            _ => panic!("unexpected step"),
        });
        let spec = LocalImportSpec {
            path: source,
            collection_id: 1,
            minimum_short_side: 1,
            flatten_transparency: false,
            keep: true,
            artist: "illustrator".into(),
            character: "character".into(),
            general_tags: "test".into(),
            rating: "g".into(),
        };
        catalog
            .import_local_file(&root.join("图库"), &spec)
            .unwrap();
        panic!("missed fault point");
    }
    for step in ["claimed", "promoted"] {
        let f = fixture();
        let directory = f.directory.path();
        let root = directory.join("图库");
        let source = directory.join("输入.png");
        fs::write(&source, &f.provider.bytes).unwrap();
        drop(f.repo);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "ingest::publication::tests::process_exit_at_each_publication_boundary_recovers_exactly_once"])
            .current_dir(directory)
            .env(CHILD, step)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(91));
        let mut repo = SqliteCatalog::open(&directory.join("catalog.sqlite3")).unwrap();
        assert!(repo.list_media().unwrap().is_empty());
        let stage = staged(&root, &pending(&repo));
        assert_eq!(stage.exists(), step == "claimed");
        let target = root.join("originals").join(&f.post.md5);
        assert_eq!(target.exists(), step == "promoted");
        for _ in 0..2 {
            repo.recover_imports().unwrap();
            repo.recover_import_tags().unwrap();
        }
        assert!(!stage.exists());
        assert_eq!(repo.list_media().unwrap().len(), 1);
        let media = repo.list_media().unwrap().remove(0);
        assert_eq!(fs::read(&media.path).unwrap(), f.provider.bytes);
        assert_eq!(fs::read(source).unwrap(), f.provider.bytes);
        let collections = repo.list().unwrap();
        assert_eq!(collections.len(), 2);
        let artist = collections
            .iter()
            .find(|c| c.name == "illustrator")
            .unwrap();
        assert_eq!(media.collections, [f.collection, artist.id].into());
        assert_eq!(repo.list_artifacts().unwrap().len(), 1);
        assert_eq!(
            repo.connection
                .query_row("SELECT count(*) FROM import_journal", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            repo.connection
                .query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
    }
}

fn blocked_import(after_rename: bool) -> (Fixture, PathBuf, PathBuf) {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let reject = if after_rename {
        "INSERT ON media"
    } else {
        "DELETE ON import_journal"
    };
    f.repo.connection.execute_batch(&format!(
        "CREATE TEMP TRIGGER fail_once BEFORE {reject} BEGIN SELECT RAISE(ABORT,'test interruption'); END;"
    )).unwrap();
    assert!(f
        .repo
        .import(
            &f.post,
            &root,
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider
        )
        .is_err());
    f.repo
        .connection
        .execute_batch("DROP TRIGGER fail_once")
        .unwrap();
    let stage = staged(&root, &pending(&f.repo));
    let target = root.join("originals").join(&f.post.md5);
    assert_eq!(stage.exists(), !after_rename);
    assert_eq!(target.exists(), after_rename);
    (f, stage, target)
}

#[test]
fn unknown_intent_blocks_recovery_before_any_publication_or_new_import() {
    let (mut f, stage, target) = blocked_import(false);
    let root = target.parent().unwrap().parent().unwrap();
    let token = pending(&f.repo);
    let stage_bytes = fs::read(stage.join("original.png")).unwrap();
    let external = f.directory.path().join("different outside.png");
    image::RgbImage::from_pixel(96, 80, image::Rgb([29, 2, 4]))
        .save(&external)
        .unwrap();
    let external_bytes = fs::read(&external).unwrap();
    let spec = LocalImportSpec {
        path: external.clone(),
        collection_id: f.collection,
        minimum_short_side: 1,
        flatten_transparency: false,
        keep: true,
        artist: String::new(),
        character: String::new(),
        general_tags: String::new(),
        rating: "g".into(),
    };
    let future_key = "ff".repeat(16);
    assert!(
        future_key > f.post.md5,
        "fixture must visit the known journal first"
    );
    let future_payload = r#"{"PublishLocalPngV9":{"intentionally_unreadable_by_v7":true}}"#;
    f.repo
        .connection
        .execute(
            "INSERT INTO import_journal(md5,metadata) VALUES(?1,?2)",
            params![future_key, future_payload],
        )
        .unwrap();
    let pending_tokens = |db: &SqliteCatalog| {
        let mut q = db
            .connection
            .prepare("SELECT metadata FROM import_journal ORDER BY md5")
            .unwrap();
        q.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let snapshot = |dir: &Path| {
        let mut entries = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<Vec<_>>();
        entries.sort();
        entries
    };
    let before = snapshot(root);
    let reader =
        SqliteCatalog::connect_existing(&f.directory.path().join("catalog.sqlite3"), true).unwrap();
    assert!(reader.list_media().unwrap().is_empty());
    drop(reader);
    // A legacy repair/default import must not run before classifying *all*
    // intents: this unknown token might claim a directory we otherwise write.
    assert!(f.repo.recover_imports_report().is_err());
    assert!(stage.is_dir() && !target.exists());
    assert!(f.repo.list_media().unwrap().is_empty());
    assert_eq!(
        pending_tokens(&f.repo),
        vec![token, future_payload.to_owned()]
    );
    assert_eq!(fs::read(stage.join("original.png")).unwrap(), stage_bytes);

    assert!(f.repo.import_local_file(root, &spec).is_err());
    assert_eq!(snapshot(root), before);
    assert_eq!(fs::read(&external).unwrap(), external_bytes);
    assert!(f.repo.list_media().unwrap().is_empty());
    assert!(!target.exists());
}

#[test]
fn unknown_intent_appearing_at_claim_leaves_a_recoverable_stage_without_promotion() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    // Commit an unknown second row immediately after the normal journal is
    // inserted. This exercises the real final transaction guard, not just
    // the earlier import preflight or the recovery scan.
    f.repo
        .connection
        .execute_batch(
            r#"CREATE TEMP TRIGGER insert_future_intent AFTER INSERT ON import_journal
           BEGIN
               INSERT INTO import_journal VALUES('ffffffffffffffffffffffffffffffff',
                   '{"PublishLocalPngV9":{"intent":"new-format"}}');
           END;"#,
        )
        .unwrap();
    assert!(f
        .repo
        .import(
            &f.post,
            &root,
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider,
        )
        .is_err());
    assert!(f.repo.list_media().unwrap().is_empty());
    assert!(!root.join("originals").join(&f.post.md5).exists());
    let known: String = f
        .repo
        .connection
        .query_row(
            "SELECT metadata FROM import_journal WHERE md5=?1",
            [&f.post.md5],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        fs::read(staged(&root, &known).join("original.png")).unwrap(),
        f.provider.bytes
    );
    assert_eq!(
        f.repo
            .connection
            .query_row("SELECT count(*) FROM import_journal", [], |r| r
                .get::<_, u32>(0))
            .unwrap(),
        2
    );
    assert!(f.repo.recover_imports_report().is_err());
    assert!(!root.join("originals").join(&f.post.md5).exists());
}

#[test]
fn ambiguous_legacy_tokens_before_a_valid_stage_block_the_whole_recovery() {
    let (mut f, stage, target) = blocked_import(false);
    let known = pending(&f.repo);
    let Journal::PublishV1 { mut media, .. } = serde_json::from_str(&known).unwrap();
    let earlier_key = "00".repeat(16);
    assert!(earlier_key < f.post.md5);
    let earlier = target.parent().unwrap().join(&earlier_key);
    media.post.md5.clone_from(&earlier_key);
    media.path = earlier.join("original.png");
    media.thumbnail = earlier.join("preview.png");
    let legacy = serde_json::to_value(&media).unwrap();
    let mut future_root = legacy.clone();
    future_root["schema_epoch"] = serde_json::json!(8);
    let mut future_post = legacy.clone();
    future_post["post"]["file_state_v2"] = serde_json::json!({"temporary": true});
    let duplicate = format!(
        "{{\"sha256\":{},{}",
        serde_json::to_string(&media.sha256).unwrap(),
        &serde_json::to_string(&legacy).unwrap()[1..],
    );
    assert!(
        serde_json::from_str::<Value>(&duplicate).is_ok(),
        "fixture is valid JSON"
    );
    assert!(
        serde_json::from_str::<StoredMedia>(&duplicate).is_err(),
        "legacy typed reader must reject the duplicate key"
    );
    for bad in [future_root.to_string(), future_post.to_string(), duplicate] {
        f.repo
            .connection
            .execute(
                "INSERT OR REPLACE INTO import_journal(md5,metadata) VALUES(?1,?2)",
                params![earlier_key, bad],
            )
            .unwrap();
        assert!(
            f.repo.recover_imports_report().is_err(),
            "ambiguous token accepted"
        );
        assert!(stage.is_dir() && !target.exists() && !earlier.exists());
        assert!(f.repo.list_media().unwrap().is_empty());
        let get = |id: &str| -> String {
            f.repo
                .connection
                .query_row(
                    "SELECT metadata FROM import_journal WHERE md5=?1",
                    [id],
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert_eq!(get(&earlier_key), bad);
        assert_eq!(get(&f.post.md5), known);
    }
}

#[test]
fn v7_reader_refuses_a_future_catalog_with_pending_overwrite_without_replay() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    f.repo
        .import(
            &f.post,
            &root,
            f.collection,
            1,
            &AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    let media = f.repo.list_media().unwrap().remove(0);
    let replacement = f.directory.path().join("replacement.png");
    image::RgbImage::from_pixel(96, 64, image::Rgb([29, 2, 4]))
        .save(&replacement)
        .unwrap();
    fs::remove_file(&media.thumbnail).unwrap();
    fs::create_dir(&media.thumbnail).unwrap();
    assert!(f
        .repo
        .overwrite_media_from_file(media.id, &media.sha256, &replacement, 1, false)
        .is_err());
    fs::remove_dir(&media.thumbnail).unwrap();
    let before = fs::read(&media.path).unwrap();
    let db_path = f.directory.path().join("catalog.sqlite3");
    let future = 8_i64;
    f.repo
        .connection
        .pragma_update(None, "user_version", future)
        .unwrap();
    drop(f.repo);
    for result in [
        SqliteCatalog::open(&db_path),
        SqliteCatalog::connect_existing(&db_path, false),
        SqliteCatalog::connect_existing_metadata(&db_path, false),
        SqliteCatalog::connect_existing_metadata(&db_path, true),
    ] {
        assert!(matches!(result, Err(bdm_ports::CatalogError::Schema)));
        assert!(!media.thumbnail.exists());
        assert_eq!(fs::read(&media.path).unwrap(), before);
    }
    let raw = rusqlite::Connection::open(&db_path).unwrap();
    assert_eq!(
        raw.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        future
    );
    assert_eq!(
        raw.query_row("SELECT count(*) FROM overwrite_journal", [], |r| r
            .get::<_, u32>(0))
            .unwrap(),
        1
    );
    // Prove the journal was genuine: the isolated original v7 reader will
    // apply the missing thumbnail once allowed, not merely fail on bad media.
    raw.pragma_update(None, "user_version", 7_i64).unwrap();
    drop(raw);
    drop(SqliteCatalog::connect_existing(&db_path, false).unwrap());
    assert!(media.thumbnail.is_file());
}

#[test]
fn database_error_after_rename_preserves_the_complete_download_and_source() {
    let (mut f, _, target) = blocked_import(true);
    assert!(f.repo.list_media().unwrap().is_empty());
    for _ in 0..2 {
        f.repo.recover_imports().unwrap();
        assert!(f.repo.has_source(&f.post, f.collection).unwrap());
    }
    assert_eq!(f.provider.calls.get(), 1);
    assert_eq!(f.repo.list_media().unwrap().len(), 1);
    assert_eq!(
        fs::read(target.join("original.png")).unwrap(),
        f.provider.bytes
    );
}

#[test]
fn stale_receipt_cannot_publish_or_retire_another_intent() {
    let (mut f, stage, target) = blocked_import(false);
    let old = pending(&f.repo);
    f.repo
        .connection
        .execute("UPDATE import_journal SET metadata=metadata || ' '", [])
        .unwrap();
    assert_eq!(
        f.repo.replay_import(&f.post.md5, &old),
        Err(IngestError::Integrity)
    );
    assert_eq!(pending(&f.repo), old + " ");
    assert!(!target.exists() && stage.exists());
    assert!(f.repo.list_media().unwrap().is_empty());
    f.repo.recover_imports().unwrap();
    assert!(target.exists() && !stage.exists());
}

#[test]
fn existing_destination_including_empty_directory_is_never_replaced() {
    let (mut f, stage, target) = blocked_import(false);
    fs::create_dir(&target).unwrap();
    assert!(promote(&stage, &target).is_err());
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    fs::write(target.join("original.txt"), "manual edit").unwrap();
    assert_eq!(f.repo.recover_imports(), Err(IngestError::Integrity));
    assert_eq!(
        fs::read_to_string(target.join("original.txt")).unwrap(),
        "manual edit"
    );
    assert_eq!(
        fs::read(stage.join("original.png")).unwrap(),
        f.provider.bytes
    );
    assert!(f.repo.list_media().unwrap().is_empty());
}

#[test]
fn changed_package_and_offline_volume_are_held_without_overwriting() {
    for after_rename in [false, true] {
        let (mut f, stage, target) = blocked_import(after_rename);
        let token = pending(&f.repo);
        let path = if after_rename { target } else { stage };
        for name in [
            "original.png",
            "original.raw_tags.txt",
            "preview.png",
            "original.tags.txt",
            "original.txt",
        ] {
            let file = path.join(name);
            let before = fs::read(&file).unwrap();
            fs::write(&file, b"manual edit").unwrap();
            assert_eq!(f.repo.recover_imports(), Err(IngestError::Integrity));
            assert_eq!(pending(&f.repo), token);
            assert!(f.repo.list_media().unwrap().is_empty());
            assert_eq!(fs::read(&file).unwrap(), b"manual edit");
            fs::write(file, before).unwrap();
        }
        let root = f.directory.path().join("library");
        let offline = f.directory.path().join("offline");
        fs::rename(&root, &offline).unwrap();
        assert_eq!(f.repo.recover_imports(), Err(IngestError::Integrity));
        assert_eq!(pending(&f.repo), token);
        fs::rename(offline, root).unwrap();
        f.repo.recover_imports().unwrap();
        assert_eq!(f.repo.list_media().unwrap().len(), 1);
    }
}

#[cfg(unix)]
#[test]
fn replaced_stage_or_hardlinked_sidecar_is_not_promoted() {
    let (mut f, stage, target) = blocked_import(false);
    let saved = f.directory.path().join("saved");
    fs::rename(&stage, &saved).unwrap();
    std::os::unix::fs::symlink(&saved, &stage).unwrap();
    assert_eq!(f.repo.recover_imports(), Err(IngestError::Integrity));
    fs::remove_file(&stage).unwrap();
    fs::rename(&saved, &stage).unwrap();
    let linked = f.directory.path().join("user-file");
    fs::hard_link(stage.join("original.txt"), &linked).unwrap();
    assert_eq!(f.repo.recover_imports(), Err(IngestError::Integrity));
    assert!(!target.exists());
    assert_eq!(fs::read(linked).unwrap(), b"");
}
#[test]
fn legacy_normalized_import_holds_unverified_original_and_recovers_verified_archive() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let source = f.directory.path().join("transparent.png");
    image::RgbaImage::from_pixel(32, 32, image::Rgba([100, 40, 20, 127]))
        .save(&source)
        .unwrap();
    let source_bytes = fs::read(&source).unwrap();
    let md5 = format!("{:x}", md5::Md5::digest(&source_bytes));
    let spec = LocalImportSpec {
        path: source.clone(),
        collection_id: f.collection,
        minimum_short_side: 1,
        flatten_transparency: true,
        keep: true,
        artist: "illustrator".into(),
        character: "character".into(),
        general_tags: "legacy".into(),
        rating: "g".into(),
    };
    f.repo.connection.execute_batch(
        "CREATE TEMP TRIGGER reject_legacy BEFORE INSERT ON media BEGIN SELECT RAISE(ABORT,'test'); END;"
    ).unwrap();
    assert!(f.repo.import_local_file(&root, &spec).is_err());
    f.repo
        .connection
        .execute_batch("DROP TRIGGER reject_legacy")
        .unwrap();
    let Journal::PublishV1 { mut media, .. } = serde_json::from_str(&pending(&f.repo)).unwrap();
    let archive = media.path.with_file_name("downloaded-original.png");
    let derived_bytes = fs::read(&media.path).unwrap();
    assert_ne!(derived_bytes, source_bytes);
    assert_eq!(fs::read(&archive).unwrap(), source_bytes);

    let set_legacy = |repo: &SqliteCatalog, value: &StoredMedia| {
        let token = serde_json::to_string(value).unwrap();
        repo.connection
            .execute(
                "UPDATE import_journal SET metadata=?1 WHERE md5=?2",
                rusqlite::params![token, md5],
            )
            .unwrap();
        token
    };
    let expect_held = |repo: &mut SqliteCatalog, token: &str| {
        assert_eq!(repo.recover_imports(), Err(IngestError::Integrity));
        assert_eq!(pending(repo), token);
        assert!(repo.list_media().unwrap().is_empty());
    };
    let token = set_legacy(&f.repo, &media);

    // Even a valid, same-sized derivative is not the exact source file.
    fs::write(&archive, &derived_bytes).unwrap();
    expect_held(&mut f.repo, &token);
    assert_eq!(fs::read(&archive).unwrap(), derived_bytes);

    fs::remove_file(&archive).unwrap();
    expect_held(&mut f.repo, &token);

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&source, &archive).unwrap();
        expect_held(&mut f.repo, &token);
        fs::remove_file(&archive).unwrap();
    }

    // A legacy row lacking the source fingerprint cannot assert that the
    // derivative or an archive of uncertain provenance is the original.
    let actual_source_sha = std::mem::take(&mut media.source_sha256);
    let no_source_hash = set_legacy(&f.repo, &media);
    expect_held(&mut f.repo, &no_source_hash);
    fs::write(&archive, &source_bytes).unwrap();
    expect_held(&mut f.repo, &no_source_hash);

    media.source_sha256 = actual_source_sha;
    set_legacy(&f.repo, &media);
    for _ in 0..2 {
        f.repo.recover_imports().unwrap();
    }
    let saved = f.repo.list_media().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].source_sha256, media.source_sha256);
    assert_eq!(saved[0].sha256, media.sha256);
    assert_eq!(fs::read(archive).unwrap(), source_bytes);
    assert_eq!(fs::read(source).unwrap(), source_bytes);
    assert_eq!(fs::read(&saved[0].path).unwrap(), derived_bytes);
}

#[test]
fn legacy_unmodified_import_without_source_sha_recovers_by_source_md5_and_working_sha() {
    let (mut f, _, target) = blocked_import(true);
    let Journal::PublishV1 { mut media, .. } = serde_json::from_str(&pending(&f.repo)).unwrap();
    media.source_sha256.clear();
    let mut legacy = serde_json::to_value(&media).unwrap();
    for key in [
        "source_sha256",
        "artist_scope",
        "minimum_short_side",
        "flatten_transparency",
        "edit",
    ] {
        legacy.as_object_mut().unwrap().remove(key);
    }
    legacy["post"].as_object_mut().unwrap().remove("provider");
    legacy["character_override"] = serde_json::json!({"keep_bases": [], "drop_bases": []});
    f.repo
        .connection
        .execute(
            "UPDATE import_journal SET metadata=?1 WHERE md5=?2",
            rusqlite::params![legacy.to_string(), media.post.md5],
        )
        .unwrap();
    f.repo.recover_imports().unwrap();
    let saved = f.repo.list_media().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].sha256, media.sha256);
    assert_eq!(
        fs::read(target.join("original.png")).unwrap(),
        f.provider.bytes
    );
}

#[cfg(windows)]
#[test]
fn windows_publication_supports_verbatim_unicode_paths_and_rejects_embedded_nul() {
    use std::{
        ffi::OsString,
        os::windows::ffi::{OsStrExt, OsStringExt},
    };

    let tmp = tempfile::tempdir().unwrap();
    let mut parent = tmp.path().to_owned();
    while parent.as_os_str().encode_wide().count() < 300 {
        parent.push("较长的同卷图库目录-0123456789");
    }
    fs::create_dir_all(&parent).unwrap();
    let staging = parent.join("暂存");
    let final_dir = parent.join("已发布");
    fs::create_dir(&staging).unwrap();
    fs::write(staging.join("原图.png"), b"fixture").unwrap();

    let nul_leaf = OsString::from_wide(&[b'x' as u16, 0, b'y' as u16]);
    let malformed = parent.join(nul_leaf);
    let error = bdm_windows_fs::rename_directory_noreplace(&staging, &malformed).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(!parent.join("x").exists());
    assert_eq!(fs::read(staging.join("原图.png")).unwrap(), b"fixture");

    let verbatim_parent = parent.canonicalize().unwrap();
    promote(
        &verbatim_parent.join("暂存"),
        &verbatim_parent.join("已发布"),
    )
    .unwrap();
    assert!(!staging.exists());
    assert_eq!(fs::read(final_dir.join("原图.png")).unwrap(), b"fixture");
}
