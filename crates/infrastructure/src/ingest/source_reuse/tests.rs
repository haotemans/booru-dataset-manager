use crate::workflow_tests::{fixture, Fixture};
use bdm_domain::{editing::CropRect, ingest::StoredMedia, sources::SourceProvider};
use bdm_ports::{CollectionRepository, IngestError, IngestRepository};
use md5::{Digest, Md5};
use std::{fs, io::Cursor, sync::atomic::AtomicBool};

fn import(f: &mut Fixture, collection: i64) -> Result<bool, IngestError> {
    f.repo.import(
        &f.post,
        &f.directory.path().join("library"),
        collection,
        1,
        &AtomicBool::new(false),
        &f.provider,
    )
}

fn seed(f: &mut Fixture) -> (StoredMedia, i64) {
    let initial = f.collection;
    assert_eq!(import(f, initial), Ok(true));
    let other = f.repo.add_query("reuse_check").unwrap().record.id;
    (f.repo.list_media().unwrap().remove(0), other)
}

#[test]
fn known_source_verifies_equal_length_bytes_before_attaching_or_rewriting_text() {
    let mut f = fixture();
    let (media, other) = seed(&mut f);
    let key = f.post.source_key().unwrap();
    let binding = f.repo.source_binding(key).unwrap();
    let raw = media.path.with_extension("raw_tags.txt");
    let prompt = media.path.with_extension("tags.txt");
    let original_text = fs::read(&raw).unwrap();
    fs::write(&prompt, b"manual changes").unwrap();
    let mut damaged = f.provider.bytes.clone();
    damaged[0] ^= 1;
    fs::write(&media.path, &damaged).unwrap();
    f.post.tag_string_artist = "not_new_provenance".into();

    assert_eq!(import(&mut f, other), Err(IngestError::Integrity));
    assert_eq!(
        f.repo.has_source(&f.post, other),
        Err(IngestError::Integrity)
    );
    assert_eq!(fs::read(&media.path).unwrap(), damaged);
    assert_eq!(f.repo.list_media().unwrap(), vec![media.clone()]);
    assert_eq!(f.repo.source_binding(key).unwrap(), binding);
    assert_eq!(fs::read(&raw).unwrap(), original_text);
    assert_eq!(fs::read(&prompt).unwrap(), b"manual changes");
    assert_eq!(f.provider.calls.get(), 1);

    fs::write(&media.path, &f.provider.bytes).unwrap();
    assert_eq!(import(&mut f, other), Ok(false));
    assert!(f.repo.list_media().unwrap()[0].collections.contains(&other));
    assert_eq!(f.repo.source_binding(key).unwrap(), binding);
    assert_eq!(fs::read(&raw).unwrap(), original_text);
    assert_eq!(fs::read(&prompt).unwrap(), b"manual changes");
    assert_eq!(f.provider.calls.get(), 1);
}

#[test]
fn flattened_working_image_alone_is_not_the_original() {
    let mut f = fixture();
    let mut out = Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(48, 48, image::Rgba([60, 20, 10, 18]))
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    f.provider.bytes = out.into_inner();
    f.post.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
    f.post.file_size = f.provider.bytes.len() as u64;
    f.post.image_width = 48;
    f.post.image_height = 48;
    let (media, other) = seed(&mut f);
    assert_ne!(media.sha256, media.source_sha256);
    let archive = media.path.with_file_name("downloaded-original.png");
    let parked = archive.with_extension("saved");
    fs::rename(&archive, &parked).unwrap();
    assert!(import(&mut f, other).is_err());
    assert!(!archive.exists());
    fs::write(&archive, fs::read(&media.path).unwrap()).unwrap();
    assert_eq!(import(&mut f, other), Err(IngestError::Integrity));
    assert_eq!(f.repo.list_media().unwrap(), vec![media]);
    fs::copy(&parked, &archive).unwrap();
    assert_eq!(import(&mut f, other), Ok(false));
    assert_eq!(f.provider.calls.get(), 1);
}

#[test]
fn crop_requires_both_verified_working_copy_and_retained_original() {
    let mut f = fixture();
    let (media, other) = seed(&mut f);
    let preview = crate::editing::crop_preview(
        &media,
        CropRect {
            x: 0,
            y: 10,
            width: 400,
            height: 310,
        },
        &AtomicBool::new(false),
    )
    .unwrap();
    let edited = f.repo.commit_repair(media.id, &preview).unwrap();
    let archive = &edited
        .edit
        .as_ref()
        .unwrap()
        .source_archive
        .as_ref()
        .unwrap()
        .path;
    for path in [&edited.path, archive] {
        let saved = fs::read(path).unwrap();
        fs::write(path, b"not usable").unwrap();
        assert_eq!(import(&mut f, other), Err(IngestError::Integrity));
        assert_eq!(fs::read(path).unwrap(), b"not usable");
        assert!(!f.repo.list_media().unwrap()[0].collections.contains(&other));
        fs::write(path, saved).unwrap();
    }
    assert_eq!(import(&mut f, other), Ok(false));
    let updated = f
        .repo
        .commit_current_edit_overwrite(edited.id, &edited.sha256)
        .unwrap();
    assert!(updated.source_digest().is_none());
    let third = f.repo.add_query("after_edit").unwrap().record.id;
    assert_eq!(import(&mut f, third), Err(IngestError::Integrity));
    assert!(!f.repo.list_media().unwrap()[0].collections.contains(&third));
    assert_eq!(f.provider.calls.get(), 1);
}

