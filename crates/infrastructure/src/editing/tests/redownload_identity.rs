// Real catalog, filesystem and restore entry point; no provider network access.
use super::*;

fn record(repo: &SqliteCatalog, media: &StoredMedia) {
    repo.connection
        .execute(
            "UPDATE media SET metadata=?1 WHERE id=?2",
            params![serde_json::to_string(media).unwrap(), media.id],
        )
        .unwrap();
}

fn restores(repo: &SqliteCatalog) -> usize {
    repo.connection
        .query_row(
            "SELECT count(*) FROM audit_log WHERE action='original_redownload'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn redownload_matching_md5_cannot_replace_a_different_pinned_sha256() {
    let mut f = imported();
    let mut m = f.repo.list_media().unwrap().remove(0);
    let before = fs::read(&m.path).unwrap();
    let thumb = fs::read(&m.thumbnail).unwrap();
    // A previously recorded SHA disagrees with the downloaded bytes even
    // though source size, MD5, dimensions and the decoder all accept them.
    m.source_sha256 = "ab".repeat(32);
    record(&f.repo, &m);
    assert!(matches!(
        f.repo
            .redownload_original(m.id, &f.provider, &AtomicBool::new(false)),
        Err(IngestError::Integrity)
    ));
    assert_eq!(f.repo.media_by_id(m.id).unwrap(), Some(m.clone()));
    assert_eq!(fs::read(&m.path).unwrap(), before);
    assert_eq!(fs::read(&m.thumbnail).unwrap(), thumb);
    assert_eq!(restores(&f.repo), 0);
}

#[test]
fn redownload_legacy_edit_without_original_identity_remains_recoverable() {
    let mut f = imported();
    let m = f.repo.list_media().unwrap().remove(0);
    let mut edited = f.repo.commit_repair(m.id, &synthetic(&m)).unwrap();
    edited.source_sha256.clear();
    edited
        .edit
        .as_mut()
        .unwrap()
        .source_archive
        .as_mut()
        .unwrap()
        .downloaded_original = false;
    record(&f.repo, &edited);
    let calls = f.provider.calls.get();
    assert!(f
        .repo
        .redownload_original(m.id, &f.provider, &AtomicBool::new(false))
        .is_err());
    assert_eq!(f.provider.calls.get(), calls);
    assert_eq!(hash(&edited.path).unwrap(), edited.sha256);
    assert_eq!(f.repo.media_by_id(m.id).unwrap(), Some(edited));
    assert_eq!(restores(&f.repo), 0);
}

#[test]
fn redownload_oversize_source_is_rejected_before_provider_transfer() {
    let mut f = imported();
    let mut m = f.repo.list_media().unwrap().remove(0);
    m.post.file_size = (64 << 20) + 1;
    record(&f.repo, &m);
    let calls = f.provider.calls.get();
    assert!(matches!(
        f.repo
            .redownload_original(m.id, &f.provider, &AtomicBool::new(false)),
        Err(IngestError::InvalidMedia)
    ));
    assert_eq!(f.provider.calls.get(), calls);
    assert_eq!(hash(&m.path).unwrap(), m.sha256);
    assert_eq!(restores(&f.repo), 0);
}

#[test]
fn redownload_legacy_verified_original_still_restores() {
    let mut f = imported();
    let m = f.repo.list_media().unwrap().remove(0);
    let mut edited = f.repo.commit_repair(m.id, &synthetic(&m)).unwrap();
    edited.source_sha256.clear();
    record(&f.repo, &edited);
    let restored = f
        .repo
        .redownload_original(m.id, &f.provider, &AtomicBool::new(false))
        .unwrap();
    assert_eq!(restored.source_sha256, m.source_sha256);
    assert_eq!(fs::read(&restored.path).unwrap(), f.provider.bytes);
}

#[test]
fn redownload_stale_confirmation_does_not_contact_provider_or_undo_later_edit() {
    let mut f = imported();
    let shown = f.repo.list_media().unwrap().remove(0);
    let edited = f.repo.commit_repair(shown.id, &synthetic(&shown)).unwrap();
    let calls = f.provider.calls.get();
    assert!(matches!(
        f.repo.redownload_original_if_current(
            shown.id,
            &shown.sha256,
            &f.provider,
            &AtomicBool::new(false)
        ),
        Err(IngestError::StorageDetails(_))
    ));
    assert_eq!(f.provider.calls.get(), calls);
    assert_eq!(hash(&edited.path).unwrap(), edited.sha256);
    assert_eq!(f.repo.media_by_id(shown.id).unwrap(), Some(edited));
    assert_eq!(restores(&f.repo), 0);
}
