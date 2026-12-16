use super::*;
use crate::{
    agent::{
        control_params::DownloadRequest,
        tests::{fixture, ok, service},
        AgentServer,
    },
    workflow_tests::Fixture,
};
use bdm_domain::ingest::SourcePost;
use bdm_ports::{IngestRepository, MediaProvider};
use rmcp::handler::server::wrapper::Parameters;
use std::{cell::Cell, path::Path, sync::atomic::AtomicBool};

fn submit_first(f: &Fixture, mode: &str) -> i64 {
    ok(
        &service(f, true),
        "download_submit",
        json!({
            "collection_id": f.collection, "request_id":"first", "source":mode,
            "minimum_short_side":700
        }),
    )["download_id"]
        .as_i64()
        .unwrap()
}

fn args(f: &Fixture, download: i64, request: &str, source: &str) -> Value {
    json!({"collection_id":f.collection,"request_id":request,"source":source,"download_id":download})
}

fn refresh(f: &Fixture, download: i64, request: &str, source: &str) -> Value {
    ok(
        &service(f, true),
        "download_refresh",
        args(f, download, request, source),
    )
}

fn post(f: &Fixture, id: i64, provider: SourceProvider) -> SourcePost {
    SourcePost {
        id,
        provider,
        ..f.post.clone()
    }
}

fn load(f: &Fixture, id: i64) -> IngestJob {
    f.repo
        .list_jobs()
        .unwrap()
        .into_iter()
        .find(|j| j.id == id)
        .unwrap()
}

