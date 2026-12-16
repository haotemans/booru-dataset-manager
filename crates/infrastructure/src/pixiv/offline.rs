//! Offline HTTP bodies only. Use the production provider, cursor loop, image
//! decoder, file staging and SQLite catalog; never fall back to a network call.
use super::*;
use crate::{
    catalog::SqliteCatalog,
    workflow_tests::{fixture, Fixture},
};
use bdm_application::ingest::run;
use bdm_domain::{catalog::CollectionKind, sources::DownloadSource};
use bdm_ports::{CollectionRepository, IngestRepository};
use serde_json::{json, Value};
use std::{io::Cursor, sync::Arc};

const ARTIST: &str = "test_pixiv";
const WORK_PATH: &str = "/ajax/illust/123";
const PAGES_PATH: &str = "/ajax/illust/123/pages";
const PROFILE_PATH: &str = "/ajax/user/72/profile/all";

#[derive(Default)]
pub(super) struct Transport {
    responses: BTreeMap<String, Result<Vec<u8>, IngestError>>,
    paths: RefCell<Vec<String>>,
}

impl Transport {
    pub(super) fn open(
        &self,
        request: reqwest::blocking::RequestBuilder,
    ) -> Result<Box<dyn Read>, IngestError> {
        let request = request.build().unwrap();
        let url = request.url();
        let path = url.path();
        self.paths.borrow_mut().push(path.to_owned());
        let bytes = self
            .responses
            .get(path)
            .unwrap_or_else(|| panic!("unexpected request: {path}"))
            .clone()?;
        Ok(Box::new(Cursor::new(bytes)))
    }

    fn ajax(&mut self, path: &str, body: Value) {
        self.responses.insert(
            path.into(),
            Ok(serde_json::to_vec(&json!({"body":body,"error":false})).unwrap()),
        );
    }

    fn album() -> Self {
        let mut fixture = Self::default();
        fixture.ajax(PROFILE_PATH, json!({"illusts":{"123":null,"122":null}}));
        fixture.ajax(WORK_PATH, work());
        let pages = (0..3)
            .map(|i| {
                json!({
                    "width":800, "height":800,
                    "urls":{"original":format!("https://i.pximg.net{}",image(i))}
                })
            })
            .collect();
        fixture.ajax(PAGES_PATH, Value::Array(pages));
        fixture
    }
}

fn work() -> Value {
    json!({
        "id":"123", "userId":"72", "width":800, "height":800,
        "illustType":0, "pageCount":3, "xRestrict":0, "restrict":0,
        "isUnlisted":false, "isMasked":false, "tags":{"tags":[{"tag":"桜"}]}
    })
}

fn image(i: usize) -> String {
    format!("/img-original/img/2026/01/01/00/00/00/123_p{i}.png")
}

fn provider(transport: Transport) -> PixivProvider {
    let mut provider = PixivProvider::new(72, ARTIST.into(), Some(1)).unwrap();
    provider.offline = Some(transport);
    provider
}

fn requested(p: &PixivProvider) -> Vec<String> {
    p.offline.as_ref().unwrap().paths.borrow().clone()
}

fn new_artist_job(f: &mut Fixture) -> IngestJob {
    let artist = f
        .repo
        .add(
            CollectionKind::Artist,
            &SourceTag {
                id: 72,
                name: ARTIST.into(),
                provider: SourceProvider::Pixiv,
                category: 1,
                post_count: 2,
            },
        )
        .unwrap()
        .record
        .id;
    let mut job = f
        .repo
        .new_job(
            artist,
            ARTIST.into(),
            f.directory.path().join("library"),
            800,
        )
        .unwrap();
    job.provider = SourceProvider::Pixiv;
    job.source_mode = DownloadSource::Pixiv;
    job.pixiv_max_works = Some(1);
    job
}