#[test]
fn pixiv_without_checksum_reuses_only_the_recorded_page_and_dimensions() {
    let mut f = fixture();
    f.post.provider = SourceProvider::Pixiv;
    f.post.id = 530_001;
    f.post.file_size = 0;
    f.post.md5.clear();
    let (media, other) = seed(&mut f);
    let initial = f.post.clone();
    f.post.image_width += 1;
    assert_eq!(import(&mut f, other), Err(IngestError::Integrity));
    f.post = initial.clone();
    f.post.file_url = Some("https://example.invalid/another-page.png".into());
    assert_eq!(import(&mut f, other), Err(IngestError::Integrity));
    assert_eq!(f.repo.list_media().unwrap(), vec![media]);
    f.post = initial;
    assert_eq!(import(&mut f, other), Ok(false));
    assert_eq!(f.provider.calls.get(), 1);
}

#[test]
fn pending_delete_or_wrong_source_length_never_claims_an_original() {
    let mut f = fixture();
    let (media, other) = seed(&mut f);
    f.post.file_size += 1;
    assert_eq!(import(&mut f, other), Err(IngestError::Integrity));
    f.post.file_size -= 1;
    f.repo
        .connection
        .execute(
            "INSERT INTO deletion_journal(media_id,metadata) VALUES(?1,?2)",
            rusqlite::params![media.id, serde_json::to_string(&media).unwrap()],
        )
        .unwrap();
    assert_eq!(import(&mut f, other), Err(IngestError::Integrity));
    assert_eq!(fs::read(&media.path).unwrap(), f.provider.bytes);
    assert_eq!(f.repo.list_media().unwrap(), vec![media]);
    assert_eq!(f.provider.calls.get(), 1);
}

#[test]
fn competing_arrival_must_compare_bytes_even_when_the_lookup_key_matches() {
    let mut f = fixture();
    let (media, other) = seed(&mut f);
    let lock = f.repo.media_lock.clone();
    let _guard = lock.lock().unwrap();
    // Inject rival bytes at the post-download checkpoint. No MD5 collision is
    // needed to test that an equal lookup key cannot bypass byte comparison.
    let mut rival = f.provider.bytes.clone();
    *rival.last_mut().unwrap() ^= 1;
    assert_eq!(
        f.repo.has_source_locked(&f.post, other, Some(&rival)),
        Err(IngestError::Integrity)
    );
    assert_eq!(f.repo.list_media().unwrap(), vec![media.clone()]);
    assert_eq!(
        f.repo
            .has_source_locked(&f.post, other, Some(&f.provider.bytes)),
        Ok(Some(bdm_domain::media::MediaId(media.id)))
    );
    assert!(f.repo.list_media().unwrap()[0].collections.contains(&other));
    assert_eq!(fs::read(&media.path).unwrap(), f.provider.bytes);
}

#[test]
fn legacy_length_can_be_unknown_but_a_bad_source_digest_is_not_ignored() {
    let mut f = fixture();
    let (media, other) = seed(&mut f);
    f.repo.connection.execute(
        "UPDATE media SET metadata=json_set(metadata, '$.post.file_size',0,'$.source_sha256',?2) WHERE id=?1",
        rusqlite::params![media.id, "a".repeat(64)]
    ).unwrap();
    assert!(import(&mut f, other).is_err());
    assert!(!f.repo.list_media().unwrap()[0].collections.contains(&other));
    f.repo
        .connection
        .execute(
            "UPDATE media SET metadata=json_remove(metadata, '$.source_sha256') WHERE id=?1",
            [media.id],
        )
        .unwrap();
    assert_eq!(import(&mut f, other), Ok(false));
    assert_eq!(f.provider.calls.get(), 1);
}

#[cfg(unix)]
#[test]
fn linked_file_is_not_trusted_even_if_the_bytes_still_match() {
    let mut f = fixture();
    let (media, other) = seed(&mut f);
    let parked = f.directory.path().join("external.png");
    fs::rename(&media.path, &parked).unwrap();
    std::os::unix::fs::symlink(&parked, &media.path).unwrap();
    assert_eq!(import(&mut f, other), Err(IngestError::Integrity));
    assert_eq!(fs::read(&parked).unwrap(), f.provider.bytes);
    assert_eq!(f.repo.list_media().unwrap(), vec![media]);
}
