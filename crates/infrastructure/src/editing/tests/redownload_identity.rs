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

#[cfg(any(target_os = "linux", windows))]
struct PreviewSource<'a>(&'a crate::workflow_tests::Provider, Option<&'a dyn Fn()>);

#[cfg(any(target_os = "linux", windows))]
impl MediaProvider for PreviewSource<'_> {
    fn posts(
        &self,
        _: &str,
        _: Option<i64>,
    ) -> Result<Vec<bdm_domain::ingest::SourcePost>, IngestError> {
        panic!("preview must not list posts")
    }

    #[cfg(windows)]
    fn download(
        &self,
        _: &bdm_domain::ingest::SourcePost,
        _: &Path,
        _: &AtomicBool,
    ) -> Result<(), IngestError> {
        panic!("Windows must never offer a download pathname");
    }
    #[cfg(target_os = "linux")]
    fn download(
        &self,
        post: &bdm_domain::ingest::SourcePost,
        path: &Path,
        cancel: &AtomicBool,
    ) -> Result<(), IngestError> {
        self.0.download(post, path, cancel)?;
        if let Some(after_open) = self.1 {
            after_open();
        }
        Ok(())
    }

    fn open_preview_stream(
        &self,
        _: &bdm_domain::ingest::SourcePost,
        _: &AtomicBool,
    ) -> Result<Box<dyn std::io::Read + '_>, IngestError> {
        self.0.calls.set(self.0.calls.get() + 1);
        if let Some(after_open) = self.1 {
            after_open();
        }
        Ok(Box::new(self.0.bytes.as_slice()))
    }
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn pathless_preview_rejects_unavailable_adapter_and_oversize_before_transfer() {
    let f = imported();
    let mut m = f.repo.list_media().unwrap().remove(0);
    let calls = f.provider.calls.get();
    // Path-only adapter must not be retried through a temporary file.
    let cancel = AtomicBool::new(false);
    assert!(preview_stream::read(&m, &f.provider, &cancel).is_err());
    let source = PreviewSource(&f.provider, None);
    m.post.file_size = (64 << 20) + 1;
    assert!(matches!(
        preview_stream::read(&m, &source, &cancel),
        Err(IngestError::InvalidMedia)
    ));
    assert_eq!(f.provider.calls.get(), calls);
    m.post.file_size = f.provider.bytes.len() as u64;
    assert_eq!(
        preview_stream::read(&m, &source, &cancel).unwrap(),
        f.provider.bytes
    );
    assert_eq!(f.provider.calls.get(), calls + 1);
}

#[cfg(any(target_os = "linux", windows))]
#[test]
fn source_preview_rejects_changed_identity_before_transfer_and_changed_bytes_after() {
    let mut f = imported();
    let shown = f.repo.list_media().unwrap().remove(0);
    let edited = f.repo.commit_repair(shown.id, &synthetic(&shown)).unwrap();
    let mut stale = edited.clone();
    stale.post.id += 1;
    let ro =
        SqliteCatalog::connect_existing(&f.directory.path().join("catalog.sqlite3"), true).unwrap();
    let cancel = AtomicBool::new(false);
    let calls = f.provider.calls.get();
    assert!(ro
        .preview_source_original(&stale, &PreviewSource(&f.provider, None), &cancel)
        .is_err());
    stale = edited.clone();
    stale.source_sha256.clear();
    stale.edit.as_mut().unwrap().source_archive = None;
    assert!(ro
        .preview_source_original(&stale, &PreviewSource(&f.provider, None), &cancel)
        .is_err());
    assert_eq!(f.provider.calls.get(), calls);
    // Same length and provider metadata; altered bytes must never be displayed.
    f.provider.bytes[32] ^= 1;
    assert!(matches!(
        ro.preview_source_original(&edited, &PreviewSource(&f.provider, None), &cancel),
        Err(IngestError::Integrity)
    ));
    assert_eq!(f.provider.calls.get(), calls + 1);
    assert_eq!(hash(&edited.path).unwrap(), edited.sha256);
    assert_eq!(f.repo.media_by_id(edited.id).unwrap(), Some(edited));
    assert_eq!(restores(&f.repo), 0);
}

#[cfg(any(target_os = "linux", windows))]
#[test]
fn source_preview_refuses_late_delivery_after_another_editor_saves() {
    let f = imported();
    let shown = f.repo.list_media().unwrap().remove(0);
    let ro =
        SqliteCatalog::connect_existing(&f.directory.path().join("catalog.sqlite3"), true).unwrap();
    let edit = synthetic(&shown);
    let writer = std::cell::RefCell::new(f.repo);
    let after_open = || {
        writer.borrow_mut().commit_repair(shown.id, &edit).unwrap();
    };
    let result = ro.preview_source_original(
        &shown,
        &PreviewSource(&f.provider, Some(&after_open)),
        &AtomicBool::new(false),
    );
    assert!(matches!(result, Err(IngestError::StorageDetails(_))));
    let latest = ro.media_by_id(shown.id).unwrap().unwrap();
    assert_ne!(latest.sha256, shown.sha256);
    assert_eq!(hash(&latest.path).unwrap(), latest.sha256);
    assert_eq!(restores(&ro), 0);
}