#[test]
fn resumed_album_finishes_only_missing_pages_after_artist_upload_and_restart() {
    let mut f = fixture();
    let mut job = new_artist_job(&mut f);
    let cancel = Arc::new(AtomicBool::new(false));
    let mut p = PixivProvider::for_job(&f.repo, &job, cancel.clone()).unwrap();
    let mut first = Transport::album();
    first
        .responses
        .insert(image(2), Ok(f.provider.bytes.clone()));
    p.offline = Some(first);
    let err = run(&p, &mut f.repo, &mut job, &cancel, |progress| {
        if progress.progress.examined == 1 {
            cancel.store(true, Ordering::Relaxed);
        }
    })
    .unwrap_err();
    assert_eq!(err, IngestError::Cancelled);
    assert_eq!(
        requested(&p),
        [PROFILE_PATH, WORK_PATH, PAGES_PATH, image(2).as_str()]
    );
    drop(f.repo);
    drop(p);
    let mut repo = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
    let mut job = repo.list_jobs().unwrap().remove(0);
    assert_eq!(job.before_id, Some(123 * PAGE_FACTOR + 2));
    let mut next = Transport::album();
    next.ajax(
        PROFILE_PATH,
        json!({"illusts":{"124":null,"123":null,"122":null}}),
    );
    for i in 0..2 {
        let mut bytes = Cursor::new(Vec::new());
        image::RgbImage::from_pixel(800, 800, image::Rgb([i as u8, 0, 0]))
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        next.responses.insert(image(i), Ok(bytes.into_inner()));
    }
    cancel.store(false, Ordering::Relaxed);
    let mut resumed = PixivProvider::for_job(&repo, &job, cancel.clone()).unwrap();
    resumed.offline = Some(next);
    run(&resumed, &mut repo, &mut job, &cancel, |_| {}).unwrap();
    assert_eq!(
        requested(&resumed),
        [
            PROFILE_PATH,
            WORK_PATH,
            PAGES_PATH,
            image(1).as_str(),
            image(0).as_str()
        ]
    );
    assert_eq!(job.state, "completed");
    assert_eq!(job.progress.imported, 3);
    let mut posts: Vec<_> = repo
        .list_media()
        .unwrap()
        .into_iter()
        .map(|m| {
            assert!(m.post.tag_string.contains("桜"));
            m.post.id
        })
        .collect();
    posts.sort_unstable();
    assert_eq!(posts, [1_230_000, 1_230_001, 1_230_002]);
}

#[test]
fn shifted_cursor_needs_persisted_outcome_and_current_listing() {
    let mut changed = Transport::album();
    changed.ajax(PROFILE_PATH, json!({"illusts":{"124":null,"123":null}}));
    let p = provider(changed);
    assert_eq!(
        p.posts(ARTIST, Some(1_230_002)),
        Err(CatalogError::AccessDenied.into())
    );
    assert_eq!(requested(&p), [PROFILE_PATH]);
    let mut gone = Transport::album();
    gone.ajax(PROFILE_PATH, json!({"illusts":{"124":null,"122":null}}));
    let mut p = provider(gone);
    p.interrupted_work = Some(123);
    assert_eq!(
        p.posts(ARTIST, Some(1_230_002)),
        Err(CatalogError::NotFound.into())
    );
    assert_eq!(requested(&p), [PROFILE_PATH]);
}

#[test]
fn saved_page_needs_current_visible_metadata_before_any_original_request() {
    let post = provider(Transport::album())
        .posts(ARTIST, None)
        .unwrap()
        .remove(0);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("unwritten.png");
    let cancel = AtomicBool::new(false);
    for (key, value, expected) in [
        ("xRestrict", json!(1), CatalogError::AccessDenied),
        ("restrict", json!(1), CatalogError::AccessDenied),
        ("isUnlisted", json!(true), CatalogError::AccessDenied),
        ("isLoginOnly", json!(true), CatalogError::AccessDenied),
        ("isMasked", json!(true), CatalogError::AccessDenied),
        ("illustType", json!(2), CatalogError::AccessDenied),
        ("userId", json!("73"), CatalogError::InvalidResponse),
        ("restrict", Value::Null, CatalogError::InvalidResponse),
    ] {
        let mut current = work();
        current[key] = value;
        let mut transport = Transport::album();
        transport.ajax(WORK_PATH, current);
        let p = provider(transport);
        assert_eq!(p.download(&post, &file, &cancel), Err(expected.into()));
        assert_eq!(requested(&p), [WORK_PATH]);
        assert!(!file.exists());
    }
    for error in [
        CatalogError::NotFound,
        CatalogError::AccessDenied,
        CatalogError::Network,
    ] {
        let mut transport = Transport::album();
        transport
            .responses
            .insert(WORK_PATH.into(), Err(error.into()));
        let p = provider(transport);
        assert_eq!(p.download(&post, &file, &cancel), Err(error.into()));
        assert_eq!(requested(&p), [WORK_PATH]);
        assert!(!file.exists());
    }
}