// Only provider I/O and daemon ownership are fixtures. Use the same SQLite
// repository, downstream application use case and per-post checkpoints as the daemon.
fn run(f: &mut Fixture, id: i64, provider: &dyn MediaProvider) -> IngestJob {
    let mut job = load(f, id);
    bdm_application::ingest::run(
        provider,
        &mut f.repo,
        &mut job,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    f.repo
        .connection
        .execute(
            "UPDATE agent_downloads SET state=?2 WHERE id=?1",
            params![id, job.state],
        )
        .unwrap();
    job
}

struct Source {
    posts: Vec<SourcePost>,
    page_size: usize,
    page_calls: Cell<usize>,
    file_calls: Cell<usize>,
    bytes: Vec<u8>,
    fail: bool,
}

impl Source {
    fn new(f: &Fixture, posts: Vec<SourcePost>) -> Self {
        Self {
            posts,
            page_size: 2,
            page_calls: Cell::new(0),
            file_calls: Cell::new(0),
            bytes: f.provider.bytes.clone(),
            fail: false,
        }
    }
}

impl MediaProvider for Source {
    fn posts(&self, _: &str, before: Option<i64>) -> Result<Vec<SourcePost>, IngestError> {
        self.page_calls.set(self.page_calls.get() + 1);
        Ok(self
            .posts
            .iter()
            .filter(|p| before.is_none_or(|id| p.id < id))
            .take(self.page_size)
            .cloned()
            .collect())
    }

    fn download(&self, _: &SourcePost, path: &Path, _: &AtomicBool) -> Result<(), IngestError> {
        self.file_calls.set(self.file_calls.get() + 1);
        if self.fail {
            return Err(IngestError::InvalidUrl);
        }
        std::fs::write(path, &self.bytes).map_err(|_| IngestError::Storage)
    }
}

#[test]
fn refresh_reuses_committed_scope_stops_at_newest_and_carries_empty_boundary() {
    let (mut f, _, _) = fixture();
    let first = submit_first(&f, "safebooru");
    let mut newest = f.post.clone();
    newest.id = 101;
    newest.is_deleted = true;
    let source = Source::new(&f, vec![newest.clone(), f.post.clone()]);
    let completed = run(&mut f, first, &source);
    assert_eq!(completed.before_id, Some(100));
    assert_eq!(completed.progress.skipped, 1);
    assert_eq!(completed.progress.duplicates, 1);
    assert_eq!(source.file_calls.get(), 0);
    assert!(!serde_json::to_value(&completed).unwrap()["progress"]
        .as_object()
        .unwrap()
        .contains_key("refresh"));

    let update = refresh(&f, first, "second", "safebooru");
    let id = update["download_id"].as_i64().unwrap();
    assert_eq!(update["refresh"]["after_post_id"], 101);
    let queued = load(&f, id);
    assert_eq!(queued.minimum_short_side, 700);
    assert_eq!(queued.source_mode, DownloadSource::Safebooru);
    assert_eq!(queued.provider, SourceProvider::Danbooru);
    assert_eq!(queued.before_id, None);
    assert_eq!(load(&f, first).progress.next_refresh_id, Some(id));
    assert_eq!(
        refresh(&f, first, "second", "safedanbooru")["download_id"],
        id
    );
    assert!(
        service(&f, true)
            .execute(
                "download_refresh",
                args(&f, first, "competing", "safebooru")
            )
            .is_error
    );
    assert!(
        service(&f, true)
            .execute("download_refresh", args(&f, id, "third", "safebooru"))
            .is_error
    );
    for action in ["pause", "resume"] {
        ok(
            &service(&f, true),
            "download_control",
            json!({"download_id":id,"action":action}),
        );
        assert_eq!(load(&f, id).progress.refresh, queued.progress.refresh);
    }
    let source = Source::new(&f, vec![newest, f.post.clone()]);
    let empty = run(&mut f, id, &source);
    assert_eq!(empty.progress.examined, 0);
    assert_eq!(empty.before_id, None);
    assert_eq!(source.page_calls.get(), 1);
    assert_eq!(source.file_calls.get(), 0);
    let next = refresh(&f, id, "third", "safebooru");
    assert_eq!(next["refresh"]["after_post_id"], 101);
    let source = Source::new(
        &f,
        vec![
            post(&f, 105, SourceProvider::Danbooru),
            post(&f, 104, SourceProvider::Danbooru),
            post(&f, 103, SourceProvider::Danbooru),
            post(&f, 100, SourceProvider::Danbooru),
            post(&f, 90, SourceProvider::Danbooru),
        ],
    );
    let third = next["download_id"].as_i64().unwrap();
    let saved = run(&mut f, third, &source);
    assert_eq!(saved.progress.examined, 3);
    assert_eq!(saved.before_id, Some(103));
    assert_eq!(source.page_calls.get(), 2);
    assert_eq!(f.repo.list_media().unwrap().len(), 1);
    assert_eq!(
        refresh(&f, third, "fourth", "safebooru")["refresh"]["after_post_id"],
        105
    );
}

#[test]
fn refresh_rejects_failed_or_changed_scope_and_preserves_retry_floor() {
    let (mut f, _, _) = fixture();
    let first = submit_first(&f, "gelbooru");
    let source = Source::new(&f, vec![post(&f, 90, SourceProvider::Gelbooru)]);
    let completed = run(&mut f, first, &source);
    assert_eq!(completed.state, "completed");
    let expected = args(&f, first, "second", "gelbooru");
    assert!(
        service(&f, false)
            .execute("download_refresh", expected.clone())
            .is_error
    );
    for (key, value) in [
        ("collection_id", json!(f.collection + 900)),
        ("source", json!("danbooru")),
        ("source", json!("automatic")),
        ("after_post_id", json!(900)),
        ("minimum_short_side", json!(1)),
        ("request_id", json!("first")),
    ] {
        let mut invalid = expected.clone();
        invalid[key] = value;
        assert!(
            service(&f, true)
                .execute("download_refresh", invalid)
                .is_error,
            "{key}"
        );
    }
    let mut damaged = completed.clone();
    damaged.error = Some("old failure".into());
    f.repo.save_job(&damaged).unwrap();
    assert!(
        service(&f, true)
            .execute("download_refresh", expected.clone())
            .is_error
    );
    f.repo.save_job(&completed).unwrap();
    let update = ok(&service(&f, true), "download_refresh", expected);
    assert_eq!(update["refresh"]["after_post_id"], 90);
    let id = update["download_id"].as_i64().unwrap();
    let mut source = Source::new(
        &f,
        vec![
            post(&f, 91, SourceProvider::Gelbooru),
            post(&f, 90, SourceProvider::Gelbooru),
        ],
    );
    source.fail = true;
    let deferred = run(&mut f, id, &source);
    assert_eq!(deferred.state, "deferred");
    assert_eq!(deferred.progress.failed, 1);
    assert!(
        service(&f, true)
            .execute("download_refresh", args(&f, id, "third", "gelbooru"))
            .is_error
    );
    ok(
        &service(&f, true),
        "download_control",
        json!({"download_id":id,"action":"retry"}),
    );
    source.fail = false;
    let saved = run(&mut f, id, &source);
    assert_eq!(saved.progress.failed, 0);
    assert_eq!(saved.progress.examined, 1);
    assert_eq!(saved.state, "completed");
    assert_eq!(
        refresh(&f, id, "third", "gelbooru")["refresh"]["after_post_id"],
        91
    );
}

#[test]
fn refresh_does_not_advance_across_pause_or_general_only_violation() {
    let (mut f, _, _) = fixture();
    let first = submit_first(&f, "safebooru");
    let initial = Source::new(&f, vec![f.post.clone()]);
    run(&mut f, first, &initial);
    let id = refresh(&f, first, "second", "safebooru")["download_id"]
        .as_i64()
        .unwrap();
    let mut unsafe_post = f.post.clone();
    unsafe_post.rating = "e".into();
    let source = Source::new(
        &f,
        vec![post(&f, 104, SourceProvider::Danbooru), unsafe_post],
    );
    let mut job = load(&f, id);
    let result = bdm_application::ingest::run(
        &source,
        &mut f.repo,
        &mut job,
        &AtomicBool::new(false),
        |_| {},
    );
    assert!(matches!(
        result,
        Err(IngestError::Catalog(
            bdm_ports::CatalogError::InvalidResponse
        ))
    ));
    assert_eq!(job.before_id, None);
    assert_eq!(source.file_calls.get(), 0);
    let source = Source::new(
        &f,
        vec![
            post(&f, 104, SourceProvider::Danbooru),
            post(&f, 103, SourceProvider::Danbooru),
            f.post.clone(),
        ],
    );
    let stop = AtomicBool::new(false);
    let result = bdm_application::ingest::run(&source, &mut f.repo, &mut job, &stop, |j| {
        if j.progress.examined == 1 {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    });
    assert!(matches!(result, Err(IngestError::Cancelled)));
    assert_eq!(load(&f, id).before_id, Some(104));
    let completed = run(&mut f, id, &source);
    assert_eq!(completed.progress.examined, 2);
    assert_eq!(completed.before_id, Some(103));
    assert_eq!(
        refresh(&f, id, "third", "safebooru")["refresh"]["after_post_id"],
        104
    );
}

#[test]
fn refresh_typed_mcp_replays_across_clients_and_rolls_back_failure() {
    let (mut f, _, _) = fixture();
    let first = submit_first(&f, "danbooru");
    let empty = Source::new(&f, vec![]);
    run(&mut f, first, &empty);
    let input = args(&f, first, "second", "danbooru");
    let path = f.directory.path();
    let server = AgentServer::open(
        &path.join("catalog.sqlite3"),
        path,
        &path.join("library"),
        true,
    )
    .unwrap();
    let request: DownloadRequest =
        serde_json::from_value(json!({"operation":"download_refresh","input":input})).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    f.repo
        .connection
        .execute_batch(
            "CREATE TRIGGER abort_refresh BEFORE UPDATE ON ingest_jobs
         WHEN json_extract(new.metadata,'$.progress.next_refresh_id') IS NOT NULL
         BEGIN SELECT RAISE(ABORT, 'injected successor failure'); END;",
        )
        .unwrap();
    let fail = rt.block_on(server.bdm_download(Parameters(request.clone())));
    assert_eq!(serde_json::to_value(fail).unwrap()["isError"], true);
    assert_eq!(f.repo.list_jobs().unwrap().len(), 1);
    assert_eq!(load(&f, first).progress.next_refresh_id, None);
    f.repo
        .connection
        .execute_batch("DROP TRIGGER abort_refresh")
        .unwrap();
    let reply = rt.block_on(server.bdm_download(Parameters(request)));
    let reply = serde_json::to_value(reply).unwrap();
    assert_ne!(reply["isError"], true);
    let receipt: Value =
        serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(receipt["refresh"]["after_post_id"], 0);
    let replay = ok(&service(&f, true), "download_refresh", input);
    assert_eq!(replay["replayed"], true);
    assert_eq!(receipt["download_id"], replay["download_id"]);
    assert_eq!(f.repo.list_jobs().unwrap().len(), 2);
}

#[test]
fn interrupted_outcome_does_not_double_count_or_redownload_a_committed_source() {
    let (mut f, _, _) = fixture();
    let first = submit_first(&f, "danbooru");
    let initial = Source::new(&f, vec![f.post.clone()]);
    run(&mut f, first, &initial);
    let id = refresh(&f, first, "second", "danbooru")["download_id"]
        .as_i64()
        .unwrap();
    let source = Source::new(
        &f,
        vec![post(&f, 110, SourceProvider::Danbooru), f.post.clone()],
    );
    f.repo
        .connection
        .execute_batch(
            "CREATE TRIGGER abort_outcome BEFORE INSERT ON ingest_outcomes
         BEGIN SELECT RAISE(ABORT, 'injected outcome failure'); END;",
        )
        .unwrap();
    let mut job = load(&f, id);
    assert!(bdm_application::ingest::run(
        &source,
        &mut f.repo,
        &mut job,
        &AtomicBool::new(false),
        |_| {}
    )
    .is_err());
    let failed = load(&f, id);
    assert_eq!(failed.state, "failed");
    assert_eq!(failed.before_id, None);
    assert_eq!(failed.progress.examined, 0);
    assert_eq!(failed.progress.duplicates, 0);
    assert_eq!(source.file_calls.get(), 1);
    f.repo
        .connection
        .execute_batch("DROP TRIGGER abort_outcome")
        .unwrap();
    let recovered = run(&mut f, id, &source);
    assert_eq!(source.file_calls.get(), 1);
    assert_eq!(recovered.progress.examined, 1);
    assert_eq!(recovered.progress.duplicates, 1);
    assert_eq!(
        refresh(&f, id, "third", "danbooru")["refresh"]["after_post_id"],
        110
    );
}

#[test]
fn overlapping_character_and_tag_updates_fetch_one_new_file_and_link_both_scopes() {
    let mut f = crate::workflow_tests::fixture();
    std::fs::create_dir(f.directory.path().join("library")).unwrap();
    let first = submit_first(&f, "danbooru");
    let query = ok(
        &service(&f, true),
        "download_query_submit",
        json!({"query":"scenery character","request_id":"query","source":"danbooru"}),
    );
    let query_id = query["download_id"].as_i64().unwrap();
    let collection = query["collection_id"].as_i64().unwrap();
    assert_ne!(collection, f.collection);
    let mut previous = post(&f, 90, SourceProvider::Danbooru);
    previous.is_deleted = true;
    let initial = Source::new(&f, vec![previous.clone()]);
    for id in [first, query_id] {
        assert_eq!(run(&mut f, id, &initial).progress.skipped, 1);
    }
    let update = refresh(&f, first, "update", "danbooru");
    let query_update = ok(
        &service(&f, true),
        "download_refresh",
        json!({"download_id":query_id,"collection_id":collection,"source":"danbooru","request_id":"query-next"}),
    );
    let source = Source::new(&f, vec![f.post.clone(), previous]);
    assert_eq!(
        run(&mut f, update["download_id"].as_i64().unwrap(), &source)
            .progress
            .imported,
        1
    );
    assert_eq!(
        run(
            &mut f,
            query_update["download_id"].as_i64().unwrap(),
            &source
        )
        .progress
        .duplicates,
        1
    );
    assert_eq!(source.file_calls.get(), 1);
    let media = f.repo.list_media().unwrap();
    assert_eq!(media.len(), 1);
    assert!(media[0].collections.contains(&collection));
    assert!(media[0].collections.contains(&f.collection));
    assert_eq!(media[0].post, f.post);
    assert_eq!(std::fs::read(&media[0].path).unwrap(), source.bytes);
}