#[test]
fn danbooru_pathless_preview_refuses_zero_source_size_before_request() {
    let f = crate::workflow_tests::fixture();
    let mut missing_size = f.post;
    missing_size.file_size = 0;
    // Invalid URL should never even be parsed for this malformed record.
    missing_size.file_url = None;
    let provider = crate::danbooru::DanbooruProvider::new(None).unwrap();
    assert!(matches!(
        provider.open_preview_stream(&missing_size, &AtomicBool::new(false)),
        Err(IngestError::InvalidMedia)
    ));
}

#[cfg(any(target_os = "linux", windows))]
#[test]
fn source_preview_bounds_display_pixels_without_publishing_or_replacing() {
    let mut f = crate::workflow_tests::fixture();
    let mut source = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        1600,
        800,
        image::Rgba([1, 2, 3, 71]),
    ))
    .write_to(&mut source, ImageFormat::Png)
    .unwrap();
    f.provider.bytes = source.into_inner();
    f.post.file_size = f.provider.bytes.len() as u64;
    f.post.md5 = format!("{:x}", md5::Md5::digest(&f.provider.bytes));
    f.post.image_width = 1600;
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
    let shown = f.repo.list_media().unwrap().remove(0);
    let original = hash(&shown.path).unwrap();
    let ro =
        SqliteCatalog::connect_existing(&f.directory.path().join("catalog.sqlite3"), true).unwrap();
    let preview = ro
        .preview_source_original(&shown, &PreviewSource(&f.provider, None), &cancel)
        .unwrap();
    assert_eq!(preview.dimensions(), (1280, 640));
    assert_eq!(
        preview.get_pixel(640, 300)[3],
        71,
        "preview is the unflattened source"
    );
    assert_eq!(hash(&shown.path).unwrap(), original);
    assert_eq!(f.repo.media_by_id(shown.id).unwrap(), Some(shown));
    assert_eq!(restores(&f.repo), 0);
}

#[test]
fn redownload_preview_rejects_unsupported_source_or_missing_md5_without_transferring() {
    let f = imported();
    let mut shown = f.repo.list_media().unwrap().remove(0);
    let cancel = AtomicBool::new(false);
    let calls = f.provider.calls.get();
    let error = |m: &StoredMedia| {
        f.repo
            .preview_source_original(m, &f.provider, &cancel)
            .unwrap_err()
            .to_string()
    };
    if cfg!(any(target_os = "linux", windows)) {
        shown.post.md5.clear();
        assert!(error(&shown).contains("MD5"));
        shown.post.md5 = f.post.md5.clone();
        shown.post.provider = bdm_domain::sources::SourceProvider::Pixiv;
        assert!(error(&shown).contains("该来源"));
    } else {
        assert!(error(&shown).contains("不支持安全"));
    }
    assert_eq!(f.provider.calls.get(), calls);
    assert_eq!(restores(&f.repo), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn source_preview_cancellation_after_transfer_removes_staging_without_showing_pixels() {
    use std::cell::RefCell;
    struct StopAfterWrite<'a> {
        bytes: &'a [u8],
        staged: RefCell<Option<PathBuf>>,
    }
    impl MediaProvider for StopAfterWrite<'_> {
        fn posts(
            &self,
            _: &str,
            _: Option<i64>,
        ) -> Result<Vec<bdm_domain::ingest::SourcePost>, IngestError> {
            panic!("a preview downloads only the selected source")
        }
        fn download(
            &self,
            _: &bdm_domain::ingest::SourcePost,
            path: &Path,
            cancel: &AtomicBool,
        ) -> Result<(), IngestError> {
            use std::os::unix::fs::PermissionsExt;
            *self.staged.borrow_mut() = Some(path.to_owned());
            assert_eq!(
                fs::metadata(path.parent().unwrap())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            fs::write(path, self.bytes).unwrap();
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            cancel.store(true, Ordering::Relaxed);
            Ok(())
        }
    }
    let f = imported();
    let shown = f.repo.list_media().unwrap().remove(0);
    let stop = StopAfterWrite {
        bytes: &f.provider.bytes,
        staged: RefCell::new(None),
    };
    assert!(matches!(
        f.repo
            .preview_source_original(&shown, &stop, &AtomicBool::new(false)),
        Err(IngestError::Cancelled)
    ));
    let staged = stop.staged.into_inner().unwrap();
    assert!(!staged.parent().unwrap().exists());
    assert_eq!(hash(&shown.path).unwrap(), shown.sha256);
    assert_eq!(f.repo.media_by_id(shown.id).unwrap(), Some(shown));
    assert_eq!(restores(&f.repo), 0);
}
