//! Real catalog operations on disposable synthetic files. A pathname is not
//! sufficient proof of ownership after another program changes the library.
use super::*;
use std::collections::BTreeSet;

const OUTSIDE: &[u8] = b"externally replaced; must survive";

#[test]
fn format_change_does_not_claim_an_occupied_path() {
    let mut f = imported();
    let m = f.repo.list_media().unwrap().remove(0);
    let incoming = f.directory.path().join("replacement.jpg");
    image::RgbImage::new(96, 64).save(&incoming).unwrap();
    let occupied = m.path.with_extension("jpg");
    fs::write(&occupied, OUTSIDE).unwrap();
    assert!(f
        .repo
        .overwrite_media_from_file(m.id, &m.sha256, &incoming, 1, false)
        .is_err());
    assert_eq!(fs::read(occupied).unwrap(), OUTSIDE);
    assert_eq!(hash(&m.path).unwrap(), m.sha256);
    assert_eq!(f.repo.media_by_id(m.id).unwrap().unwrap(), m);
}

fn interrupted_replacement(extension: &str, replace_previous: bool) {
    let mut f = imported();
    let m = f.repo.list_media().unwrap().remove(0);
    let incoming = f.directory.path().join(format!("replacement.{extension}"));
    image::RgbImage::new(96, 64).save(&incoming).unwrap();
    // Commit the overwrite intent; fail after image promotion, before cleanup.
    fs::remove_file(&m.thumbnail).unwrap();
    fs::create_dir(&m.thumbnail).unwrap();
    assert!(f
        .repo
        .overwrite_media_from_file(m.id, &m.sha256, &incoming, 1, false)
        .is_err());
    fs::remove_dir(&m.thumbnail).unwrap();
    let saved = f.repo.media_by_id(m.id).unwrap().unwrap();
    assert_eq!(hash(&saved.path).unwrap(), hash(&incoming).unwrap());
    let occupied = if replace_previous {
        &m.path
    } else {
        &saved.path
    };
    fs::write(occupied, OUTSIDE).unwrap();
    assert!(f.repo.recover_repairs().is_err());
    assert_eq!(fs::read(occupied).unwrap(), OUTSIDE);
    assert!(!saved.thumbnail.exists());
    // After an operator moves the unrelated file aside, retry only the
    // original intent. The trusted input no longer needs to be on disk.
    fs::rename(occupied, f.directory.path().join("recovered")).unwrap();
    fs::remove_file(incoming).unwrap();
    f.repo.recover_repairs().unwrap();
    assert_eq!(hash(&saved.path).unwrap(), saved.sha256);
    assert!(saved.thumbnail.is_file());
}

#[test]
fn replay_does_not_overwrite_a_replaced_working_image() {
    interrupted_replacement("png", false);
}

#[test]
fn replay_does_not_adopt_a_replaced_destination() {
    interrupted_replacement("jpg", false);
}

#[test]
fn replay_does_not_remove_a_replaced_predecessor() {
    interrupted_replacement("jpg", true);
}

fn archive(m: &StoredMedia) -> &Path {
    &m.edit
        .as_ref()
        .unwrap()
        .source_archive
        .as_ref()
        .unwrap()
        .path
}

#[test]
fn commit_edit_rejects_a_changed_source_archive_before_updating_sqlite() {
    let mut f = imported();
    let m = f.repo.list_media().unwrap().remove(0);
    let edited = f.repo.commit_repair(m.id, &synthetic(&m)).unwrap();
    fs::write(archive(&edited), OUTSIDE).unwrap();
    assert!(f
        .repo
        .commit_current_edit_overwrite(m.id, &edited.sha256)
        .is_err());
    assert_eq!(fs::read(archive(&edited)).unwrap(), OUTSIDE);
    assert_eq!(f.repo.media_by_id(m.id).unwrap().unwrap(), edited);
}

#[test]
fn replay_does_not_discard_a_changed_download_archive() {
    let mut f = imported();
    let m = f.repo.list_media().unwrap().remove(0);
    let backup = m.path.with_file_name("downloaded-original.png");
    fs::copy(&m.path, &backup).unwrap();
    fs::remove_file(&m.thumbnail).unwrap();
    fs::create_dir(&m.thumbnail).unwrap();
    assert!(f
        .repo
        .commit_current_edit_overwrite(m.id, &m.sha256)
        .is_err());
    fs::remove_dir(&m.thumbnail).unwrap();
    fs::write(&backup, OUTSIDE).unwrap();
    assert!(f.repo.recover_repairs().is_err());
    assert_eq!(fs::read(&backup).unwrap(), OUTSIDE);
    assert_eq!(hash(&m.path).unwrap(), m.sha256);
}

fn reject_delete(choose: impl FnOnce(&StoredMedia) -> PathBuf, edited: bool) {
    let mut f = imported();
    let mut m = f.repo.list_media().unwrap().remove(0);
    if edited {
        m = f.repo.commit_repair(m.id, &synthetic(&m)).unwrap();
    }
    let path = choose(&m);
    fs::write(&path, OUTSIDE).unwrap();
    assert!(f
        .repo
        .delete_media(&BTreeSet::from([m.id]), None, "synthetic deletion")
        .is_err());
    assert_eq!(fs::read(&path).unwrap(), OUTSIDE);
    assert_eq!(hash(&m.path).unwrap(), m.sha256);
    assert_eq!(f.repo.media_by_id(m.id).unwrap().unwrap(), m);
    assert!(f.repo.held_deletion_ids().unwrap().is_empty());
}

#[test]
fn delete_rejects_changed_raw_tags() {
    reject_delete(|m| m.path.with_extension("raw_tags.txt"), false);
}

