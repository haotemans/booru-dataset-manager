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
