mod v2_noop;

use crate::catalog::SqliteCatalog;
use bdm_domain::{
    catalog::{CollectionKind, SourceTag},
    ingest::SourcePost,
};
use bdm_ports::{CollectionRepository, IngestError, IngestRepository, MediaProvider};
use md5::{Digest, Md5};
use sha2::{Digest as Sha2Digest, Sha256};
use std::collections::BTreeSet;
use std::{cell::Cell, path::Path, sync::atomic::AtomicBool};

pub(crate) struct Fixture {
    pub directory: tempfile::TempDir,
    pub repo: SqliteCatalog,
    pub provider: Provider,
    pub post: SourcePost,
    pub collection: i64,
}

#[test]
fn pixiv_original_without_provider_md5_gets_a_verified_local_hash() {
    let mut f = fixture();
    let expected = f.post.md5.clone();
    f.post.provider = bdm_domain::sources::SourceProvider::Pixiv;
    f.post.md5.clear();
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    assert!(f
        .repo
        .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap());
    let saved = f.repo.list_media().unwrap().remove(0);
    assert_eq!(saved.post.md5, expected);
    assert!(f.repo.has_source(&f.post, f.collection).unwrap());
    assert!(!f
        .repo
        .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap());
}

#[test]
fn character_prefix_repair_preserves_body_reviews_manual_files_and_raw_source() {
    use bdm_domain::tags::CharacterRelation;
    let mut f = fixture();
    let base = "kazusa_(blue_archive)";
    let variant = "kazusa_(band)_(blue_archive)";
    f.post.tag_string_character = format!("{variant} {base} another_character");
    f.post.tag_string_artist = "artist".into();
    f.post.tag_string = format!("artist solo {variant} {base} another_character");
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
    let media = f.repo.list_media().unwrap().remove(0);
    let body = "A musician, holding a bass. Printed lettering remains unchanged.";
    let caption = format!(
        "@artist, kazusa (band) (blue archive), kazusa (blue archive), another character, {body}"
    );
    f.repo
        .write_artifact(
            &media,
            "caption",
            &caption,
            "mcp-antigravity:test",
            "complete",
        )
        .unwrap();
    f.repo.review_artifact(media.id, "caption").unwrap();
    f.repo
        .write_artifact(
            &media,
            "tags",
            "@artist, kazusa (band) (blue archive), kazusa (blue archive), another character, solo",
            "mcp-antigravity:test",
            "complete",
        )
        .unwrap();
    let raw = std::fs::read(media.path.with_extension("raw_tags.txt")).unwrap();
    let image = std::fs::read(&media.path).unwrap();
    let mut rules = f.repo.tag_rules().unwrap();
    rules.characters.push(CharacterRelation {
        base: base.into(),
        variant: variant.into(),
        verified: true,
        exclusive_group: String::new(),
        evidence: "user-confirmed test".into(),
    });
    f.repo.save_tag_rules(&rules).unwrap();
    f.repo.set_media_keep(media.id, true).unwrap();
    let destination = f.directory.path().join("export");
    let mut export = f.repo.new_workflow("export", vec![media.id]).unwrap();
    export.mode = "caption".into();
    export.export_layout = "flat".into();
    crate::export::run(
        &mut f.repo,
        &mut export,
        &destination,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    let expected = format!("@artist, kazusa (band) (blue archive), another character, {body}");
    assert_eq!(
        std::fs::read_to_string(destination.join(format!("media_{}.txt", media.id))).unwrap(),
        expected
    );
    std::fs::write(
        media.path.with_extension("tags.txt"),
        "Manual content edited outside the app.",
    )
    .unwrap();
    let preview = f.repo.repair_character_outputs(&[media.id], false).unwrap();
    assert_eq!(preview["files_written"], 0);
    assert_eq!(
        std::fs::read_to_string(media.path.with_extension("txt")).unwrap(),
        caption
    );
    let applied = f.repo.repair_character_outputs(&[media.id], true).unwrap();
    assert_eq!(applied["files_written"], 1);
    assert_eq!(
        std::fs::read_to_string(media.path.with_extension("txt")).unwrap(),
        expected
    );
    assert!(
        f.repo
            .list_artifacts()
            .unwrap()
            .iter()
            .find(|a| a.media_id == media.id && a.kind == "caption")
            .unwrap()
            .reviewed
    );
    assert_eq!(
        std::fs::read_to_string(media.path.with_extension("tags.txt")).unwrap(),
        "Manual content edited outside the app."
    );
    assert_eq!(
        std::fs::read(media.path.with_extension("raw_tags.txt")).unwrap(),
        raw
    );
    assert_eq!(std::fs::read(&media.path).unwrap(), image);
    assert_eq!(
        f.repo.repair_character_outputs(&[media.id], true).unwrap()["files_written"],
        0
    );
}

#[test]
fn task_cleanup_persists_and_preserves_retry_data_without_dismissing_workers() {
    let mut f = fixture();
    let mut job = f.repo.new_workflow("optimize", vec![7, 8]).unwrap();
    assert!(f.repo.dismiss_task(false, job.id).is_err());
    job.state = "paused".into();
    job.accepted.insert(7);
    job.deferred.push(8);
    job.error = Some("synthetic failure".into());
    f.repo.save_workflow(&job).unwrap();
    f.repo.dismiss_task(false, job.id).unwrap();
    let download = f
        .repo
        .new_job(
            f.collection,
            "character".into(),
            f.directory.path().join("library"),
            800,
        )
        .unwrap();
    assert!(f.repo.dismiss_task(true, download.id).is_err());
    let mut stopped = serde_json::to_value(&download).unwrap();
    stopped["state"] = serde_json::json!("failed");
    f.repo
        .connection
        .execute(
            "UPDATE ingest_jobs SET metadata=?1 WHERE id=?2",
            rusqlite::params![stopped.to_string(), download.id],
        )
        .unwrap();
    f.repo.dismiss_task(true, download.id).unwrap();
    let reopened = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
    let saved = reopened.list_workflows().unwrap().remove(0);
    assert!(saved.dismissed);
    assert_eq!(saved.accepted, job.accepted);
    assert_eq!(saved.deferred, job.deferred);
    assert_eq!(saved.error, job.error);
    assert!(reopened.list_jobs().unwrap()[0].dismissed);
    assert_eq!(reopened.list_jobs().unwrap()[0].tag, download.tag);
}
pub(crate) struct Provider {
    pub bytes: Vec<u8>,
    pub calls: Cell<u32>,
    pub posts: Vec<SourcePost>,
}
impl MediaProvider for Provider {
    fn posts(&self, _: &str, before: Option<i64>) -> Result<Vec<SourcePost>, IngestError> {
        Ok(self
            .posts
            .iter()
            .filter(|p| before.is_none_or(|id| p.id < id))
            .cloned()
            .collect())
    }
    fn download(&self, _: &SourcePost, path: &Path, _: &AtomicBool) -> Result<(), IngestError> {
        self.calls.set(self.calls.get() + 1);
        std::fs::write(path, &self.bytes).map_err(|_| IngestError::Storage)
    }
}
pub(crate) fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let mut repo = SqliteCatalog::open(&directory.path().join("catalog.sqlite3")).unwrap();
    let collection = repo
        .add(
            CollectionKind::Character,
            &SourceTag {
                provider: bdm_domain::sources::SourceProvider::Danbooru,
                id: 1,
                name: "character".into(),
                category: 4,
                post_count: 2,
            },
        )
        .unwrap()
        .record
        .id;
    let image = image::RgbImage::from_fn(800, 800, |x, y| {
        image::Rgb([(x % 255) as u8, (y % 255) as u8, ((x * y) % 255) as u8])
    });
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    let bytes = bytes.into_inner();
    let post = SourcePost {
        created_at: None,
        provider: bdm_domain::sources::SourceProvider::Danbooru,
        id: 100,
        md5: format!("{:x}", Md5::digest(&bytes)),
        file_url: Some("https://cdn.donmai.us/original/example.png".into()),
        file_ext: "png".into(),
        file_size: bytes.len() as u64,
        image_width: 800,
        image_height: 800,
        tag_string: "artist character scenery special_term".into(),
        tag_string_artist: "artist".into(),
        tag_string_character: "character".into(),
        tag_string_general: "scenery".into(),
        tag_string_copyright: String::new(),
        tag_string_meta: String::new(),
        rating: "g".into(),
        is_deleted: false,
    };
    let provider = Provider {
        bytes,
        calls: Cell::new(0),
        posts: vec![post.clone()],
    };
    Fixture {
        directory,
        repo,
        provider,
        post,
        collection,
    }
}

