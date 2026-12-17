//! Synthetic catalogs only. Exercise the actual writer and startup recovery paths.
use super::*;
use crate::workflow_tests::Fixture;
use std::collections::{BTreeMap, BTreeSet};

fn interrupted(f: &mut Fixture, media: &StoredMedia) {
    f.repo
        .connection
        .execute_batch(
            "CREATE TEMP TRIGGER fail_delete BEFORE DELETE ON media
         BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
        )
        .unwrap();
    let ids = BTreeSet::from([media.id]);
    assert!(f
        .repo
        .delete_media(&ids, None, "synthetic interrupted deletion")
        .is_err());
    f.repo
        .connection
        .execute_batch("DROP TRIGGER fail_delete")
        .unwrap();
    assert_eq!(f.repo.held_deletion_ids().unwrap(), vec![media.id]);
}

fn files(m: &StoredMedia) -> BTreeMap<PathBuf, String> {
    fs::read_dir(m.path.parent().unwrap())
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let digest = hash(&path).unwrap();
            (path, digest)
        })
        .collect()
}

fn check_edit(
    blocked: impl FnOnce(&mut Fixture, &StoredMedia) -> Result<StoredMedia, IngestError>,
) {
    let mut f = imported();
    let original = f.repo.list_media().unwrap().remove(0);
    f.repo
        .write_artifact(
            &original,
            "caption",
            "human description",
            "fixture",
            "complete",
        )
        .unwrap();
    f.repo.review_artifact(original.id, "caption").unwrap();
    let edited = f
        .repo
        .commit_repair(original.id, &synthetic(&original))
        .unwrap();
    let before = files(&edited);
    let annotations = serde_json::to_value(f.repo.list_artifacts().unwrap()).unwrap();
    interrupted(&mut f, &edited);
    let mut second = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
    second.recover_deletions().unwrap();
    let result = blocked(&mut f, &edited);
    let current = second.media_by_id(edited.id).unwrap().unwrap();
    let unchanged = current == edited && files(&edited) == before;
    assert!(
        result.is_err() && unchanged,
        "accepted={}, unchanged={unchanged}",
        result.is_ok()
    );
    assert_eq!(
        serde_json::to_value(second.list_artifacts().unwrap()).unwrap(),
        annotations
    );
    assert_eq!(
        f.provider.calls.get(),
        1,
        "held item must not be redownloaded"
    );
    assert_eq!(second.held_deletion_ids().unwrap(), vec![edited.id]);
    second
        .keep_interrupted_deletion(edited.id, &edited.sha256)
        .unwrap();
    assert_eq!(
        f.repo.restore_downloaded_original(edited.id).unwrap(),
        original
    );
}

#[test]
fn file_overwrite_is_blocked() {
    check_edit(|f, m| {
        let source = f.directory.path().join("different.png");
        image::RgbImage::new(96, 64).save(&source).unwrap();
        f.repo
            .overwrite_media_from_file(m.id, &m.sha256, &source, 1, false)
    });
}

#[test]
fn committing_current_edit_cannot_discard_archive() {
    check_edit(|f, m| f.repo.commit_current_edit_overwrite(m.id, &m.sha256));
}

#[test]
fn repair_and_crop_are_blocked() {
    check_edit(|f, m| {
        let p = crop_preview(
            m,
            CropRect {
                x: 1,
                y: 2,
                width: 320,
                height: 240,
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        f.repo.commit_repair(m.id, &p)
    });
}

#[test]
fn restore_is_blocked() {
    check_edit(|f, m| f.repo.restore_downloaded_original(m.id));
}

#[test]
fn redownload_is_blocked_before_transfer() {
    check_edit(|f, m| {
        f.repo
            .redownload_original(m.id, &f.provider, &AtomicBool::new(false))
    });
}

#[test]
fn staged_survivor_cannot_receive_other_images_text_or_links() {
    let mut f = imported();
    let keep = f.repo.list_media().unwrap().remove(0);
    interrupted(&mut f, &keep);
    f.post.id += 1;
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(800, 800)
        .write_to(&mut bytes, ImageFormat::Png)
        .unwrap();
    f.provider.bytes = bytes.into_inner();
    f.post.file_size = f.provider.bytes.len() as u64;
    f.post.md5 = format!("{:x}", md5::Md5::digest(&f.provider.bytes));
    f.repo
        .import(
            &f.post,
            &f.directory.path().join("library"),
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    let before = f.repo.list_media().unwrap();
    let other = before.iter().find(|m| m.id != keep.id).unwrap();
    let paths = files(other);
    let result = f.repo.delete_media(
        &BTreeSet::from([other.id]),
        Some(keep.id),
        "synthetic merge",
    );
    assert!(
        result.is_err(),
        "staged survivor received unrelated associations"
    );
    assert_eq!(f.repo.list_media().unwrap(), before);
    assert_eq!(files(other), paths);
    assert_eq!(f.repo.held_deletion_ids().unwrap(), vec![keep.id]);
}

fn legacy_hold(f: &Fixture, media: &StoredMedia) {
    // Historical double-intent starting point, not a valid new operation.
    f.repo
        .connection
        .execute(
            "INSERT INTO deletion_journal VALUES(?1, ?2)",
            params![media.id, serde_json::to_string(media).unwrap()],
        )
        .unwrap();
}

#[test]
fn restart_does_not_replay_a_conflicting_repair() {
    let mut f = imported();
    let m = f.repo.list_media().unwrap().remove(0);
    f.repo
        .connection
        .execute_batch(
            "CREATE TEMP TRIGGER interrupt_repair BEFORE UPDATE OF metadata ON media
         BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
        )
        .unwrap();
    assert!(f.repo.commit_repair(m.id, &synthetic(&m)).is_err());
    legacy_hold(&f, &m);
    let before = files(&m);
    let mut repo = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
    repo.recover_desktop_repairs().unwrap();
    repo.recover_deletions().unwrap();
    repo.recover_desktop_repairs().unwrap();
    assert_eq!(repo.media_by_id(m.id).unwrap().unwrap(), m);
    assert_eq!(files(&m), before);
    assert_eq!(repo.held_deletion_ids().unwrap(), vec![m.id]);
    assert!(repo.keep_interrupted_deletion(m.id, &m.sha256).is_err());
}

#[test]
fn restart_does_not_discard_archive_for_conflicting_overwrite() {
    let mut f = imported();
    let m = f.repo.list_media().unwrap().remove(0);
    let archive = m.path.with_file_name("downloaded-original.png");
    fs::copy(&m.path, &archive).unwrap();
    fs::remove_file(&m.thumbnail).unwrap();
    fs::create_dir(&m.thumbnail).unwrap();
    assert!(f
        .repo
        .commit_current_edit_overwrite(m.id, &m.sha256)
        .is_err());
    fs::remove_dir(&m.thumbnail).unwrap();
    legacy_hold(&f, &m);
    let mut repo = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
    repo.recover_deletions().unwrap();
    assert_eq!(hash(&archive).unwrap(), m.sha256);
    assert!(!m.thumbnail.exists());
    assert!(repo.keep_interrupted_deletion(m.id, &m.sha256).is_err());
    assert_eq!(repo.held_deletion_ids().unwrap(), vec![m.id]);
}