#[test]
fn delete_rejects_changed_download() {
    reject_delete(|m| m.path.with_file_name("downloaded-original.png"), false);
}

#[test]
fn delete_rejects_changed_preserved_source() {
    reject_delete(|m| archive(m).to_owned(), true);
}

#[test]
fn a17_replaced_working_png_survives_restore() {
    let mut f = imported();
    let m = f.repo.list_media().unwrap().remove(0);
    let edited = f.repo.commit_repair(m.id, &synthetic(&m)).unwrap();
    fs::write(&edited.path, OUTSIDE).unwrap();
    let result = f.repo.restore_downloaded_original(m.id);
    assert!(
        fs::read(&edited.path).unwrap() == OUTSIDE && result.is_err(),
        "BDM restore overwrote an unrecognized working file, success={}",
        result.is_ok()
    );
}

#[test]
fn a17_replaced_working_png_survives_redownload() {
    let mut f = imported();
    let m = f.repo.list_media().unwrap().remove(0);
    fs::write(&m.path, OUTSIDE).unwrap();
    let result = f
        .repo
        .redownload_original(m.id, &f.provider, &AtomicBool::new(false));
    assert!(
        fs::read(&m.path).unwrap() == OUTSIDE && result.is_err(),
        "BDM redownload overwrote an unrecognized working file, success={}",
        result.is_ok()
    );
}

#[test]
fn a17_restore_thumbnail_failure_can_recover_or_retains_consistency() {
    let mut f = imported();
    let m = f.repo.list_media().unwrap().remove(0);
    let edited = f.repo.commit_repair(m.id, &synthetic(&m)).unwrap();
    fs::remove_file(&edited.thumbnail).unwrap();
    fs::create_dir(&edited.thumbnail).unwrap();
    assert!(f.repo.restore_downloaded_original(m.id).is_err());
    fs::remove_dir(&edited.thumbnail).unwrap();
    f.repo.recover_repairs().unwrap();
    let current = f.repo.media_by_id(m.id).unwrap().unwrap();
    assert_eq!(
        hash(&current.path).unwrap(),
        current.sha256,
        "BDM restore left unrecoverable metadata/file divergence after thumbnail failure"
    );
}

#[test]
fn a17_unknown_legacy_undo_survives_commit() {
    let mut f = imported();
    let m = f.repo.list_media().unwrap().remove(0);
    let edited = f.repo.commit_repair(m.id, &synthetic(&m)).unwrap();
    let undo = edited.path.with_file_name(".edit-source");
    fs::write(&undo, OUTSIDE).unwrap();
    let result = f.repo.commit_current_edit_overwrite(m.id, &edited.sha256);
    assert!(
        fs::read(&undo).ok().as_deref() == Some(OUTSIDE) && result.is_err(),
        "BDM removed an unrecognized legacy archive, success={}",
        result.is_ok()
    );
}

#[test]
fn interrupted_normalized_redownload_recovers_both_original_and_working_image() {
    let mut f = crate::workflow_tests::fixture();
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(800, 800, image::Rgba([12, 34, 56, 120]))
        .write_to(&mut bytes, ImageFormat::Png)
        .unwrap();
    f.provider.bytes = bytes.into_inner();
    f.post.file_size = f.provider.bytes.len() as u64;
    f.post.md5 = format!("{:x}", md5::Md5::digest(&f.provider.bytes));
    let cancel = AtomicBool::new(false);
    f.repo
        .import(
            &f.post,
            &f.directory.path().join("library"),
            f.collection,
            800,
            &cancel,
            &f.provider,
        )
        .unwrap();
    let m = f.repo.list_media().unwrap().remove(0);
    let expected = fs::read(&m.path).unwrap();
    assert_ne!(expected, f.provider.bytes);
    let edited = f.repo.commit_repair(m.id, &synthetic(&m)).unwrap();
    let downloaded = edited.path.with_file_name("downloaded-original.png");
    fs::remove_file(&downloaded).unwrap(); // explicit redownload repairs a missing archive
    fs::remove_file(&edited.thumbnail).unwrap();
    fs::create_dir(&edited.thumbnail).unwrap();
    assert!(f
        .repo
        .redownload_original(m.id, &f.provider, &cancel)
        .is_err());
    fs::remove_dir(&edited.thumbnail).unwrap();
    drop(f.repo);
    let db = f.directory.path().join("catalog.sqlite3");
    let opened = SqliteCatalog::open(&db).unwrap();
    assert_eq!(opened.media_by_id(m.id).unwrap().unwrap(), m);
    assert_eq!(fs::read(&downloaded).unwrap(), f.provider.bytes);
    assert_eq!(fs::read(&m.path).unwrap(), expected);
    assert!(m.thumbnail.is_file());
}

#[test]
fn rejected_restore_transaction_preserves_working_bytes_and_undo() {
    let mut f = imported();
    let m = f.repo.list_media().unwrap().remove(0);
    let edited = f.repo.commit_repair(m.id, &synthetic(&m)).unwrap();
    let undo = edited.path.with_file_name(".edit-source");
    fs::copy(archive(&edited), &undo).unwrap();
    let before = fs::read(&undo).unwrap();
    f.repo
        .connection
        .execute_batch(
            "CREATE TEMP TRIGGER abort_restore BEFORE INSERT ON audit_log
         WHEN NEW.action='edit_restore' BEGIN SELECT RAISE(ABORT,'stop'); END;",
        )
        .unwrap();
    assert!(f.repo.restore_downloaded_original(m.id).is_err());
    assert_eq!(f.repo.media_by_id(m.id).unwrap().unwrap(), edited);
    assert_eq!(hash(&edited.path).unwrap(), edited.sha256);
    assert_eq!(fs::read(undo).unwrap(), before);
}