#[test]
fn expired_or_used_page_never_falls_back_to_a_replaced_original() {
    let mut transport = Transport::album();
    transport.responses.insert(image(2), Ok(vec![1, 2, 3]));
    let mut p = provider(transport);
    let post = p.posts(ARTIST, None).unwrap().remove(0);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("page.png");
    let cancel = AtomicBool::new(false);
    p.download(&post, &file, &cancel).unwrap();
    let mut changed = post.clone();
    changed.file_url = Some(post.file_url.as_ref().unwrap().replace("/2026/", "/2025/"));
    assert_eq!(
        p.download(&changed, &file, &cancel),
        Err(CatalogError::InvalidResponse.into())
    );
    assert_eq!(
        requested(&p),
        [
            PROFILE_PATH,
            WORK_PATH,
            PAGES_PATH,
            image(2).as_str(),
            WORK_PATH,
            PAGES_PATH
        ]
    );
    assert_eq!(std::fs::read(&file).unwrap(), [1, 2, 3]);
    let fresh = p.posts(ARTIST, None).unwrap().remove(0);
    p.issued.borrow_mut().as_mut().unwrap().expires = Instant::now();
    p.offline
        .as_mut()
        .unwrap()
        .responses
        .insert(WORK_PATH.into(), Err(CatalogError::AccessDenied.into()));
    assert_eq!(
        p.download(&fresh, &file, &cancel),
        Err(CatalogError::AccessDenied.into())
    );
    assert_eq!(requested(&p).last().unwrap(), WORK_PATH);
    assert_eq!(std::fs::read(file).unwrap(), [1, 2, 3]);
}

#[test]
fn persisted_failed_post_cannot_bypass_a_changed_privacy_setting() {
    let mut f = fixture();
    let mut job = new_artist_job(&mut f);
    let mut first = Transport::album();
    first
        .responses
        .insert(image(2), Err(IngestError::Integrity));
    let mut p = provider(first);
    let cancel = Arc::new(AtomicBool::new(false));
    let err = run(&p, &mut f.repo, &mut job, &cancel, |progress| {
        if progress.progress.examined == 1 {
            cancel.store(true, Ordering::Relaxed);
        }
    })
    .unwrap_err();
    assert_eq!(err, IngestError::Cancelled);
    let mut job = f.repo.list_jobs().unwrap().remove(0);
    let before = job.before_id;
    assert_eq!(before, Some(1_230_002));
    assert_eq!(job.failed_posts.len(), 1);
    cancel.store(false, Ordering::Relaxed);
    p = PixivProvider::for_job(&f.repo, &job, cancel.clone()).unwrap();
    let mut hidden = Transport::album();
    let mut changed = work();
    changed["restrict"] = json!(2);
    hidden.ajax(WORK_PATH, changed);
    p.offline = Some(hidden);
    assert_eq!(
        run(&p, &mut f.repo, &mut job, &cancel, |_| {}),
        Err(CatalogError::AccessDenied.into())
    );
    let saved = f.repo.list_jobs().unwrap().remove(0);
    assert_eq!(saved.state, "failed");
    assert_eq!(saved.failed_posts.len(), 1);
    assert_eq!(saved.before_id, before);
    assert_eq!(requested(&p), [WORK_PATH]);
    assert!(f.repo.list_media().unwrap().is_empty());
}

#[test]
fn desktop_recovery_verifies_the_saved_page_before_replacing_any_bytes() {
    let mut f = fixture();
    let mut album = Transport::album();
    album
        .responses
        .insert(image(2), Ok(f.provider.bytes.clone()));
    let p = provider(album);
    let post = p.posts(ARTIST, None).unwrap().remove(0);
    let cancel = AtomicBool::new(false);
    f.repo
        .import(
            &post,
            &f.directory.path().join("library"),
            f.collection,
            800,
            &cancel,
            &p,
        )
        .unwrap();
    let saved = f.repo.list_media().unwrap().remove(0);
    let mut desktop = PixivProvider::new(0, String::new(), None).unwrap();
    let mut unavailable = Transport::album();
    unavailable
        .responses
        .insert(WORK_PATH.into(), Err(CatalogError::NotFound.into()));
    desktop.offline = Some(unavailable);
    assert_eq!(
        f.repo.redownload_original(saved.id, &desktop, &cancel),
        Err(CatalogError::NotFound.into())
    );
    assert_eq!(requested(&desktop), [WORK_PATH]);
    assert_eq!(std::fs::read(&saved.path).unwrap(), f.provider.bytes);
    let mut fresh = Transport::album();
    fresh
        .responses
        .insert(image(2), Ok(f.provider.bytes.clone()));
    desktop.offline = Some(fresh);
    let recovered = f
        .repo
        .redownload_original(saved.id, &desktop, &cancel)
        .unwrap();
    assert_eq!(
        requested(&desktop),
        [WORK_PATH, PAGES_PATH, image(2).as_str()]
    );
    assert_eq!(recovered.sha256, saved.sha256);
    assert_eq!(std::fs::read(&recovered.path).unwrap(), f.provider.bytes);
}