#[test]
fn explicitly_excluded_source_artist_is_not_rediscovered_and_raw_source_is_preserved() {
    let mut f = fixture();
    f.post.tag_string = "1920x1080_(artist) nvl 1234 character scenery special_term".into();
    f.post.tag_string_artist = "1920x1080_(artist) nvl 1234".into();
    let mut rules = f.repo.tag_rules().unwrap();
    rules.excluded_artists.insert("1920x1080_(artist)".into());
    f.repo.save_tag_rules(&rules).unwrap();
    for _ in 0..2 {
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
        let media = f.repo.list_media().unwrap().remove(0);
        let tags = std::fs::read_to_string(media.path.with_extension("tags.txt")).unwrap();
        assert!(!tags.contains("1920x1080"));
        assert!(tags.contains("@artist nvl"));
        assert!(tags.contains("@artist 1234"));
        let raw = std::fs::read_to_string(media.path.with_extension("raw_tags.txt")).unwrap();
        assert!(raw.contains("1920x1080_(artist)"));
        assert_eq!(media.post.tag_string_artist, f.post.tag_string_artist);
        assert_eq!(f.repo.connection.query_row("SELECT count(*) FROM collections WHERE category=1 AND tag='1920x1080_(artist)'",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        assert_eq!(f.repo.connection.query_row("SELECT count(*) FROM collection_media cm JOIN collections c ON cm.collection_id=c.id WHERE cm.media_id=?1 AND c.category=1 AND c.tag IN ('nvl','1234')",[media.id],|r|r.get::<_,i64>(0)).unwrap(),2);
    }
}

fn add_test_artist(
    f: &mut Fixture,
    name: &str,
    provider: bdm_domain::sources::SourceProvider,
    id: i64,
) -> i64 {
    f.repo
        .add(
            CollectionKind::Artist,
            &SourceTag {
                provider,
                id,
                name: name.into(),
                category: 1,
                post_count: 2,
            },
        )
        .unwrap()
        .record
        .id
}

#[test]
fn merged_artist_gallery_deduplicates_full_and_incremental_results() {
    use crate::catalog::projection::GalleryQuery;
    use bdm_domain::sources::SourceProvider;
    let mut f = fixture();
    let a = add_test_artist(&mut f, "artist", SourceProvider::Danbooru, 3001);
    let b = add_test_artist(&mut f, "artist", SourceProvider::Gelbooru, 3002);
    assert_ne!(a, b);
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    f.repo
        .import(&f.post, &root, a, 800, &cancel, &f.provider)
        .unwrap();
    let id = f.repo.list_media().unwrap()[0].id as usize;
    f.repo
        .connection
        .execute(
            "INSERT OR IGNORE INTO collection_media(collection_id,media_id) VALUES(?1,?2)",
            rusqlite::params![b, id],
        )
        .unwrap();
    let query = GalleryQuery {
        collections: BTreeSet::from([a as usize, b as usize]),
        ..Default::default()
    };
    let changed = BTreeSet::from([id]);
    for delta in [None, Some(&changed)] {
        let rows = f.repo.gallery_search_rows(&query, delta).unwrap();
        assert_eq!(rows, vec![(0, id)]);
    }
}

#[test]
fn artist_download_scope_preserves_raw_authors_and_does_not_discover_unselected_artists() {
    let mut f = fixture();
    f.post.tag_string = "artist other_artist character scenery".into();
    f.post.tag_string_artist = "artist other_artist".into();
    let provider = f.post.provider;
    let target = add_test_artist(&mut f, "artist", provider, 3001);
    f.repo
        .import(
            &f.post,
            &f.directory.path().join("library"),
            target,
            800,
            &AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    let media = f.repo.list_media().unwrap().remove(0);
    assert_eq!(media.artist_scope, BTreeSet::from(["artist".into()]));
    assert_eq!(media.post.tag_string_artist, "artist other_artist");
    assert!(media.collections.contains(&target));
    assert!(media.collections.contains(&f.collection));
    let raw = std::fs::read(media.path.with_extension("raw_tags.txt")).unwrap();
    assert_eq!(raw, f.post.tag_string.as_bytes());
    assert!(
        !std::fs::read_to_string(media.path.with_extension("tags.txt"))
            .unwrap()
            .contains("other_artist")
    );
    assert_eq!(
        f.repo
            .connection
            .query_row(
                "SELECT count(*) FROM collections WHERE tag='other_artist'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    for _ in 0..2 {
        f.repo.attach_known_collections().unwrap();
    }
    assert_eq!(
        f.repo
            .connection
            .query_row(
                "SELECT count(*) FROM collections WHERE tag='other_artist'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    let rules = f.repo.tag_rules().unwrap();
    assert_eq!(
        bdm_domain::tags::filter_media_caption(
            "@artist, @other artist, character, A scene, with colored light.",
            &media,
            &rules
        ),
        "@artist, character, A scene, with colored light."
    );
    assert_eq!(
        bdm_domain::tags::filter_media_tags(
            "artist other_artist character scenery",
            false,
            &media,
            &rules
        ),
        "artist character scenery"
    );
    assert_eq!(
        std::fs::read(media.path.with_extension("raw_tags.txt")).unwrap(),
        raw
    );
}

#[test]
fn legacy_artist_job_backfill_cleans_only_automatic_extra_cards_and_preserves_reviewed_caption() {
    let mut f = fixture();
    f.post.tag_string = "artist other_artist character scenery".into();
    f.post.tag_string_artist = "artist other_artist".into();
    // A character/query import still discovers all source artists.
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
    let original = f.repo.list_media().unwrap().remove(0);
    assert!(original.artist_scope.is_empty());
    assert_eq!(
        f.repo
            .connection
            .query_row(
                "SELECT count(*) FROM collections WHERE category=1",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        2
    );
    let caption = "@artist, @other artist, character, A detailed scene, with delicate shadows.";
    f.repo
        .write_artifact(&original, "caption", caption, "ai:test", "complete")
        .unwrap();
    f.repo.review_artifact(original.id, "caption").unwrap();
    let raw = std::fs::read(original.path.with_extension("raw_tags.txt")).unwrap();
    let source: String = f
        .repo
        .connection
        .query_row(
            "SELECT metadata FROM media_sources WHERE media_id=?1",
            [original.id],
            |r| r.get(0),
        )
        .unwrap();
    let provider = f.post.provider;
    let target = add_test_artist(&mut f, "artist", provider, 3001);
    let job = f
        .repo
        .new_job(
            target,
            "artist".into(),
            f.directory.path().join("library"),
            800,
        )
        .unwrap();
    f.repo
        .record_source_outcome(job.id, &f.post, "imported")
        .unwrap();
    f.repo.attach_known_collections().unwrap();
    let media = f.repo.media_by_id(original.id).unwrap().unwrap();
    assert_eq!(media.artist_scope, BTreeSet::from(["artist".into()]));
    assert!(media.collections.contains(&target) && media.collections.contains(&f.collection));
    assert_eq!(
        f.repo
            .connection
            .query_row(
                "SELECT count(*) FROM collections WHERE tag='other_artist'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    let mut export = f.repo.new_workflow("export", vec![media.id]).unwrap();
    export.mode = "caption".into();
    f.repo.set_media_keep(media.id, true).unwrap();
    let destination = f.directory.path().join("scoped-export");
    crate::export::run(
        &mut f.repo,
        &mut export,
        &destination,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(destination.join(format!("media_{0}/media_{0}.txt", media.id)))
            .unwrap(),
        "@artist, character, A detailed scene, with delicate shadows."
    );
    assert_eq!(
        std::fs::read_to_string(media.path.with_extension("txt")).unwrap(),
        caption
    );
    f.repo.repair_character_outputs(&[media.id], true).unwrap();
    let repaired = f
        .repo
        .list_artifacts()
        .unwrap()
        .into_iter()
        .find(|a| a.media_id == media.id && a.kind == "caption")
        .unwrap();
    assert!(repaired.reviewed);
    assert_eq!(
        repaired.content,
        "@artist, character, A detailed scene, with delicate shadows."
    );
    assert_eq!(repaired.provenance, "ai:test");
    assert_eq!(
        std::fs::read(media.path.with_extension("raw_tags.txt")).unwrap(),
        raw
    );
    assert_eq!(
        f.repo
            .connection
            .query_row(
                "SELECT metadata FROM media_sources WHERE media_id=?1",
                [media.id],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        source
    );
    // An intentional download of the other artist is distinct from auto-discovery.
    let other = add_test_artist(&mut f, "other_artist", provider, 3002);
    assert!(!f
        .repo
        .import(
            &f.post,
            &f.directory.path().join("library"),
            other,
            800,
            &AtomicBool::new(false),
            &f.provider
        )
        .unwrap());
    let both = f.repo.media_by_id(media.id).unwrap().unwrap();
    assert_eq!(
        both.artist_scope,
        BTreeSet::from(["artist".into(), "other_artist".into()])
    );
    assert!(both.collections.contains(&target) && both.collections.contains(&other));
    assert_eq!(
        bdm_domain::tags::normalize_media_tags(&both, &f.repo.tag_rules().unwrap()).artists,
        vec!["artist", "other_artist"]
    );
}

#[test]
fn identical_bytes_from_another_provider_union_explicit_targets_without_replacing_primary_source() {
    let mut f = fixture();
    let first = add_test_artist(
        &mut f,
        "artist",
        bdm_domain::sources::SourceProvider::Danbooru,
        3001,
    );
    f.repo
        .import(
            &f.post,
            &f.directory.path().join("library"),
            first,
            800,
            &AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    let original = f.repo.list_media().unwrap().remove(0);
    let original_raw = std::fs::read(original.path.with_extension("raw_tags.txt")).unwrap();
    let mut alternate = f.post.clone();
    alternate.provider = bdm_domain::sources::SourceProvider::Gelbooru;
    alternate.tag_string = "second_artist unrelated character scenery".into();
    alternate.tag_string_artist = "second_artist unrelated".into();
    let second = add_test_artist(&mut f, "second_artist", alternate.provider, 3002);
    assert!(!f
        .repo
        .import(
            &alternate,
            &f.directory.path().join("library"),
            second,
            800,
            &AtomicBool::new(false),
            &f.provider
        )
        .unwrap());
    let media = f.repo.media_by_id(original.id).unwrap().unwrap();
    assert_eq!(media.post, original.post);
    assert_eq!(
        media.artist_scope,
        BTreeSet::from(["artist".into(), "second_artist".into()])
    );
    assert!(media.collections.contains(&first) && media.collections.contains(&second));
    assert_eq!(
        bdm_domain::tags::normalize_media_tags(&media, &f.repo.tag_rules().unwrap()).artists,
        vec!["artist", "second_artist"]
    );
    assert_eq!(
        f.repo
            .connection
            .query_row(
                "SELECT count(*) FROM collections WHERE tag='unrelated'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    assert_eq!(
        std::fs::read(media.path.with_extension("raw_tags.txt")).unwrap(),
        original_raw
    );
    let mut legacy = serde_json::to_value(&media).unwrap();
    legacy.as_object_mut().unwrap().remove("artist_scope");
    assert!(
        serde_json::from_value::<bdm_domain::ingest::StoredMedia>(legacy)
            .unwrap()
            .artist_scope
            .is_empty()
    );
}

#[test]
fn unavailable_primary_switches_once_and_preserves_independent_cursor_and_resume_source() {
    use bdm_domain::sources::SourceProvider;
    let mut f = fixture();
    let mut gelpost = f.post.clone();
    gelpost.provider = SourceProvider::Gelbooru;
    let secondary = Provider {
        bytes: f.provider.bytes.clone(),
        calls: Cell::new(0),
        posts: vec![gelpost],
    };
    let root = f.directory.path().join("library");
    let mut job = f
        .repo
        .new_job(f.collection, "character".into(), root, 800)
        .unwrap();
    job.before_id = Some(77);
    bdm_application::ingest::run_with_fallback(
        &crate::providers::UnavailableProvider(bdm_ports::CatalogError::Service),
        &secondary,
        &mut f.repo,
        &mut job,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    assert_eq!(job.provider, SourceProvider::Gelbooru);
    assert_eq!(job.primary_before_id, Some(77));
    assert_eq!(job.before_id, Some(100));
    assert!(job.fallback_reason.is_some());
    assert_eq!(job.progress.imported, 1);
    let saved = f.repo.list_jobs().unwrap().remove(0);
    assert_eq!(saved.provider, SourceProvider::Gelbooru);
    assert_eq!(saved.primary_before_id, Some(77));
    assert_eq!(
        f.repo.list_media().unwrap()[0].post.provider,
        SourceProvider::Gelbooru
    );
    for error in [
        bdm_ports::CatalogError::Authentication,
        bdm_ports::CatalogError::AccessDenied,
        bdm_ports::CatalogError::WebsiteVerification,
        bdm_ports::CatalogError::GelbooruCredentials,
        bdm_ports::CatalogError::RateLimited,
    ] {
        assert!(!bdm_application::ingest::source_unavailable(
            &IngestError::Catalog(error)
        ));
    }
    assert!(!bdm_application::ingest::source_unavailable(
        &IngestError::RateLimited(0)
    ));
}

#[test]
fn safe_source_policy_rejects_non_general_pages_and_saved_retries_before_import() {
    use bdm_domain::sources::{DownloadSource, SourceProvider};
    for (provider, rating, pending) in [
        (SourceProvider::Danbooru, "e", false),
        (SourceProvider::Danbooru, "s", true),
        (SourceProvider::Gelbooru, "g", true),
    ] {
        let mut f = fixture();
        f.post.provider = provider;
        f.post.rating = rating.into();
        f.provider.posts = vec![f.post.clone()];
        let mut job = f
            .repo
            .new_job(
                f.collection,
                "character".into(),
                f.directory.path().join("library"),
                800,
            )
            .unwrap();
        job.source_mode = DownloadSource::Safebooru;
        if pending {
            job.failed_posts.push(f.post.clone());
        }
        let result = bdm_application::ingest::run_with_fallback(
            &f.provider,
            &f.provider,
            &mut f.repo,
            &mut job,
            &AtomicBool::new(false),
            |_| {},
        );
        assert_eq!(result, Err(bdm_ports::CatalogError::InvalidResponse.into()));
        assert!(f.repo.list_media().unwrap().is_empty());
        assert_eq!(f.provider.calls.get(), 0);
        assert_eq!(job.provider, SourceProvider::Danbooru);
        assert!(job.fallback_reason.is_none());
    }
}

#[test]
fn safe_entry_reuses_danbooru_posts_and_never_falls_back_on_outage_or_empty_results() {
    use bdm_domain::sources::{DownloadSource, SourceProvider};
    let mut f = fixture();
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
    let mut job = f
        .repo
        .new_job(
            f.collection,
            "character".into(),
            f.directory.path().join("library"),
            800,
        )
        .unwrap();
    job.source_mode = DownloadSource::Safebooru;
    bdm_application::ingest::run_with_fallback(
        &f.provider,
        &f.provider,
        &mut f.repo,
        &mut job,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    assert_eq!(job.progress.duplicates, 1);
    assert_eq!(f.provider.calls.get(), 1);
    assert_eq!(f.repo.list_media().unwrap().len(), 1);
    assert_eq!(
        f.repo
            .connection
            .query_row("SELECT count(*) FROM media_sources", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
    let mut failed = f
        .repo
        .new_job(
            f.collection,
            "character".into(),
            f.directory.path().join("library"),
            800,
        )
        .unwrap();
    failed.source_mode = DownloadSource::Safebooru;
    let result = bdm_application::ingest::run_with_fallback(
        &crate::providers::UnavailableProvider(bdm_ports::CatalogError::Service),
        &f.provider,
        &mut f.repo,
        &mut failed,
        &AtomicBool::new(false),
        |_| {},
    );
    assert_eq!(result, Err(bdm_ports::CatalogError::Service.into()));
    assert_eq!(failed.provider, SourceProvider::Danbooru);
    assert!(failed.fallback_reason.is_none());
    let mut empty = f
        .repo
        .new_job(
            f.collection,
            "character".into(),
            f.directory.path().join("library"),
            800,
        )
        .unwrap();
    empty.source_mode = DownloadSource::Safebooru;
    f.provider.posts.clear();
    bdm_application::ingest::run_with_fallback(
        &f.provider,
        &crate::providers::UnavailableProvider(bdm_ports::CatalogError::Service),
        &mut f.repo,
        &mut empty,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    assert_eq!(empty.state, "completed");
    assert_eq!(empty.provider, SourceProvider::Danbooru);
    assert!(empty.fallback_reason.is_none());
}

#[test]
fn identical_remote_ids_are_independent_while_identical_bytes_share_media_without_overwriting_source_text(
) {
    use bdm_domain::sources::SourceProvider;
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    f.repo
        .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let original = f.repo.list_media().unwrap().remove(0);
    let raw = std::fs::read(original.path.with_extension("raw_tags.txt")).unwrap();
    let mut image = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(800, 800, image::Rgb([3, 5, 7])))
        .write_to(&mut image, image::ImageFormat::Png)
        .unwrap();
    let bytes = image.into_inner();
    let mut other = f.post.clone();
    other.provider = SourceProvider::Gelbooru;
    other.md5 = format!("{:x}", Md5::digest(&bytes));
    other.file_size = 0;
    let secondary = Provider {
        bytes,
        calls: Cell::new(0),
        posts: vec![other.clone()],
    };
    assert!(f
        .repo
        .import(&other, &root, f.collection, 800, &cancel, &secondary)
        .unwrap());
    assert_eq!(f.repo.list_media().unwrap().len(), 2);
    let gelcollection = f
        .repo
        .add(
            CollectionKind::Character,
            &SourceTag {
                provider: SourceProvider::Gelbooru,
                id: 1,
                name: "character".into(),
                category: 4,
                post_count: 2,
            },
        )
        .unwrap()
        .record;
    assert_ne!(gelcollection.id, f.collection);
    let mut same = f.post.clone();
    same.provider = SourceProvider::Gelbooru;
    same.id = 101;
    assert!(!f
        .repo
        .import(&same, &root, gelcollection.id, 800, &cancel, &f.provider)
        .unwrap());
    assert_eq!(f.repo.list_media().unwrap().len(), 2);
    let sources = f.repo.media_source_providers().unwrap();
    assert_eq!(sources[&(original.id as usize)].len(), 2);
    assert_eq!(
        std::fs::read(original.path.with_extension("raw_tags.txt")).unwrap(),
        raw
    );
    assert!(f.repo.has_source(&f.post, f.collection).unwrap());
    assert!(f.repo.has_source(&other, gelcollection.id).unwrap());
}

#[test]
fn combined_tag_downloads_validate_every_term_and_reuse_shared_imports() {
    let mut f = fixture();
    f.post
        .tag_string
        .push_str(" official_art zenless_zone_zero");
    f.post.tag_string_general.push_str(" official_art");
    f.post.tag_string_copyright = "zenless_zone_zero".into();
    f.provider.posts = vec![f.post.clone()];
    let saved = f
        .repo
        .add_query("official_art zenless_zone_zero")
        .unwrap()
        .record;
    let root = f.directory.path().join("library");
    let mut job = f
        .repo
        .new_job(saved.id, saved.name.clone(), root.clone(), 800)
        .unwrap();
    let cancel = AtomicBool::new(false);
    bdm_application::ingest::run(&f.provider, &mut f.repo, &mut job, &cancel, |_| {}).unwrap();
    assert_eq!(job.progress.imported, 1);
    assert_eq!(job.state, "completed");
    let media = f.repo.list_media().unwrap().remove(0);
    assert!(media.collections.contains(&saved.id));
    assert!(media.collections.contains(&f.collection));
    assert!(f
        .repo
        .list()
        .unwrap()
        .iter()
        .any(|record| record.kind == CollectionKind::Artist && record.name == "artist"));

    // A newly saved query also groups images that were downloaded earlier.
    let later = f.repo.add_query("zenless_zone_zero").unwrap().record;
    f.repo.attach_known_collections().unwrap();
    assert!(f.repo.list_media().unwrap()[0]
        .collections
        .contains(&later.id));
    let mut repeat = f
        .repo
        .new_job(saved.id, saved.name, root.clone(), 800)
        .unwrap();
    bdm_application::ingest::run(&f.provider, &mut f.repo, &mut repeat, &cancel, |_| {}).unwrap();
    assert_eq!(repeat.progress.duplicates, 1);
    assert_eq!(f.provider.calls.get(), 1);

    let bad = f
        .repo
        .add_query("official_art another_game")
        .unwrap()
        .record;
    let mut mismatch = f.repo.new_job(bad.id, bad.name, root, 800).unwrap();
    assert!(matches!(
        bdm_application::ingest::run(&f.provider, &mut f.repo, &mut mismatch, &cancel, |_| {}),
        Err(IngestError::Catalog(
            bdm_ports::CatalogError::InvalidResponse
        ))
    ));
    assert_eq!(mismatch.progress.examined, 0);
    assert_eq!(f.provider.calls.get(), 1);
    let reopened = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
    assert_eq!(
        reopened
            .list_jobs()
            .unwrap()
            .into_iter()
            .find(|saved| saved.id == job.id)
            .unwrap()
            .tag,
        "official_art zenless_zone_zero"
    );
    assert_eq!(reopened.list_media().unwrap().len(), 1);
}

#[test]
fn transparent_import_is_flattened_to_white_and_tracks_both_hashes() {
    let mut f = fixture();
    let source_image = image::RgbaImage::from_fn(800, 800, |x, _| {
        if x < 400 {
            image::Rgba([220, 30, 30, 0])
        } else {
            image::Rgba([30, 60, 220, 255])
        }
    });
    let mut encoded = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(source_image)
        .write_to(&mut encoded, image::ImageFormat::Png)
        .unwrap();
    let source_bytes = encoded.into_inner();
    f.provider.bytes = source_bytes.clone();
    f.post.md5 = format!("{:x}", Md5::digest(&source_bytes));
    f.post.file_size = source_bytes.len() as u64;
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
    let media = f.repo.list_media().unwrap().remove(0);
    let stored_bytes = std::fs::read(&media.path).unwrap();
    let stored = image::load_from_memory(&stored_bytes).unwrap().to_rgba8();
    assert_eq!(stored.get_pixel(100, 100).0, [255, 255, 255, 255]);
    assert_eq!(stored.get_pixel(700, 100).0, [30, 60, 220, 255]);
    assert_eq!(
        media.source_sha256,
        format!("{:x}", <Sha256 as Sha2Digest>::digest(&source_bytes))
    );
    assert_eq!(
        media.sha256,
        format!("{:x}", <Sha256 as Sha2Digest>::digest(&stored_bytes))
    );
    assert_ne!(media.source_sha256, media.sha256);

    let mut keep = fixture();
    keep.provider.bytes = source_bytes.clone();
    keep.post.md5 = format!("{:x}", Md5::digest(&source_bytes));
    keep.post.file_size = source_bytes.len() as u64;
    keep.repo
        .import_with_options(
            &keep.post,
            &keep.directory.path().join("library"),
            keep.collection,
            800,
            false,
            &cancel,
            &keep.provider,
        )
        .unwrap();
    let preserved = keep.repo.list_media().unwrap().remove(0);
    let preserved_image = image::load_from_memory(&std::fs::read(&preserved.path).unwrap())
        .unwrap()
        .to_rgba8();
    assert_eq!(preserved_image.get_pixel(100, 100).0, [220, 30, 30, 0]);
    assert!(!preserved.flatten_transparency);
}

#[test]
fn network_download_overlaps_dual_signal_dedup_and_preserves_source_reuse() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    f.repo
        .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let first = f.repo.list_media().unwrap().remove(0);
    let mut second = f.post.clone();
    second.id = 99;
    let decoded = image::load_from_memory(&f.provider.bytes)
        .unwrap()
        .to_rgb8();
    let mut output = Vec::new();
    use image::ImageEncoder;
    image::codecs::png::PngEncoder::new_with_quality(
        &mut output,
        image::codecs::png::CompressionType::Best,
        image::codecs::png::FilterType::NoFilter,
    )
    .write_image(decoded.as_raw(), 800, 800, image::ExtendedColorType::Rgb8)
    .unwrap();
    f.provider.bytes = output;
    second.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
    second.file_size = f.provider.bytes.len() as u64;
    f.repo
        .import(&second, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let second_media = f
        .repo
        .list_media()
        .unwrap()
        .into_iter()
        .find(|m| m.id != first.id)
        .unwrap();
    // Bound, compatible fixture embeddings force a dual match, not real model inference.
    assert_ne!(first.sha256, second_media.sha256);
    let before = f.repo.list_media().unwrap();
    let before_files: Vec<_> = before
        .iter()
        .flat_map(|m| {
            [
                m.path.clone(),
                m.path.with_extension("raw_tags.txt"),
                m.path.with_extension("tags.txt"),
                m.path.with_extension("txt"),
            ]
        })
        .map(|path| {
            let bytes = std::fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();
    let mut vector = vec![0.0f32; 384];
    vector[0] = 1.0;
    for media in [&first, &second_media] {
        f.repo
            .connection
            .execute(
                "INSERT INTO visual_features VALUES(?1,?2,?3,?4)",
                rusqlite::params![
                    media.id,
                    crate::visual::VERSION,
                    format!("{:016x}", crate::workflows::phash(&media.path).unwrap()),
                    serde_json::to_string(&vector).unwrap()
                ],
            )
            .unwrap();
        f.repo
            .connection
            .execute(
                "INSERT INTO visual_buckets VALUES(?1,?2,?3)",
                rusqlite::params![
                    media.id,
                    crate::visual::VERSION,
                    format!("sha256:{}", media.sha256)
                ],
            )
            .unwrap();
    }
    let mut third = second.clone();
    third.id = 98;
    let path = f.directory.path().join("catalog.sqlite3");
    let collection = f.collection;
    let (ready, started) = std::sync::mpsc::channel();
    let (release, proceed) = std::sync::mpsc::channel();
    let (done, completed) = std::sync::mpsc::channel();
    struct BlockedProvider {
        bytes: Vec<u8>,
        ready: std::sync::mpsc::Sender<()>,
        proceed: std::sync::mpsc::Receiver<()>,
    }
    impl MediaProvider for BlockedProvider {
        fn posts(&self, _: &str, _: Option<i64>) -> Result<Vec<SourcePost>, IngestError> {
            Ok(Vec::new())
        }
        fn download(&self, _: &SourcePost, path: &Path, _: &AtomicBool) -> Result<(), IngestError> {
            self.ready.send(()).map_err(|_| IngestError::Cancelled)?;
            // The coordinator releases the simulated response only after all
            // three scans and the explicit pair decision. Their runtime is
            // not a network deadline. If the coordinator panics, dropping the
            // release sender wakes this worker without writing any bytes.
            self.proceed.recv().map_err(|_| IngestError::Cancelled)?;
            std::fs::write(path, &self.bytes).map_err(|_| IngestError::Storage)
        }
    }
    let import_root = root.clone();
    let provider = BlockedProvider {
        bytes: f.provider.bytes.clone(),
        ready,
        proceed,
    };
    let importer = std::thread::spawn(move || {
        let mut repo = SqliteCatalog::open(&path).unwrap();
        let result = repo.import(
            &third,
            &import_root,
            collection,
            800,
            &AtomicBool::new(false),
            &provider,
        );
        let _ = done.send(result); // The coordinator may already have failed.
    });
    started
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("import worker did not reach the simulated download");
    // Startup recovery + resume must never turn an old running scan into a deletion.
    let db = f.directory.path().join("catalog.sqlite3");
    for kind in ["dedup-auto", "dedup", "agent-dedup"] {
        let mut job = f
            .repo
            .new_workflow(kind, vec![first.id, second_media.id])
            .unwrap();
        job.state = "running".into();
        f.repo.save_workflow(&job).unwrap();
        let mut reopened = SqliteCatalog::open(&db).unwrap();
        reopened.recover_workflows().unwrap();
        let mut resumed = reopened.list_workflows().unwrap().remove(0);
        assert_eq!(resumed.id, job.id);
        assert_eq!(resumed.state, "interrupted");
        crate::visual::run(
            &mut reopened,
            &mut resumed,
            &root.join("missing-model"),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(resumed.state, "completed");
        assert_eq!(resumed.dedup_removed, 0);
        assert_eq!(
            resumed.dedup_review_pairs,
            std::collections::BTreeSet::from([(first.id, second_media.id)])
        );
        assert_eq!(reopened.list_media().unwrap(), before);
        for (path, bytes) in &before_files {
            assert_eq!(&std::fs::read(path).unwrap(), bytes);
        }
        let candidates = reopened.list_candidates().unwrap();
        assert_eq!(candidates.len(), 1);
        assert!(candidates[0].dual_confirmed());
        assert_eq!(candidates[0].state, "pending");
        for query in [
            "SELECT COUNT(*) FROM deletion_journal",
            "SELECT COUNT(*) FROM audit_log WHERE action='delete'",
        ] {
            assert_eq!(
                reopened
                    .connection
                    .query_row(query, [], |r| r.get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
    }
    // Only an explicit, current pair decision can reach the existing deletion path.
    let pair = f.repo.list_candidates().unwrap().remove(0);
    f.repo
        .resolve_candidate(
            &pair,
            &[first.sha256.clone(), second_media.sha256.clone()],
            Some(first.id),
        )
        .unwrap();
    assert_eq!(f.repo.list_media().unwrap().len(), 1);
    assert!(!second_media.path.exists());
    // Import is still waiting on network while the separate worker finished deletion.
    assert!(matches!(
        completed.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    release.send(()).unwrap();
    assert!(completed
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("import worker did not report after the simulated download was released")
        .unwrap());
    importer.join().unwrap();
    // The old source remains attached as provenance, not proof of identical
    // bytes. The new download has a different provider item key.
    assert_eq!(
        f.repo.source_binding(second.source_key().unwrap()).unwrap(),
        Some((bdm_domain::media::MediaId(first.id), second.clone()))
    );
    assert_eq!(
        f.repo.has_source(&second, collection),
        Err(IngestError::Integrity)
    );
    assert_eq!(f.repo.list_media().unwrap().len(), 2);
    assert!(f.repo.list_media().unwrap().iter().all(|m| m.path.is_file()
        && !std::fs::read_to_string(m.path.with_extension("tags.txt"))
            .unwrap()
            .is_empty()));
    assert!(f.repo.list_workflows().unwrap().iter().all(|j| matches!(
        j.kind.as_str(),
        "dedup-auto" | "dedup" | "agent-dedup"
    ) && j.state == "completed"
        && j.dedup_removed == 0));
    let violations: i64 = f
        .repo
        .connection
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(violations, 0);
}

#[test]
fn character_import_discovers_all_artists_and_remote_lookup_reuses_their_ids() {
    let mut f = fixture();
    f.post.tag_string_artist = "artist collaborator artist".into();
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
    let records = f.repo.list().unwrap();
    let artists: Vec<_> = records
        .iter()
        .filter(|record| record.kind == CollectionKind::Artist)
        .collect();
    assert_eq!(artists.len(), 2);
    assert!(artists.iter().all(|record| record.source.is_none()));
    let media = f.repo.list_media().unwrap().remove(0);
    assert_eq!(media.collections.len(), 3);
    assert!(artists
        .iter()
        .all(|record| media.collections.contains(&record.id)));
    let id = artists
        .iter()
        .find(|record| record.name == "artist")
        .unwrap()
        .id;
    let confirmed = f
        .repo
        .add(
            CollectionKind::Artist,
            &SourceTag {
                provider: bdm_domain::sources::SourceProvider::Danbooru,
                id: 22,
                name: "artist".into(),
                category: 1,
                post_count: 1234,
            },
        )
        .unwrap();
    assert!(!confirmed.created);
    assert_eq!(confirmed.record.id, id);
    assert_eq!(confirmed.record.source.unwrap().post_count, 1234);
    assert!(f.repo.has_source(&f.post, f.collection).unwrap());
    assert_eq!(f.provider.calls.get(), 1);
    assert_eq!(f.repo.list().unwrap().len(), 3);
    assert_eq!(
        f.repo.list_media().unwrap()[0].collections,
        media.collections
    );
}

#[test]
fn legacy_artist_backfill_reads_every_source_and_preserves_edits_tags_and_deletions() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    f.repo
        .import(
            &f.post,
            &root,
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    let media = f.repo.list_media().unwrap().remove(0);
    let raw = std::fs::read(media.path.with_extension("raw_tags.txt")).unwrap();
    let tags = std::fs::read(media.path.with_extension("tags.txt")).unwrap();
    let mut additional = f.post.clone();
    additional.id = 99;
    additional.tag_string_artist = "second_artist".into();
    f.repo
        .connection
        .execute(
            "INSERT INTO media_sources(post_id,media_id,metadata) VALUES(?1,?2,?3)",
            rusqlite::params![
                additional.id,
                media.id,
                serde_json::to_string(&additional).unwrap()
            ],
        )
        .unwrap();
    // Simulate a library created before automatic artist discovery.
    f.repo
        .connection
        .execute("DELETE FROM collections WHERE category=1", [])
        .unwrap();
    let path = f.directory.path().join("catalog.sqlite3");
    drop(f.repo);
    let mut repo = SqliteCatalog::open(&path).unwrap();
    repo.attach_known_collections().unwrap();
    let records = repo.list().unwrap();
    assert!(records.iter().any(|record| record.name == "artist"));
    assert!(records.iter().any(|record| record.name == "second_artist"));
    let recovered = repo.list_media().unwrap().remove(0);
    assert_eq!(recovered.collections.len(), 3);
    assert_eq!(recovered.post, media.post);
    assert_eq!(recovered.sha256, media.sha256);
    assert_eq!(
        std::fs::read(media.path.with_extension("raw_tags.txt")).unwrap(),
        raw
    );
    assert_eq!(
        std::fs::read(media.path.with_extension("tags.txt")).unwrap(),
        tags
    );
    repo.attach_known_collections().unwrap();
    assert_eq!(repo.list().unwrap(), records);
    assert_eq!(repo.list_media().unwrap()[0], recovered);
    repo.delete_media(
        &std::collections::BTreeSet::from([media.id]),
        None,
        "test delete discovered artist scope",
    )
    .unwrap();
    let artist = records
        .iter()
        .find(|record| record.name == "artist")
        .unwrap()
        .id;
    repo.delete_empty(CollectionKind::Artist, &[artist])
        .unwrap();
    repo.attach_known_collections().unwrap();
    assert!(!repo
        .list()
        .unwrap()
        .iter()
        .any(|record| record.id == artist));
    assert!(repo.list_media().unwrap().is_empty());
}

#[test]
fn v3_discovery_migration_preserves_shared_media_jobs_and_collection_sequence() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("legacy.sqlite3");
    let connection = rusqlite::Connection::open(&path).unwrap();
    for (version, sql) in [
        (1, include_str!("migrations/001_collections.sql")),
        (2, include_str!("migrations/002_media.sql")),
        (3, include_str!("migrations/003_workflows.sql")),
    ] {
        connection.execute_batch(sql).unwrap();
        connection
            .execute(
                "INSERT INTO schema_migrations(version,checksum) VALUES(?1,?2)",
                rusqlite::params![
                    version,
                    format!(
                        "{:x}",
                        sha2::Sha256::digest(sql.replace("\r\n", "\n").as_bytes())
                    )
                ],
            )
            .unwrap();
    }
    connection.execute("INSERT INTO collections(id,provider,source_tag_id,category,tag,remote_post_count) VALUES(7,'danbooru',71,4,'character',12)", []).unwrap();
    connection.execute("INSERT INTO collections(id,provider,source_tag_id,category,tag,remote_post_count) VALUES(20,'danbooru',72,1,'artist',10)", []).unwrap();
    connection
        .execute(
            "INSERT INTO media(id,md5,metadata) VALUES(9,'fixture','{}')",
            [],
        )
        .unwrap();
    connection
        .execute("INSERT INTO collection_media VALUES(7,9)", [])
        .unwrap();
    connection
        .execute(
            "INSERT INTO ingest_jobs(id,collection_id,metadata) VALUES(4,7,'{}')",
            [],
        )
        .unwrap();
    connection
        .execute("DELETE FROM collections WHERE id=20", [])
        .unwrap();
    drop(connection);
    let mut repo = SqliteCatalog::open(&path).unwrap();
    assert!(path.with_extension("pre-v3.sqlite3").is_file());
    assert_eq!(
        repo.connection
            .query_row(
                "SELECT count(*) FROM collection_media WHERE collection_id=7 AND media_id=9",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    assert_eq!(
        repo.connection
            .query_row(
                "SELECT collection_id FROM ingest_jobs WHERE id=4",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        7
    );
    assert_eq!(
        repo.connection
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap(),
        0
    );
    let added = repo
        .add(
            CollectionKind::Artist,
            &SourceTag {
                provider: bdm_domain::sources::SourceProvider::Danbooru,
                id: 73,
                name: "another_artist".into(),
                category: 1,
                post_count: 0,
            },
        )
        .unwrap();
    assert!(added.record.id > 20);
    assert_eq!(
        repo.list().unwrap()[0].source.as_ref().unwrap().post_count,
        12
    );
}

#[test]
fn deletion_waits_for_local_tag_finalization_across_catalog_connections() {
    let mut f = fixture();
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
    let media = f.repo.list_media().unwrap().remove(0);
    let path = f.directory.path().join("catalog.sqlite3");
    let other = SqliteCatalog::open(&path).unwrap();
    assert!(std::sync::Arc::ptr_eq(
        &f.repo.media_lock,
        &other.media_lock
    ));
    let lock = f.repo.media_lock.clone();
    let guard = lock.lock().unwrap();
    let (ready, started) = std::sync::mpsc::channel();
    let (done, completed) = std::sync::mpsc::channel();
    let id = media.id;
    let deletion = std::thread::spawn(move || {
        let mut other = other;
        ready.send(()).unwrap();
        done.send(other.delete_media(
            &std::collections::BTreeSet::from([id]),
            None,
            "test coordinated deletion",
        ))
        .unwrap();
    });
    started.recv().unwrap();
    assert!(matches!(
        completed.recv_timeout(std::time::Duration::from_millis(100)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ));
    f.repo
        .connection
        .execute("DELETE FROM text_artifacts WHERE media_id=?1", [id])
        .unwrap();
    f.repo.normalize_media_locked(&media).unwrap();
    assert!(
        !std::fs::read_to_string(media.path.with_extension("tags.txt"))
            .unwrap()
            .is_empty()
    );
    drop(guard);
    completed
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap()
        .unwrap();
    deletion.join().unwrap();
    assert!(!media.path.exists());
    assert!(f.repo.list_media().unwrap().is_empty());
}

#[test]
fn analysis_batches_are_bounded_and_missing_model_items_wait_for_explicit_retry() {
    let mut f = fixture();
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
    let id = f.repo.list_media().unwrap()[0].id;
    assert!(f.repo.pending_analysis_batch(0, true).unwrap().is_empty());
    assert_eq!(f.repo.pending_analysis_batch(1, false).unwrap(), vec![id]);
    let mut job = f.repo.new_workflow("dedup-auto", vec![id]).unwrap();
    crate::visual::run(
        &mut f.repo,
        &mut job,
        &f.directory.path().join("missing-model"),
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    assert_eq!(job.state, "needs_model");
    assert!(f.repo.pending_analysis_batch(64, false).unwrap().is_empty());
    assert_eq!(f.repo.pending_analysis_batch(64, true).unwrap(), vec![id]);
    let mut reopened = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
    reopened.recover_workflows().unwrap();
    assert!(reopened
        .pending_analysis_batch(64, false)
        .unwrap()
        .is_empty());
    assert_eq!(reopened.pending_analysis_batch(64, true).unwrap(), vec![id]);
    reopened
        .connection
        .execute(
            "UPDATE analysis_jobs SET state='failed' WHERE media_id=?1",
            [id],
        )
        .unwrap();
    assert!(reopened
        .pending_analysis_batch(64, true)
        .unwrap()
        .is_empty());
}

#[test]
fn tag_write_waits_for_background_writer_instead_of_failing_read_to_write_upgrade() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    f.repo
        .import(
            &f.post,
            &root,
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    let media = f.repo.list_media().unwrap().remove(0);
    let path = f.directory.path().join("catalog.sqlite3");
    let (ready, receiver) = std::sync::mpsc::channel();
    let background = std::thread::spawn(move || {
        let mut connection = rusqlite::Connection::open(path).unwrap();
        let tx = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        tx.execute("UPDATE media SET keep=1 WHERE id=?1", [media.id])
            .unwrap();
        ready.send(()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(150));
        tx.commit().unwrap();
    });
    receiver.recv().unwrap();
    // Previously the deferred transaction read tags while the writer held its reservation,
    // then failed immediately with SQLITE_BUSY on upgrade, ignoring busy_timeout.
    f.repo
        .write_artifact(
            &media,
            "tags",
            "recovered, character",
            "local-normalization-v1",
            "complete",
        )
        .unwrap();
    background.join().unwrap();
    assert_eq!(
        std::fs::read_to_string(media.path.with_extension("tags.txt")).unwrap(),
        "recovered, character"
    );
    assert!(f.repo.media_by_id(media.id).unwrap().unwrap().keep);
}

#[test]
fn committed_import_recovers_missing_tags_without_redownloading_or_new_versions() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    f.repo
        .import(
            &f.post,
            &root,
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    let media = f.repo.list_media().unwrap().remove(0);
    // Reproduce the production state: media committed, local tag completion interrupted.
    f.repo
        .connection
        .execute("DELETE FROM text_artifacts WHERE media_id=?1", [media.id])
        .unwrap();
    std::fs::write(media.path.with_extension("tags.txt"), b"").unwrap();
    let mut reopened = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
    reopened.recover_import_tags().unwrap();
    assert!(reopened.has_source(&f.post, f.collection).unwrap());
    assert_eq!(f.provider.calls.get(), 1);
    assert!(
        !std::fs::read_to_string(media.path.with_extension("tags.txt"))
            .unwrap()
            .is_empty()
    );
    let versions: i64 = reopened
        .connection
        .query_row(
            "SELECT count(*) FROM text_artifacts WHERE media_id=?1",
            [media.id],
            |r| r.get(0),
        )
        .unwrap();
    reopened.recover_import_tags().unwrap();
    assert_eq!(
        reopened
            .connection
            .query_row(
                "SELECT count(*) FROM text_artifacts WHERE media_id=?1",
                [media.id],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        versions
    );
}

#[test]
fn database_busy_and_file_errors_have_distinct_redacted_diagnostics() {
    let f = fixture();
    let path = f.directory.path().join("catalog.sqlite3");
    let blocker = rusqlite::Connection::open(path).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    f.repo
        .connection
        .busy_timeout(std::time::Duration::ZERO)
        .unwrap();
    let error = crate::ingest::storage(f.repo.connection.execute("UPDATE media SET keep=0", []));
    assert_eq!(error, Err(IngestError::DatabaseBusy));
    blocker.execute_batch("ROLLBACK").unwrap();
    let secret_path = "credential-key-must-not-appear";
    let error = crate::ingest::storage::<(), _>(Err(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        secret_path,
    )))
    .unwrap_err();
    assert!(matches!(error, IngestError::StorageDetails(_)));
    assert!(!error.to_string().contains(secret_path));
}

#[test]
fn configured_short_side_filters_before_download_and_accepts_lowered_minimum() {
    for (width, height, minimum, imported) in [
        (800, 900, 800, true),
        (799, 900, 800, false),
        (900, 799, 800, false),
        (800, 900, 801, false),
        (320, 480, 1, true),
        (640, 900, 640, true),
        (900, 640, 640, true),
    ] {
        let mut f = fixture();
        let image = image::RgbImage::new(width, height);
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        f.provider.bytes = bytes.into_inner();
        f.post.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
        f.post.file_size = f.provider.bytes.len() as u64;
        f.post.image_width = width;
        f.post.image_height = height;
        f.provider.posts = vec![f.post.clone()];
        let root = f.directory.path().join("library");
        let mut job = f
            .repo
            .new_job(f.collection, "character".into(), root, minimum)
            .unwrap();
        bdm_application::ingest::run(
            &f.provider,
            &mut f.repo,
            &mut job,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        assert_eq!(
            job.progress.imported,
            u64::from(imported),
            "{width}x{height} at {minimum}"
        );
        assert_eq!(job.progress.skipped, u64::from(!imported));
        assert_eq!(f.provider.calls.get(), u32::from(imported));
        let mut reopened =
            SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
        assert_eq!(reopened.list_jobs().unwrap()[0].minimum_short_side, minimum);
        assert_eq!(
            reopened.download_skip_counts(job.id).unwrap(),
            (u64::from(!imported), 0)
        );
        if imported {
            let media = reopened.list_media().unwrap().remove(0);
            assert_eq!(media.minimum_short_side, minimum);
            // Recovery must retain the lower threshold, even after settings change/restart.
            reopened
                .connection
                .execute(
                    "INSERT INTO import_journal VALUES(?1,?2)",
                    rusqlite::params![media.post.md5, serde_json::to_string(&media).unwrap()],
                )
                .unwrap();
            reopened.recover_imports().unwrap();
            assert!(reopened
                .media_by_id(media.id)
                .unwrap()
                .unwrap()
                .path
                .is_file());
        }
    }
}

#[test]
fn configured_minimum_cannot_bypass_actual_dimensions_or_static_media_validation() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    // Real fixture is 800x800; a stricter threshold rejects before any byte request.
    assert_eq!(
        f.repo
            .import(&f.post, &root, f.collection, 900, &cancel, &f.provider),
        Err(IngestError::InvalidMedia)
    );
    assert_eq!(f.provider.calls.get(), 0);
    // Misreported original dimensions still fail post-download verification.
    f.post.image_width = 900;
    f.post.image_height = 900;
    assert_eq!(
        f.repo
            .import(&f.post, &root, f.collection, 900, &cancel, &f.provider),
        Err(IngestError::InvalidMedia)
    );
    assert_eq!(f.provider.calls.get(), 1);
    assert!(f.repo.list_media().unwrap().is_empty());
    f.post.tag_string.push_str(" animated");
    assert_eq!(
        f.repo
            .import(&f.post, &root, f.collection, 1, &cancel, &f.provider),
        Err(IngestError::InvalidMedia)
    );
    assert_eq!(f.provider.calls.get(), 1);
    for invalid in [0, 16385] {
        assert!(f
            .repo
            .new_job(f.collection, "character".into(), root.clone(), invalid)
            .is_err());
    }
    assert!(f.repo.list_jobs().unwrap().is_empty());
}

#[test]
fn legacy_job_and_promoted_media_default_to_800() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let job = f
        .repo
        .new_job(f.collection, "character".into(), root.clone(), 1200)
        .unwrap();
    let mut json = serde_json::to_value(&job).unwrap();
    json.as_object_mut().unwrap().remove("minimum_short_side");
    let legacy: bdm_domain::ingest::IngestJob = serde_json::from_value(json).unwrap();
    assert_eq!(legacy.minimum_short_side, 800);
    f.repo
        .import(
            &f.post,
            &root,
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    let media = f.repo.list_media().unwrap().remove(0);
    let mut json = serde_json::to_value(&media).unwrap();
    json.as_object_mut().unwrap().remove("minimum_short_side");
    f.repo
        .connection
        .execute(
            "INSERT INTO import_journal VALUES(?1,?2)",
            rusqlite::params![media.post.md5, serde_json::to_string(&json).unwrap()],
        )
        .unwrap();
    f.repo.recover_imports().unwrap();
    assert_eq!(f.repo.list_media().unwrap()[0].minimum_short_side, 800);
}

#[test]
fn import_reopen_dedup_sources_sidecars_and_review_preservation() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    assert!(f
        .repo
        .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap());
    assert!(!f
        .repo
        .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap());
    assert_eq!(f.provider.calls.get(), 1);
    let first = f.repo.list_media().unwrap().remove(0);
    assert!(first.path.is_file() && first.thumbnail.is_file());
    assert_eq!(
        std::fs::read_to_string(first.path.with_extension("raw_tags.txt")).unwrap(),
        f.post.tag_string
    );
    let tags = f.repo.list_artifacts().unwrap();
    assert!(tags[0].content.contains("@artist artist"));
    assert!(tags[0].content.contains("special_term"));
    let mut second = f.post.clone();
    second.id = 101;
    assert!(!f
        .repo
        .import(&second, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap());
    assert_eq!(f.provider.calls.get(), 2);
    assert_eq!(f.repo.list_media().unwrap().len(), 1);
    let count: i64 = f
        .repo
        .connection
        .query_row("SELECT count(*) FROM media_sources", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 2);
    f.repo
        .write_artifact(
            &first,
            "caption",
            "A landscape.",
            "test-api",
            "needs_review",
        )
        .unwrap();
    f.repo.review_artifact(first.id, "caption").unwrap();
    f.repo
        .write_artifact(
            &first,
            "caption",
            "Overwrite forbidden.",
            "test-api",
            "complete",
        )
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(first.path.with_extension("txt")).unwrap(),
        "A landscape."
    );
    f.repo.set_media_keep(first.id, true).unwrap();
    let reopened = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
    assert!(reopened.list_media().unwrap()[0].keep);
    assert!(f
        .repo
        .delete_empty(CollectionKind::Character, &[f.collection])
        .is_err());
}

#[test]
fn metadata_refresh_preserves_optimized_tags_and_human_relation_removals() {
    let mut f = fixture();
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
    let media = f.repo.list_media().unwrap().remove(0);
    f.repo
        .write_artifact(
            &media,
            "tags",
            "scenery, @artist artist, character, special_term",
            "ai:test",
            "needs_review",
        )
        .unwrap();
    let mut rules = f.repo.tag_rules().unwrap();
    rules
        .rejected_characters
        .insert(("base".into(), "character".into()));
    rules.resolved_aliases.insert("scenery".into());
    f.repo.save_tag_rules(&rules).unwrap();
    f.repo.normalize_media(&media).unwrap();
    let artifact = f.repo.list_artifacts().unwrap().remove(0);
    assert_eq!(artifact.provenance, "ai:test");
    assert_eq!(
        artifact.content,
        "scenery, @artist artist, character, special_term"
    );
    assert_eq!(
        std::fs::read_to_string(media.path.with_extension("tags.txt")).unwrap(),
        artifact.content
    );
    let reopened = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
    assert!(reopened
        .tag_rules()
        .unwrap()
        .rejected_characters
        .contains(&("base".into(), "character".into())));
    assert!(reopened
        .tag_rules()
        .unwrap()
        .resolved_aliases
        .contains("scenery"));
}

#[test]
fn saved_exclusivity_groups_preserve_coexisting_variants_and_complete_local_tags() {
    let mut f = fixture();
    f.post.tag_string = "artist base character other_variant unrelated scenery".into();
    f.post.tag_string_character = "base character other_variant unrelated".into();
    let mut rules = f.repo.tag_rules().unwrap();
    rules.categories.insert("artist".into(), 1);
    rules.categories.insert("scenery".into(), 0);
    for name in ["base", "character", "other_variant", "unrelated"] {
        rules.categories.insert(name.into(), 4);
    }
    for variant in ["character", "other_variant"] {
        rules.characters.push(bdm_domain::tags::CharacterRelation {
            base: "base".into(),
            variant: variant.into(),
            verified: true,
            exclusive_group: "costume".into(),
            evidence: "human-confirmed".into(),
        });
    }
    f.repo.save_tag_rules(&rules).unwrap();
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
    let media = f.repo.list_media().unwrap().remove(0);
    let expected = "@artist artist, character, other_variant, unrelated, scenery";
    // Reopen with a persisted legacy group: existing rules must not flag co-occurrence.
    let mut reopened = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
    let result = reopened.normalize_media(&media).unwrap();
    assert_eq!(
        result.characters,
        vec!["character", "other_variant", "unrelated"]
    );
    assert!(result.warnings.is_empty());
    let artifact = reopened.list_artifacts().unwrap().remove(0);
    assert_eq!(artifact.content, expected);
    assert_eq!(artifact.state, "complete");
    assert_eq!(artifact.provenance, "local-normalization-v1");
    assert_eq!(
        std::fs::read_to_string(media.path.with_extension("tags.txt")).unwrap(),
        expected
    );
    assert_eq!(
        std::fs::read_to_string(media.path.with_extension("raw_tags.txt")).unwrap(),
        f.post.tag_string
    );
    assert_eq!(reopened.tag_rules().unwrap(), rules);
}

#[test]
fn automatic_source_relation_updates_local_tags_but_preserves_raw_caption_and_reviewed_text() {
    let mut f = fixture();
    f.post.tag_string.push_str(" base");
    f.post.tag_string_character.push_str(" base");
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
    let media = f.repo.list_media().unwrap().remove(0);
    let raw_path = media.path.with_extension("raw_tags.txt");
    let raw = std::fs::read(&raw_path).unwrap();
    f.repo
        .write_artifact(&media, "caption", "A scene.", "ai:test", "needs_review")
        .unwrap();
    let mut rules = f.repo.tag_rules().unwrap();
    rules
        .categories
        .extend([("base".into(), 4), ("character".into(), 4)]);
    assert!(rules.accept_character_implication("base", "character"));
    f.repo.save_tag_rules(&rules).unwrap();
    f.repo.normalize_media(&media).unwrap();
    let tags = std::fs::read_to_string(media.path.with_extension("tags.txt")).unwrap();
    assert!(!tags.split(", ").any(|t| t == "base"));
    assert!(tags.split(", ").any(|t| t == "character"));
    assert_eq!(std::fs::read(&raw_path).unwrap(), raw);
    assert_eq!(
        std::fs::read_to_string(media.path.with_extension("txt")).unwrap(),
        "A scene."
    );
    f.repo.review_artifact(media.id, "tags").unwrap();
    rules.characters.clear();
    f.repo.save_tag_rules(&rules).unwrap();
    f.repo.normalize_media(&media).unwrap();
    assert_eq!(
        std::fs::read_to_string(media.path.with_extension("tags.txt")).unwrap(),
        tags
    );
}

#[test]
fn failed_download_queue_advances_and_resume_only_retries_failed_items() {
    struct FailingProvider {
        inner: Provider,
        failed: Cell<bool>,
        seen: std::cell::RefCell<Vec<i64>>,
    }
    impl MediaProvider for FailingProvider {
        fn posts(&self, tag: &str, before: Option<i64>) -> Result<Vec<SourcePost>, IngestError> {
            self.inner.posts(tag, before)
        }
        fn download(
            &self,
            post: &SourcePost,
            path: &Path,
            cancel: &AtomicBool,
        ) -> Result<(), IngestError> {
            self.seen.borrow_mut().push(post.id);
            if post.id == 100 && self.failed.get() {
                return Err(IngestError::RateLimited(0));
            }
            self.inner.download(post, path, cancel)
        }
    }
    let mut f = fixture();
    let mut second = f.post.clone();
    second.id = 99;
    f.provider.posts.push(second);
    let provider = FailingProvider {
        inner: f.provider,
        failed: Cell::new(true),
        seen: Default::default(),
    };
    let mut job = f
        .repo
        .new_job(
            f.collection,
            "character".into(),
            f.directory.path().join("library"),
            640,
        )
        .unwrap();
    bdm_application::ingest::run(
        &provider,
        &mut f.repo,
        &mut job,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    assert_eq!(job.state, "deferred");
    assert_eq!(job.before_id, Some(99));
    assert_eq!(job.progress.examined, 2);
    assert_eq!(job.progress.imported, 1);
    assert_eq!(job.progress.failed, 1);
    assert_eq!(*provider.seen.borrow(), vec![100, 100, 100, 99]);
    let mut reopened = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
    let mut job = reopened.list_jobs().unwrap().remove(0);
    assert_eq!(job.minimum_short_side, 640);
    assert_eq!(job.failed_posts.len(), 1);
    provider.failed.set(false);
    bdm_application::ingest::run(
        &provider,
        &mut reopened,
        &mut job,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    assert_eq!(job.state, "completed");
    assert!(job.failed_posts.is_empty());
    assert_eq!(job.progress.failed, 0);
    assert_eq!(job.progress.examined, 2);
    assert_eq!(*provider.seen.borrow(), vec![100, 100, 100, 99, 100]);
    assert_eq!(reopened.list_media().unwrap().len(), 1);
}

#[test]
fn analysis_failures_pause_and_resume_preserve_attempt_budget_and_originals() {
    let mut f = fixture();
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
    let media = f.repo.list_media().unwrap().remove(0);
    // A missing original exercises per-item errors without starting Python or the network.
    let held = media.path.with_extension("held");
    std::fs::rename(&media.path, &held).unwrap();
    let mut job = f.repo.new_workflow("dedup", vec![media.id]).unwrap();
    crate::visual::run(
        &mut f.repo,
        &mut job,
        f.directory.path(),
        &AtomicBool::new(true),
        |_| {},
    )
    .unwrap();
    assert_eq!(job.state, "paused");
    assert!(job.analysis_attempts.is_empty());
    job.analysis_attempts.insert(media.id, 2);
    f.repo.save_workflow(&job).unwrap();
    let mut repo = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
    let mut job = repo.list_workflows().unwrap().remove(0);
    crate::visual::run(
        &mut repo,
        &mut job,
        f.directory.path(),
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    assert_eq!(job.state, "deferred");
    assert_eq!(job.analysis_attempts[&media.id], 3);
    assert_eq!(job.analysis_errors[&media.id].len(), 1);
    assert_eq!(job.deferred, vec![media.id]);
    assert!(held.is_file());
    assert!(repo.media_by_id(media.id).unwrap().is_some());
    std::fs::rename(held, &media.path).unwrap();
}

#[test]
fn corrupt_or_cancelled_import_never_commits_a_partial_original() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    f.provider.bytes[30] ^= 1;
    assert!(matches!(
        f.repo.import(
            &f.post,
            &root,
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider
        ),
        Err(IngestError::Integrity)
    ));
    assert!(f.repo.list_media().unwrap().is_empty());
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
    let f = fixture();
    let mut repo = SqliteCatalog::in_memory().unwrap();
    assert!(matches!(
        repo.import(&f.post, &root, 1, 800, &AtomicBool::new(true), &f.provider),
        Err(IngestError::Cancelled)
    ));
    assert!(repo.list_media().unwrap().is_empty());
}

#[test]
fn dedup_delete_consolidates_sources_and_associations_permanently() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    f.repo
        .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let first = f.repo.list_media().unwrap().remove(0);
    let another = f
        .repo
        .add(
            CollectionKind::Artist,
            &SourceTag {
                provider: bdm_domain::sources::SourceProvider::Danbooru,
                id: 2,
                name: "other_artist".into(),
                category: 1,
                post_count: 1,
            },
        )
        .unwrap()
        .record
        .id;
    let mut second = f.post.clone();
    second.id = 99;
    // Same visual pixels with different PNG compression creates different bytes.
    let decoded = image::load_from_memory(&f.provider.bytes)
        .unwrap()
        .to_rgb8();
    let mut output = Vec::new();
    use image::ImageEncoder;
    image::codecs::png::PngEncoder::new_with_quality(
        &mut output,
        image::codecs::png::CompressionType::Best,
        image::codecs::png::FilterType::NoFilter,
    )
    .write_image(decoded.as_raw(), 800, 800, image::ExtendedColorType::Rgb8)
    .unwrap();
    f.provider.bytes = output;
    second.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
    second.file_size = f.provider.bytes.len() as u64;
    f.repo
        .import(&second, &root, another, 800, &cancel, &f.provider)
        .unwrap();
    let second = f
        .repo
        .list_media()
        .unwrap()
        .into_iter()
        .find(|m| m.id != first.id)
        .unwrap();
    assert_eq!(
        crate::workflows::phash(&first.path).unwrap(),
        crate::workflows::phash(&second.path).unwrap()
    );
    f.repo
        .delete_media(
            &std::collections::BTreeSet::from([second.id]),
            Some(first.id),
            "test dual signals",
        )
        .unwrap();
    assert!(!second.path.exists());
    let all = f.repo.list_media().unwrap();
    assert_eq!(all.len(), 1);
    assert!(all[0].collections.contains(&another));
    assert_eq!(
        f.repo
            .source_binding(second.post.source_key().unwrap())
            .unwrap(),
        Some((bdm_domain::media::MediaId(first.id), second.post.clone()))
    );
    assert_eq!(
        f.repo.has_source(&second.post, another),
        Err(IngestError::Integrity)
    );
    assert!(f.repo.has_source(&first.post, another).unwrap());
    let audits: i64 = f
        .repo
        .connection
        .query_row("SELECT count(*) FROM audit_log", [], |r| r.get(0))
        .unwrap();
    assert!(audits > 0);
    f.repo.recover_deletions().unwrap();
    assert_eq!(f.repo.list_media().unwrap().len(), 1);
}

#[test]
fn visual_review_decisions_preserve_survivor_sources_and_reject_stale_pairs() {
    for keep_first in [true, false] {
        let mut f = fixture();
        let root = f.directory.path().join("library");
        let cancel = AtomicBool::new(false);
        f.repo
            .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
            .unwrap();
        let first = f.repo.list_media().unwrap().remove(0);
        let mut post = f.post.clone();
        post.id = 99;
        post.tag_string_artist = "second_artist".into();
        let mut decoded = image::load_from_memory(&f.provider.bytes)
            .unwrap()
            .to_rgb8();
        decoded.put_pixel(0, 0, image::Rgb([255, 255, 255]));
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(decoded)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        f.provider.bytes = bytes.into_inner();
        post.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
        post.file_size = f.provider.bytes.len() as u64;
        f.repo
            .import(&post, &root, f.collection, 800, &cancel, &f.provider)
            .unwrap();
        let second = f
            .repo
            .list_media()
            .unwrap()
            .into_iter()
            .find(|media| media.id != first.id)
            .unwrap();
        let pair = bdm_domain::dedup::DuplicateCandidate {
            first: first.id,
            second: second.id,
            phash_distance: Some(12),
            cosine: Some(0.96),
            category: None,
            model_version: Some("fixture".into()),
            state: "pending".into(),
        };
        f.repo.save_candidate(&pair).unwrap();
        let hashes = [first.sha256.clone(), second.sha256.clone()];
        assert_eq!(
            f.repo.resolve_candidate(
                &pair,
                &["stale".into(), second.sha256.clone()],
                Some(first.id)
            ),
            Err(IngestError::Integrity)
        );
        let mut stale = pair.clone();
        stale.cosine = Some(0.97);
        assert_eq!(
            f.repo.resolve_candidate(&stale, &hashes, Some(first.id)),
            Err(IngestError::Integrity)
        );
        assert!(first.path.is_file() && second.path.is_file());
        // Rejecting the relation keeps both originals and survives reopening/re-analysis.
        f.repo.resolve_candidate(&pair, &hashes, None).unwrap();
        assert_eq!(f.repo.list_media().unwrap().len(), 2);
        assert!(f.repo.candidate_rejected(first.id, second.id).unwrap());
        f.repo.save_candidate(&pair).unwrap();
        assert_eq!(f.repo.list_candidates().unwrap()[0].state, "rejected");
        assert_eq!(
            f.repo.resolve_candidate(&pair, &hashes, Some(first.id)),
            Err(IngestError::Integrity)
        );
        // Restore through the desktop review operation, not a test-only database reset.
        let ignored = f.repo.list_candidates().unwrap().remove(0);
        assert_eq!(
            f.repo
                .restore_candidate(&ignored, &[first.sha256.clone(), "stale".into()]),
            Err(IngestError::Integrity)
        );
        assert!(f.repo.candidate_rejected(first.id, second.id).unwrap());
        f.repo.restore_candidate(&ignored, &hashes).unwrap();
        assert_eq!(f.repo.list_candidates().unwrap(), vec![pair.clone()]);
        assert_eq!(
            f.repo.restore_candidate(&ignored, &hashes),
            Err(IngestError::Integrity)
        );
        let (keep, remove) = if keep_first {
            (&first, &second)
        } else {
            (&second, &first)
        };
        let keep_bytes = std::fs::read(&keep.path).unwrap();
        let original_tags = std::fs::read(keep.path.with_extension("raw_tags.txt")).unwrap();
        f.repo
            .resolve_candidate(&pair, &hashes, Some(keep.id))
            .unwrap();
        assert!(!remove.path.exists());
        assert_eq!(std::fs::read(&keep.path).unwrap(), keep_bytes);
        assert_eq!(
            std::fs::read(keep.path.with_extension("raw_tags.txt")).unwrap(),
            original_tags
        );
        let media = f.repo.list_media().unwrap();
        assert_eq!(media.len(), 1);
        assert!(first
            .collections
            .union(&second.collections)
            .all(|id| media[0].collections.contains(id)));
        for source in [&f.post, &post] {
            assert_eq!(
                f.repo.source_binding(source.source_key().unwrap()).unwrap(),
                Some((bdm_domain::media::MediaId(keep.id), source.clone()))
            );
        }
        assert!(f.repo.has_source(&keep.post, f.collection).unwrap());
        assert_eq!(
            f.repo.has_source(&remove.post, f.collection),
            Err(IngestError::Integrity)
        );
        assert!(f.repo.list_candidates().unwrap().is_empty());
        assert_eq!(
            f.repo
                .connection
                .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
            0
        );
    }
}

#[test]
fn promoted_import_recovers_and_missing_sidecars_materialize() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    f.repo
        .import(
            &f.post,
            &root,
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    let media = f.repo.list_media().unwrap().remove(0);
    f.repo
        .connection
        .execute(
            "INSERT INTO import_journal VALUES(?1,?2)",
            rusqlite::params![media.post.md5, serde_json::to_string(&media).unwrap()],
        )
        .unwrap();
    f.repo
        .connection
        .execute("DELETE FROM media WHERE id=?1", [media.id])
        .unwrap();
    f.repo.recover_imports().unwrap();
    assert_eq!(f.repo.list_media().unwrap().len(), 1);
    let media = f.repo.list_media().unwrap().remove(0);
    f.repo
        .write_artifact(&media, "caption", "Recovered content.", "test", "complete")
        .unwrap();
    std::fs::remove_file(media.path.with_extension("txt")).unwrap();
    f.repo.materialize_artifacts().unwrap();
    assert_eq!(
        std::fs::read_to_string(media.path.with_extension("txt")).unwrap(),
        "Recovered content."
    );
}

#[test]
fn desktop_artifact_recovery_only_rewrites_changed_rows_until_event_gap() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    f.repo
        .import(
            &f.post,
            &root,
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    let media = f.repo.list_media().unwrap().remove(0);
    f.repo
        .write_artifact(&media, "caption", "Pinned caption.", "test", "complete")
        .unwrap();
    f.repo.materialize_desktop_artifacts().unwrap();
    let caption = media.path.with_extension("txt");
    std::fs::write(&caption, "Local unrelated edit.").unwrap();
    f.repo.materialize_desktop_artifacts().unwrap();
    assert_eq!(
        std::fs::read_to_string(&caption).unwrap(),
        "Local unrelated edit."
    );
    f.repo
        .write_artifact(
            &media,
            "caption",
            "New confirmed caption.",
            "test",
            "complete",
        )
        .unwrap();
    std::fs::remove_file(&caption).unwrap();
    f.repo.materialize_desktop_artifacts().unwrap();
    assert_eq!(
        std::fs::read_to_string(&caption).unwrap(),
        "New confirmed caption."
    );
    // Simulate restored/compacted event history older than the saved cursor.
    f.repo
        .connection
        .execute(
            "UPDATE desktop_artifact_cursor SET event_id=event_id+1000",
            [],
        )
        .unwrap();
    std::fs::remove_file(&caption).unwrap();
    f.repo.materialize_desktop_artifacts().unwrap();
    assert_eq!(
        std::fs::read_to_string(&caption).unwrap(),
        "New confirmed caption."
    );
}

#[test]
fn legacy_v1_catalog_migrates_with_records_intact() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("v1.sqlite3");
    let connection = rusqlite::Connection::open(&path).unwrap();
    let migration = include_str!("migrations/001_collections.sql");
    connection.execute_batch(migration).unwrap();
    use sha2::Sha256;
    connection
        .execute(
            "INSERT INTO schema_migrations(version,checksum) VALUES(1,?1)",
            [format!(
                "{:x}",
                Sha256::digest(migration.replace("\r\n", "\n").as_bytes())
            )],
        )
        .unwrap();
    connection.execute("INSERT INTO collections(provider,source_tag_id,category,tag,remote_post_count) VALUES('danbooru',1,4,'character',42)",[]).unwrap();
    drop(connection);
    let repo = SqliteCatalog::open(&path).unwrap();
    assert_eq!(
        repo.list().unwrap()[0].source.as_ref().unwrap().post_count,
        42
    );
    assert!(repo.list_media().unwrap().is_empty());
    let version: i64 = repo
        .connection
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 8);
}

#[test]
fn ai_local_http_round_trip_protects_names_and_isolates_caption() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    f.repo
        .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let media = f.repo.list_media().unwrap().remove(0);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let media_id = media.id;
    let server = std::thread::spawn(move || {
        use std::io::{Read, Write};
        for mode in ["tags", "caption"] {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                let n = stream.read(&mut buffer).unwrap();
                bytes.extend_from_slice(&buffer[..n]);
                if let Some(offset) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..offset]);
                    let length: usize = headers
                        .lines()
                        .find_map(|line| {
                            line.split_once(':')
                                .filter(|(key, _)| key.eq_ignore_ascii_case("content-length"))
                                .map(|(_, value)| value.trim().parse().unwrap())
                        })
                        .unwrap();
                    if bytes.len() >= offset + 4 + length {
                        let body: serde_json::Value =
                            serde_json::from_slice(&bytes[offset + 4..offset + 4 + length])
                                .unwrap();
                        let input: serde_json::Value = serde_json::from_str(
                            body["messages"][1]["content"][0]["text"].as_str().unwrap(),
                        )
                        .unwrap();
                        let content = input.to_string();
                        assert!(
                            !content.contains("artist")
                                && !content.contains("character")
                                && !content.contains("special_term")
                        );
                        let result = if mode == "tags" {
                            serde_json::json!({"id":media_id,"tags":["scenery"]})
                        } else {
                            serde_json::json!({"id":media_id,"caption":"A landscape scene."})
                        };
                        let response=serde_json::json!({"choices":[{"message":{"content":serde_json::json!({"schema":"bdm-text-v1","items":[result]}).to_string()}}]}).to_string();
                        write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",response.len(),response).unwrap();
                        break;
                    }
                }
            }
        }
    });
    let mut profile = crate::ai::AiProfile {
        source_tag_categories: None,
        id: "local-test".into(),
        endpoint: format!("http://{address}/v1"),
        model: "test".into(),
        group: String::new(),
        credentials: None,
        settings: Default::default(),
        max_concurrency: 2,
        upload_approval: None,
        artist_tag_format: "legacy".into(),
        character_tag_format: "plain".into(),
    };
    profile.upload_approval = Some(crate::ai::UploadApproval {
        profile_id: profile.id.clone(),
        endpoint: profile.endpoint.clone(),
        model: profile.model.clone(),
        settings: profile.settings.clone(),
        ids: std::collections::BTreeSet::from([media.id]),
    });
    let raw = std::fs::read(media.path.with_extension("raw_tags.txt")).unwrap();
    let mut tags = f.repo.new_workflow("optimize", vec![media.id]).unwrap();
    tags.mode = "tags".into();
    crate::ai::run(&mut f.repo, &mut tags, &profile, &cancel, |_| {}).unwrap();
    assert_eq!(tags.accepted.len(), 1);
    let tag_content = std::fs::read(media.path.with_extension("tags.txt")).unwrap();
    assert!(String::from_utf8_lossy(&tag_content).contains("@artist artist"));
    assert!(String::from_utf8_lossy(&tag_content).contains("character"));
    let mut caption = f.repo.new_workflow("optimize", vec![media.id]).unwrap();
    caption.mode = "caption".into();
    crate::ai::run(&mut f.repo, &mut caption, &profile, &cancel, |_| {}).unwrap();
    server.join().unwrap();
    assert_eq!(
        std::fs::read(media.path.with_extension("tags.txt")).unwrap(),
        tag_content
    );
    assert_eq!(
        std::fs::read(media.path.with_extension("raw_tags.txt")).unwrap(),
        raw
    );
    assert!(f
        .repo
        .list_artifacts()
        .unwrap()
        .iter()
        .any(|a| a.kind == "caption" && a.state == "complete"));
}

#[test]
fn ai_partial_batch_recovery_only_dispatches_failed_ids_and_resume_is_idempotent() {
    use std::io::{Read, Write};
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    f.repo
        .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let first = f.repo.list_media().unwrap().remove(0);
    let mut second = f.post.clone();
    second.id = 99;
    let mut decoded = image::load_from_memory(&f.provider.bytes)
        .unwrap()
        .to_rgb8();
    decoded.put_pixel(0, 0, image::Rgb([255, 255, 255]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(decoded)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    f.provider.bytes = bytes.into_inner();
    second.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
    second.file_size = f.provider.bytes.len() as u64;
    f.repo
        .import(&second, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let second = f
        .repo
        .list_media()
        .unwrap()
        .into_iter()
        .find(|m| m.id != first.id)
        .unwrap();
    let first_id = first.id;
    let second_id = second.id;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let mut seen = Vec::new();
        for attempt in 0..2 {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "missing recovery request"
                        );
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0; 4096];
            let input: serde_json::Value = loop {
                let n = stream.read(&mut buffer).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buffer[..n]);
                if let Some(offset) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    let header = String::from_utf8_lossy(&bytes[..offset]);
                    let length: usize = header
                        .lines()
                        .find_map(|line| {
                            line.split_once(':')
                                .filter(|(key, _)| key.eq_ignore_ascii_case("content-length"))
                                .map(|(_, value)| value.trim().parse().unwrap())
                        })
                        .unwrap();
                    if bytes.len() >= offset + 4 + length {
                        let body: serde_json::Value =
                            serde_json::from_slice(&bytes[offset + 4..offset + 4 + length])
                                .unwrap();
                        break serde_json::from_str(
                            body["messages"][1]["content"][0]["text"].as_str().unwrap(),
                        )
                        .unwrap();
                    }
                }
            };
            seen.push(
                input["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|row| row["id"].as_i64().unwrap())
                    .collect::<Vec<_>>(),
            );
            let id = if attempt == 0 { first_id } else { second_id };
            let response=serde_json::json!({"choices":[{"message":{"content":serde_json::json!({"schema":"bdm-text-v1","items":[{"id":id,"tags":["scenery"]}]}).to_string()}}]}).to_string();
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",response.len(),response).unwrap();
        }
        seen
    });
    let mut profile = crate::ai::AiProfile {
        source_tag_categories: None,
        id: "partial-test".into(),
        endpoint: format!("http://{address}/v1"),
        model: "test".into(),
        group: String::new(),
        credentials: None,
        settings: Default::default(),
        max_concurrency: 2,
        upload_approval: None,
        artist_tag_format: "legacy".into(),
        character_tag_format: "plain".into(),
    };
    profile.upload_approval = Some(crate::ai::UploadApproval {
        profile_id: profile.id.clone(),
        endpoint: profile.endpoint.clone(),
        model: profile.model.clone(),
        settings: profile.settings.clone(),
        ids: std::collections::BTreeSet::from([first.id, second.id]),
    });
    let mut job = f
        .repo
        .new_workflow("optimize", vec![first.id, second.id])
        .unwrap();
    job.mode = "tags".into();
    crate::ai::run(&mut f.repo, &mut job, &profile, &cancel, |_| {}).unwrap();
    assert_eq!(
        server.join().unwrap(),
        vec![vec![first.id, second.id], vec![second.id]]
    );
    assert_eq!(job.state, "completed");
    assert_eq!(job.accepted.len(), 2);
    assert!(job.deferred.is_empty());
    let count: i64 = f
        .repo
        .connection
        .query_row("SELECT count(*) FROM text_artifacts", [], |r| r.get(0))
        .unwrap();
    let mut reopened = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
    let mut job = reopened.list_workflows().unwrap().remove(0);
    // The HTTP server has exited; a correct resume makes no network request or new artifact.
    crate::ai::run(&mut reopened, &mut job, &profile, &cancel, |_| {}).unwrap();
    assert_eq!(
        count,
        reopened
            .connection
            .query_row("SELECT count(*) FROM text_artifacts", [], |r| r
                .get::<_, i64>(0))
            .unwrap()
    );
}

#[test]
fn export_reconciles_hashes_and_preserves_selected_text_format() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    f.repo
        .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let media = f.repo.list_media().unwrap().remove(0);
    f.repo.set_media_keep(media.id, true).unwrap();
    f.repo
        .write_artifact(&media, "caption", "A landscape.", "test", "complete")
        .unwrap();
    let mut job = f.repo.new_workflow("export", vec![media.id]).unwrap();
    job.mode = "caption".into();
    let destination = f.directory.path().join("导出 目录");
    crate::export::run(&mut f.repo, &mut job, &destination, &cancel, |_| {}).unwrap();
    let directory = destination.join(format!("media_{}", media.id));
    assert_eq!(
        std::fs::read_to_string(directory.join(format!("media_{}.txt", media.id))).unwrap(),
        "A landscape."
    );
    assert!(directory.join("manifest.json").is_file());
    job.cursor = 0;
    crate::export::run(&mut f.repo, &mut job, &destination, &cancel, |_| {}).unwrap();
    std::fs::write(
        directory.join(format!("media_{}.png", media.id)),
        b"corrupt",
    )
    .unwrap();
    job.cursor = 0;
    assert!(crate::export::run(&mut f.repo, &mut job, &destination, &cancel, |_| {}).is_err());
}

#[test]
fn mixed_resolution_flat_export_keeps_bytes_and_multires_is_explicit() {
    let mut f = fixture();
    let cancel = AtomicBool::new(false);
    let mut source = Vec::new();
    for (index, size) in [768, 1024, 1536, 2048].into_iter().enumerate() {
        let mut encoded = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            size,
            size,
            image::Rgb([20, 80, 140]),
        ))
        .write_to(&mut encoded, image::ImageFormat::Png)
        .unwrap();
        f.provider.bytes = encoded.into_inner();
        f.post.id = 100 + index as i64;
        f.post.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
        f.post.file_size = f.provider.bytes.len() as u64;
        f.post.image_width = size;
        f.post.image_height = size;
        f.repo
            .import(
                &f.post,
                &f.directory.path().join("library"),
                f.collection,
                576,
                &cancel,
                &f.provider,
            )
            .unwrap();
        let media = f
            .repo
            .list_media()
            .unwrap()
            .into_iter()
            .find(|m| m.post.id == f.post.id)
            .unwrap();
        f.repo.set_media_keep(media.id, true).unwrap();
        f.repo
            .write_artifact(&media, "caption", "A blue image.", "test", "complete")
            .unwrap();
        source.push((media, size, f.provider.bytes.clone()));
    }
    let ids = source
        .iter()
        .map(|(media, _, _)| media.id)
        .collect::<Vec<_>>();
    let flat = f.directory.path().join("native flat");
    let mut job = f.repo.new_workflow("export", ids.clone()).unwrap();
    job.mode = "caption".into();
    job.export_layout = "flat".into();
    crate::export::run(&mut f.repo, &mut job, &flat, &cancel, |_| {}).unwrap();
    assert_eq!(job.state, "completed");
    assert_eq!(job.accepted.len(), 4);
    for (media, size, bytes) in &source {
        let output = flat.join(format!("media_{}.png", media.id));
        assert_eq!(std::fs::read(&output).unwrap(), *bytes);
        assert_eq!(image::image_dimensions(&output).unwrap(), (*size, *size));
        assert_eq!(
            std::fs::read_to_string(output.with_extension("txt")).unwrap(),
            "A blue image."
        );
        assert!(!flat.join(size.to_string()).exists());
    }
    assert!(std::fs::read_to_string(flat.join("dataset.toml"))
        .unwrap()
        .contains("resolution = [1024, 1024]"));
    let config_manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(flat.join(".bdm-manifests/training-config.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(config_manifest["training_may_resize"], true);

    let multi = f.directory.path().join("optional copies");
    let mut job = f.repo.new_workflow("export", vec![ids[0], ids[3]]).unwrap();
    job.mode = "caption".into();
    job.export_layout = "multi-resolution".into();
    crate::export::run(&mut f.repo, &mut job, &multi, &cancel, |_| {}).unwrap();
    assert_eq!(job.accepted.len(), 2);
    assert!(!multi.join(format!("media_{}.png", ids[3])).exists());
    for resolution in bdm_domain::training::RESOLUTIONS {
        let directory = multi.join(resolution.to_string());
        assert_eq!(
            image::image_dimensions(directory.join(format!("media_{}.png", ids[3]))).unwrap(),
            (resolution, resolution)
        );
        assert_eq!(
            image::image_dimensions(directory.join(format!("media_{}.png", ids[0]))).unwrap(),
            (768, 768)
        );
        assert_eq!(
            std::fs::read_to_string(directory.join(format!("media_{}.txt", ids[3]))).unwrap(),
            "A blue image."
        );
        assert!(std::fs::read_to_string(directory.join("dataset.toml"))
            .unwrap()
            .contains(&format!("resolution = [{resolution}, {resolution}]")));
    }
    for (media, _, bytes) in source {
        assert_eq!(std::fs::read(&media.path).unwrap(), bytes);
    }
}

#[test]
fn flat_export_refreshes_owned_png_without_touching_existing_txt_or_manual_images() {
    let mut f = fixture();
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
    let media = f.repo.list_media().unwrap().remove(0);
    f.repo.set_media_keep(media.id, true).unwrap();
    let root = f.directory.path().join("flat dataset");
    let base = format!("media_{}", media.id);
    let img_path = root.join(format!("{base}.png"));
    let txt_path = root.join(format!("{base}.txt"));
    f.repo
        .write_artifact(&media, "caption", "First description.", "test", "complete")
        .unwrap();
    let mut job = f.repo.new_workflow("export", vec![media.id]).unwrap();
    job.mode = "caption".into();
    job.export_layout = "flat".into();
    crate::export::run(&mut f.repo, &mut job, &root, &cancel, |_| {}).unwrap();
    assert!(img_path.is_file());
    assert_eq!(
        std::fs::read_to_string(&txt_path).unwrap(),
        "First description."
    );
    let original = std::fs::read(&img_path).unwrap();
    f.repo
        .write_artifact(
            &media,
            "caption",
            "Better description.",
            "test:2",
            "complete",
        )
        .unwrap();
    job.cursor = 0;
    crate::export::run(&mut f.repo, &mut job, &root, &cancel, |_| {}).unwrap();
    assert_eq!(
        std::fs::read_to_string(&txt_path).unwrap(),
        "First description."
    );
    assert_eq!(std::fs::read(&img_path).unwrap(), original);
    let manual_text = b"\xef\xbb\xbfManual edit\r\n\xff";
    std::fs::write(&txt_path, manual_text).unwrap();
    let crop = crate::editing::native_crop_preview(
        &media,
        bdm_domain::editing::CropRect {
            x: 16,
            y: 16,
            width: 768,
            height: 768,
        },
        &cancel,
    )
    .unwrap();
    let cropped = f.repo.commit_repair(media.id, &crop).unwrap();
    // Refreshing the image must work from the already-exported TXT alone.
    f.repo
        .connection
        .execute("DELETE FROM text_artifacts WHERE media_id=?1", [media.id])
        .unwrap();
    job.cursor = 0;
    crate::export::run(&mut f.repo, &mut job, &root, &cancel, |_| {}).unwrap();
    assert_eq!(std::fs::read(&txt_path).unwrap(), manual_text);
    assert_eq!(
        std::fs::read(&img_path).unwrap(),
        std::fs::read(&cropped.path).unwrap()
    );
    assert!(!root.join(".bdm-manifests/replaced-images").exists());
    std::fs::write(&img_path, b"Manually changed image").unwrap();
    job.cursor = 0;
    assert!(matches!(
        crate::export::run(&mut f.repo, &mut job, &root, &cancel, |_| {}),
        Err(IngestError::Integrity)
    ));
    assert_eq!(std::fs::read(&img_path).unwrap(), b"Manually changed image");
    assert_eq!(std::fs::read(&txt_path).unwrap(), manual_text);
}

#[test]
fn export_filters_redundant_character_bases_without_rewriting_reviewed_artifacts() {
    let mut f = fixture();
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
    let media = f.repo.list_media().unwrap().remove(0);
    let raw_path = media.path.with_extension("raw_tags.txt");
    let original_raw = std::fs::read(&raw_path).unwrap();
    let mut rules = f.repo.tag_rules().unwrap();
    rules
        .categories
        .extend([("base".into(), 4), ("specific".into(), 4)]);
    assert!(rules.accept_character_implication("base", "specific"));
    f.repo.save_tag_rules(&rules).unwrap();
    f.repo.set_media_keep(media.id, true).unwrap();
    for (index, source, expected) in [
        (0, "base, solo", "base, solo"),
        (1, "base, specific, another", "specific, another"),
    ] {
        // Model a saved artifact from before the relationship was discovered.
        // New writes now normalize identities; export must also filter legacy
        // reviewed content without rewriting that source artifact.
        let mut unresolved = rules.clone();
        unresolved.characters.clear();
        f.repo.save_tag_rules(&unresolved).unwrap();
        f.repo
            .write_artifact(&media, "tags", source, "ai:test", "complete")
            .unwrap();
        f.repo.save_tag_rules(&rules).unwrap();
        if index == 1 {
            f.repo.review_artifact(media.id, "tags").unwrap();
        }
        let mut job = f.repo.new_workflow("export", vec![media.id]).unwrap();
        job.mode = "tags".into();
        let destination = f.directory.path().join(format!("export-{index}"));
        crate::export::run(&mut f.repo, &mut job, &destination, &cancel, |_| {}).unwrap();
        let folder = destination.join(format!("media_{}", media.id));
        let actual =
            std::fs::read_to_string(folder.join(format!("media_{}.txt", media.id))).unwrap();
        assert_eq!(actual, expected);
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(folder.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(
            manifest["text_sha256"],
            format!("{:x}", Sha256::digest(actual.as_bytes()))
        );
        assert_eq!(
            f.repo
                .list_artifacts()
                .unwrap()
                .into_iter()
                .find(|a| a.kind == "tags")
                .unwrap()
                .content,
            source
        );
        job.cursor = 0;
        crate::export::run(&mut f.repo, &mut job, &destination, &cancel, |_| {}).unwrap();
    }
    assert_eq!(std::fs::read(raw_path).unwrap(), original_raw);
}

#[test]
#[ignore = "Runs pinned local DINOv3 model and performs real two-signal duplicate analysis on temporary synthetic images"]
fn local_dinov3_scan_preserves_single_signal_and_dual_match() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    f.repo
        .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let mut second = f.post.clone();
    second.id = 99;
    let decoded = image::load_from_memory(&f.provider.bytes)
        .unwrap()
        .to_rgb8();
    let mut output = Vec::new();
    use image::ImageEncoder;
    image::codecs::png::PngEncoder::new_with_quality(
        &mut output,
        image::codecs::png::CompressionType::Best,
        image::codecs::png::FilterType::NoFilter,
    )
    .write_image(decoded.as_raw(), 800, 800, image::ExtendedColorType::Rgb8)
    .unwrap();
    f.provider.bytes = output;
    second.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
    second.file_size = f.provider.bytes.len() as u64;
    f.repo
        .import(&second, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let ids = f.repo.list_media().unwrap().iter().map(|m| m.id).collect();
    let mut job = f.repo.new_workflow("dedup", ids).unwrap();
    crate::visual::run(
        &mut f.repo,
        &mut job,
        &root.join("missing-model"),
        &cancel,
        |_| {},
    )
    .unwrap();
    assert_eq!(f.repo.list_media().unwrap().len(), 2);
    assert_eq!(f.repo.list_candidates().unwrap().len(), 1);
    assert_eq!(job.state, "needs_model");
    job.cursor = 0;
    let model = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models/dinov3");
    crate::visual::run(&mut f.repo, &mut job, &model, &cancel, |_| {}).unwrap();
    assert_eq!(f.repo.list_media().unwrap().len(), 2);
    assert_eq!(job.dedup_removed, 0);
    let candidates = f.repo.list_candidates().unwrap();
    assert_eq!(candidates.len(), 1);
    assert!(candidates[0].dual_confirmed());
    assert_eq!(candidates[0].state, "pending");
    assert_eq!(job.state, "completed");
}

#[test]
fn legacy_deletion_journal_does_not_resume_on_open_or_a_different_deletion() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    f.repo
        .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let original = f.repo.list_media().unwrap().remove(0);
    let before = std::fs::read(&original.path).unwrap();
    let raw = std::fs::read(original.path.with_extension("raw_tags.txt")).unwrap();
    // Legacy journals use the same shape for automatic and manually confirmed
    // deletion, so no old pending entry can establish current human consent.
    f.repo
        .connection
        .execute(
            "INSERT INTO deletion_journal VALUES(?1,?2)",
            rusqlite::params![original.id, serde_json::to_string(&original).unwrap()],
        )
        .unwrap();
    let db = f.directory.path().join("catalog.sqlite3");
    let mut repo = SqliteCatalog::open(&db).unwrap();
    repo.recover_deletions().unwrap();
    repo.recover_deletions().unwrap();
    assert_eq!(
        repo.media_by_id(original.id).unwrap().as_ref(),
        Some(&original)
    );
    let mut second = f.post.clone();
    second.id += 1;
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::new(800, 800))
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    f.provider.bytes = bytes.into_inner();
    second.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
    second.file_size = f.provider.bytes.len() as u64;
    repo.import(&second, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let other = repo
        .list_media()
        .unwrap()
        .into_iter()
        .find(|m| m.id != original.id)
        .unwrap();
    repo.delete_media(
        &std::collections::BTreeSet::from([other.id]),
        None,
        "explicit synthetic review",
    )
    .unwrap();
    assert!(!other.path.exists());
    assert_eq!(
        repo.media_by_id(original.id).unwrap().as_ref(),
        Some(&original)
    );
    assert_eq!(std::fs::read(&original.path).unwrap(), before);
    assert_eq!(
        std::fs::read(original.path.with_extension("raw_tags.txt")).unwrap(),
        raw
    );
    assert_eq!(repo.held_deletion_ids().unwrap(), vec![original.id]);
    let count: i64 = repo
        .connection
        .query_row(
            "SELECT count(*) FROM audit_log WHERE action='legacy_deletion_held'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
    let ids = std::collections::BTreeSet::from([original.id]);
    assert!(repo
        .delete_media(&ids, None, "do not overwrite pending recovery")
        .is_err());
    assert_eq!(
        repo.keep_interrupted_deletion(original.id, "stale"),
        Err(IngestError::Integrity)
    );
    std::fs::write(&original.path, b"externally changed").unwrap();
    assert_eq!(
        repo.keep_interrupted_deletion(original.id, &original.sha256),
        Err(IngestError::Integrity)
    );
    assert_eq!(repo.held_deletion_ids().unwrap(), vec![original.id]);
    std::fs::write(&original.path, &before).unwrap();
    repo.keep_interrupted_deletion(original.id, &original.sha256)
        .unwrap();
    assert!(repo.held_deletion_ids().unwrap().is_empty());
    assert_eq!(std::fs::read(&original.path).unwrap(), before);
}

#[test]
fn deletion_refuses_untracked_files_and_changed_original_before_journaling() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    f.repo
        .import(
            &f.post,
            &root,
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    let original = f.repo.list_media().unwrap().remove(0);
    let ids = std::collections::BTreeSet::from([original.id]);
    let unknown = original.path.with_extension("user-copy.txt");
    std::fs::write(&unknown, b"not owned by BDM").unwrap();
    assert_eq!(
        f.repo.delete_media(&ids, None, "test"),
        Err(IngestError::Integrity)
    );
    assert_eq!(std::fs::read(&unknown).unwrap(), b"not owned by BDM");
    assert!(original.path.is_file());
    std::fs::remove_file(unknown).unwrap();
    std::fs::write(&original.path, b"changed after review").unwrap();
    assert_eq!(
        f.repo.delete_media(&ids, None, "test"),
        Err(IngestError::Integrity)
    );
    assert_eq!(
        std::fs::read(&original.path).unwrap(),
        b"changed after review"
    );
    assert_eq!(f.repo.list_media().unwrap(), vec![original]);
    assert!(f.repo.held_deletion_ids().unwrap().is_empty());
}

#[test]
fn desktop_startup_skips_held_missing_tags_and_external_text_without_touching_other_files() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    f.repo
        .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let held = f.repo.list_media().unwrap().remove(0);
    f.repo
        .write_artifact(&held, "caption", "legacy caption", "test", "complete")
        .unwrap();
    let mut second = f.post.clone();
    second.id += 1;
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::new(800, 800))
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    f.provider.bytes = bytes.into_inner();
    second.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
    second.file_size = f.provider.bytes.len() as u64;
    f.repo
        .import(&second, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let other = f
        .repo
        .list_media()
        .unwrap()
        .into_iter()
        .find(|m| m.id != held.id)
        .unwrap();
    let untouched = std::fs::read(other.path.with_extension("tags.txt")).unwrap();
    // Reproduce a v7 interruption after text remapping but before file removal.
    f.repo
        .connection
        .execute(
            "UPDATE text_artifacts SET media_id=?2,is_current=0 WHERE media_id=?1 AND kind='tags'",
            rusqlite::params![held.id, other.id],
        )
        .unwrap();
    f.repo
        .connection
        .execute(
            "INSERT INTO deletion_journal VALUES(?1,?2)",
            rusqlite::params![held.id, serde_json::to_string(&held).unwrap()],
        )
        .unwrap();
    std::fs::write(held.path.with_extension("tags.txt"), b"manual tags").unwrap();
    std::fs::write(held.path.with_extension("txt"), b"manual caption").unwrap();
    let db = f.directory.path().join("catalog.sqlite3");
    let mut repo = SqliteCatalog::open(&db).unwrap();
    // Same recovery ordering as desktop open_catalog.
    repo.recover_imports().unwrap();
    repo.recover_repairs().unwrap();
    repo.recover_deletions().unwrap();
    repo.attach_known_collections().unwrap();
    repo.recover_import_tags().unwrap();
    repo.materialize_artifacts().unwrap();
    repo.recover_workflows().unwrap();
    assert_eq!(repo.list_media().unwrap().len(), 2);
    assert_eq!(
        std::fs::read(held.path.with_extension("tags.txt")).unwrap(),
        b"manual tags"
    );
    assert_eq!(
        std::fs::read(held.path.with_extension("txt")).unwrap(),
        b"manual caption"
    );
    assert_eq!(
        std::fs::read(other.path.with_extension("tags.txt")).unwrap(),
        untouched
    );
    assert_eq!(std::fs::read(&other.path).unwrap(), f.provider.bytes);
    assert_eq!(
        repo.keep_interrupted_deletion(held.id, &held.sha256),
        Err(IngestError::Integrity)
    );
    assert_eq!(repo.held_deletion_ids().unwrap(), vec![held.id]);
}

#[cfg(test)]
mod held_deletion_safety {
    use super::{fixture, Fixture};
    use bdm_domain::ingest::StoredMedia;
    use bdm_ports::IngestRepository;
    use image::ImageEncoder;
    use md5::{Digest, Md5};
    use rusqlite::params;
    use std::collections::BTreeSet;
    use std::{fs, sync::atomic::AtomicBool};
    #[test]
    fn manual_pair_must_not_drop_newer_sidecar() {
        let (mut f, a, b) = pair();
        let candidate = bdm_domain::dedup::DuplicateCandidate {
            first: a.id,
            second: b.id,
            phash_distance: Some(0),
            cosine: Some(1.0),
            category: None,
            model_version: Some("fixture".into()),
            state: "pending".into(),
        };
        f.repo.save_candidate(&candidate).unwrap();
        let hashes = [a.sha256.clone(), b.sha256.clone()];
        let caption = b.path.with_extension("txt");
        fs::write(&caption, b"only copy of human edit").unwrap();
        let result = f.repo.resolve_candidate(&candidate, &hashes, Some(a.id));
        assert!(
            result.is_err()
                && fs::read(&caption).is_ok_and(|c| c == b"only copy of human edit")
                && b.path.is_file(),
            "rejected={}, caption_exists={}, image_exists={}",
            result.is_err(),
            caption.exists(),
            b.path.exists()
        );
    }

    #[test]
    fn interrupted_staging_restores_only_to_a_vacant_directory_and_keeps_review_hold() {
        let (mut f, a, _) = pair();
        let nonce = "d".repeat(32);
        let dir = a.path.parent().unwrap();
        let stage = dir.with_file_name(format!(".bdm-delete-{nonce}"));
        let original = fs::read(&a.path).unwrap();
        let intent = serde_json::json!({"StagedV2":[a,nonce]});
        f.repo
            .connection
            .execute(
                "INSERT INTO deletion_journal VALUES(?1,?2)",
                params![a.id, intent.to_string()],
            )
            .unwrap();
        fs::rename(dir, &stage).unwrap();
        fs::create_dir(dir).unwrap();
        fs::write(&a.path, b"replacement").unwrap();
        assert!(f.repo.recover_deletions().is_err());
        assert_eq!(fs::read(&a.path).unwrap(), b"replacement");
        fs::remove_file(&a.path).unwrap();
        fs::remove_dir(dir).unwrap();
        f.repo.recover_deletions().unwrap();
        f.repo.recover_deletions().unwrap();
        assert_eq!(fs::read(&a.path).unwrap(), original);
        assert_eq!(f.repo.held_deletion_ids().unwrap(), vec![a.id]);
        assert!(!stage.exists());
    }

    #[test]
    fn late_commit_failure_must_not_orphan_media() {
        let (mut f, a, _b) = pair();
        // 隔离测试库：仅模拟一个在 COMMIT 阶段才生效的引用约束。
        f.repo.connection.execute_batch("CREATE TABLE qa58_ref(media_id INTEGER REFERENCES media(id) DEFERRABLE INITIALLY DEFERRED)").unwrap();
        f.repo
            .connection
            .execute("INSERT INTO qa58_ref VALUES(?1)", [a.id])
            .unwrap();
        let original = fs::read(&a.path).unwrap();
        let result = f
            .repo
            .delete_media(&BTreeSet::from([a.id]), None, "synthetic QA");
        assert!(result.is_err());
        assert!(f.repo.media_by_id(a.id).unwrap().is_some());
        f.repo.recover_deletions().unwrap();
        let held = f.repo.held_deletion_ids().unwrap();
        assert!(
            fs::read(&a.path).is_ok_and(|bytes| bytes == original),
            "database rolled back, held={held:?}, original_exists={}",
            a.path.exists()
        );
    }
    fn pair() -> (Fixture, StoredMedia, StoredMedia) {
        let mut f = fixture();
        let dir = f.directory.path().join("library");
        let cancel = AtomicBool::new(false);
        f.repo
            .import(&f.post, &dir, f.collection, 800, &cancel, &f.provider)
            .unwrap();
        let a = f.repo.list_media().unwrap().remove(0);
        let image = image::load_from_memory(&f.provider.bytes)
            .unwrap()
            .to_rgb8();
        let mut out = Vec::new();
        image::codecs::png::PngEncoder::new_with_quality(
            &mut out,
            image::codecs::png::CompressionType::Best,
            image::codecs::png::FilterType::NoFilter,
        )
        .write_image(image.as_raw(), 800, 800, image::ExtendedColorType::Rgb8)
        .unwrap();
        f.provider.bytes = out;
        let mut next = f.post.clone();
        next.id += 1;
        next.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
        next.file_size = f.provider.bytes.len() as u64;
        f.repo
            .import(&next, &dir, f.collection, 800, &cancel, &f.provider)
            .unwrap();
        let b = f
            .repo
            .list_media()
            .unwrap()
            .into_iter()
            .find(|m| m.id != a.id)
            .unwrap();
        assert_ne!(a.sha256, b.sha256);
        (f, a, b)
    }

    fn source_owner(f: &Fixture, m: &StoredMedia) -> i64 {
        f.repo
            .connection
            .query_row(
                "SELECT media_id FROM media_sources WHERE provider='danbooru' AND post_id=?1",
                [m.post.id],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn legacy_remap(f: &mut Fixture, a: &StoredMedia, b: &StoredMedia) {
        // 仅构造旧版异常退出的起点。实际恢复、写入和解除挂起均调用业务接口。
        let tx = f.repo.connection.transaction().unwrap();
        tx.execute("INSERT OR IGNORE INTO collection_media SELECT collection_id,?2 FROM collection_media WHERE media_id=?1",params![a.id,b.id]).unwrap();
        tx.execute(
            "UPDATE media_sources SET media_id=?2 WHERE media_id=?1",
            params![a.id, b.id],
        )
        .unwrap();
        tx.execute(
            "UPDATE text_artifacts SET is_current=0,media_id=?2 WHERE media_id=?1",
            params![a.id, b.id],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO deletion_journal VALUES(?1,?2)",
            params![a.id, serde_json::to_string(a).unwrap()],
        )
        .unwrap();
        tx.commit().unwrap();
        f.repo.recover_deletions().unwrap();
        assert_eq!(f.repo.held_deletion_ids().unwrap(), vec![a.id]);
        assert_eq!(source_owner(f, a), b.id);
    }

    #[test]
    fn held_tags_must_survive_normalization() {
        let (mut f, a, b) = pair();
        legacy_remap(&mut f, &a, &b);
        let tags = a.path.with_extension("tags.txt");
        fs::write(&tags, b"only copy of manual tags").unwrap();
        f.repo.recover_import_tags().unwrap();
        f.repo.materialize_artifacts().unwrap();
        assert_eq!(fs::read(&tags).unwrap(), b"only copy of manual tags");
        let _ = f.repo.normalize_media(&a);
        assert!(
            fs::read(&tags).is_ok_and(|t| t == b"only copy of manual tags"),
            "held manual tags changed"
        );
    }

    #[test]
    fn legacy_remap_must_not_be_cleared_by_recreating_tags() {
        let (mut f, a, b) = pair();
        let original_tags = fs::read_to_string(a.path.with_extension("tags.txt")).unwrap();
        legacy_remap(&mut f, &a, &b);
        // Simulate a prior repair that already recreated matching metadata and
        // sidecars, but did not undo the separate source reassignment.
        f.repo
            .connection
            .execute(
                "INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state)
                 VALUES(?1,'tags',?2,?3,'fixture','complete')",
                params![a.id, original_tags, "test-fixture"],
            )
            .unwrap();
        let result = f.repo.keep_interrupted_deletion(a.id, &a.sha256);
        assert_eq!(source_owner(&f, &a), b.id);
        let held = f.repo.held_deletion_ids().unwrap();
        assert!(
            result.is_err() && held.contains(&a.id),
            "released={}, held={held:?}, source still mapped to another image",
            result.is_ok()
        );
    }
}

#[test]
fn incremental_discovery_and_multi_person_override_control_export_and_repair() {
    struct MockImplicationProvider;
    impl bdm_ports::TagProvider for MockImplicationProvider {
        fn lookup(&self, name: &str) -> Result<Option<SourceTag>, bdm_ports::CatalogError> {
            Ok(Some(SourceTag {
                provider: bdm_domain::sources::SourceProvider::Danbooru,
                id: 42,
                name: name.into(),
                category: 4,
                post_count: 100,
            }))
        }

        fn character_implications(
            &self,
            name: &str,
        ) -> Result<Vec<String>, bdm_ports::CatalogError> {
            Ok(if name == "kay_(arknights)" {
                vec!["ceobe_(arknights)".into()]
            } else {
                Vec::new()
            })
        }
    }

    let mut f = fixture();
    let cancel = AtomicBool::new(false);
    f.post.tag_string = "ceobe_(arknights) kay_(arknights) 2girls".into();
    f.post.tag_string_character = "ceobe_(arknights) kay_(arknights)".into();
    f.post.tag_string_general = "2girls".into();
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
    let media = f.repo.list_media().unwrap().remove(0);
    f.repo.set_media_keep(media.id, true).unwrap();

    let scope = BTreeSet::from(["kay_(arknights)".into()]);
    let first = f
        .repo
        .discover_character_implications(
            &MockImplicationProvider,
            Some(&scope),
            false,
            false,
            false,
        )
        .unwrap();
    assert_eq!(first.checked, 1);
    assert_eq!(
        first.proposed,
        vec![("ceobe_(arknights)".into(), "kay_(arknights)".into())]
    );
    assert_eq!(first.pending_total, 1);

    let second = f
        .repo
        .discover_character_implications(
            &MockImplicationProvider,
            Some(&scope),
            false,
            false,
            false,
        )
        .unwrap();
    assert_eq!(second.checked, 0);
    assert_eq!(second.skipped_cached, 1);

    let mut rules = f.repo.tag_rules().unwrap();
    assert_eq!(
        rules.confirm_character_relation("ceobe_(arknights)", "kay_(arknights)"),
        Ok(true)
    );
    f.repo.save_tag_rules(&rules).unwrap();

    f.repo
        .write_artifact(
            &media,
            "caption",
            "ceobe (arknights), kay (arknights), Two girls eating waffles.",
            "ai:test",
            "complete",
        )
        .unwrap();
    let preview = f.repo.repair_character_outputs(&[media.id], true).unwrap();
    assert_eq!(preview["files_written"], 0);
    assert_eq!(preview["items"][0]["needs_character_review"], true);

    let check = f
        .repo
        .set_media_character_override(
            media.id,
            BTreeSet::from(["ceobe_(arknights)".into()]),
            BTreeSet::new(),
        )
        .unwrap();
    assert!(check.ambiguous_bases.is_empty());
    assert_eq!(
        check.preserved_bases,
        BTreeSet::from(["ceobe_(arknights)".into()])
    );

    let mut job = f.repo.new_workflow("export", vec![media.id]).unwrap();
    job.mode = "caption".into();
    let dest_keep = f.directory.path().join("export-keep");
    crate::export::run(&mut f.repo, &mut job, &dest_keep, &cancel, |_| {}).unwrap();
    let exported_keep = std::fs::read_to_string(
        dest_keep
            .join(format!("media_{}", media.id))
            .join(format!("media_{}.txt", media.id)),
    )
    .unwrap();
    assert_eq!(
        exported_keep,
        "ceobe (arknights), kay (arknights), Two girls eating waffles."
    );

    f.repo
        .set_media_character_override(
            media.id,
            BTreeSet::new(),
            BTreeSet::from(["ceobe_(arknights)".into()]),
        )
        .unwrap();
    let applied = f.repo.repair_character_outputs(&[media.id], true).unwrap();
    assert_eq!(applied["files_written"], 2);
    assert_eq!(
        f.repo
            .list_artifacts()
            .unwrap()
            .into_iter()
            .find(|a| a.media_id == media.id && a.kind == "caption")
            .unwrap()
            .content,
        "kay (arknights), Two girls eating waffles."
    );
    assert_eq!(
        f.repo
            .list_artifacts()
            .unwrap()
            .into_iter()
            .find(|a| a.media_id == media.id && a.kind == "tags")
            .unwrap()
            .content,
        "kay_(arknights), 2girls"
    );
}

#[test]
fn group_review_checks_every_selected_file_and_only_removes_explicit_ids() {
    use bdm_domain::dedup::{DuplicateCandidate, ReviewKind};
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    for value in 1..=4 {
        let image = image::RgbImage::from_pixel(800, 800, image::Rgb([value, 2, 3]));
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        f.provider.bytes = bytes.into_inner();
        f.post.id += 1;
        f.post.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
        f.post.file_size = f.provider.bytes.len() as u64;
        f.repo
            .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
            .unwrap();
    }
    let mut rows = f.repo.list_media().unwrap();
    rows.sort_by_key(|m| m.id);
    let pairs: Vec<_> = rows
        .windows(2)
        .map(|w| DuplicateCandidate {
            first: w[0].id,
            second: w[1].id,
            phash_distance: Some(6),
            cosine: Some(0.99),
            model_version: Some("fixture".into()),
            category: Some(ReviewKind::Variant),
            state: "pending".into(),
        })
        .collect();
    for pair in &pairs {
        f.repo.save_candidate(pair).unwrap();
    }
    let hashes: std::collections::BTreeMap<_, _> =
        rows.iter().map(|m| (m.id, m.sha256.clone())).collect();
    let keep = rows[0].id;
    let remove = BTreeSet::from([rows[1].id, rows[3].id]);
    let mut stale = hashes.clone();
    stale.insert(rows[3].id, "stale".into());
    assert!(f
        .repo
        .resolve_visual_group(&pairs, &stale, keep, &remove)
        .is_err());
    assert!(f
        .repo
        .resolve_visual_group(&pairs[..1], &hashes, keep, &remove)
        .is_err());
    assert!(rows.iter().all(|m| m.path.is_file()));
    f.repo
        .resolve_visual_group(&pairs, &hashes, keep, &remove)
        .unwrap();
    assert_eq!(f.repo.list_media().unwrap().len(), 2);
    for row in rows {
        assert_eq!(row.path.is_file(), !remove.contains(&row.id));
    }
}
