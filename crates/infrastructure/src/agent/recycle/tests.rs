use super::*;
use crate::{
    agent::{
        snapshot,
        tests::{fixture, ok, service, start_work},
        AgentServer,
    },
    ingest::LocalImportSpec,
};
use bdm_domain::ingest::StoredMedia;
use rmcp::handler::server::wrapper::Parameters;
use std::sync::atomic::AtomicBool;

pub(super) fn reject(s: &AgentService, m: &StoredMedia) {
    ok(s, "view", json!({"media_id":m.id}));
    ok(
        s,
        "assess",
        json!({"media_id":m.id,"expected_sha256":m.sha256,"decision":"reject","stage":"final","style":"illustration","reason":"Synthetic fixture","model":"unit-test","retained_elements":[]}),
    );
}

pub(super) fn stage(ids: &[i64]) -> Value {
    json!({"action":"stage","media_ids":ids,"actor":"test-runner","policy_version":"fixture-v1"})
}

pub(super) fn preview(s: &AgentService, mut request: Value) -> Value {
    let plan = ok(s, "recycle", request.clone());
    assert_eq!(plan["applied"], false);
    request["expected_plan_sha256"] = plan["plan_sha256"].clone();
    request
}

#[test]
fn logical_hold_survives_reopen_blocks_writes_and_restores_to_defer() {
    let (mut f, _, m) = fixture();
    let s = service(&f, true);
    let r = service(&f, false);
    let db = f.directory.path().join("catalog.sqlite3");
    let paths = [
        m.path.clone(),
        m.path.with_extension("tags.txt"),
        m.path.with_extension("txt"),
        m.thumbnail.clone(),
    ];
    let bytes = || {
        paths
            .iter()
            .map(|p| fs::read(p).unwrap())
            .collect::<Vec<_>>()
    };
    let before = bytes();
    reject(&s, &m);
    let request = preview(&r, stage(&[m.id]));
    assert_eq!(
        r.execute("recycle", request.clone()).metadata["code"],
        "read_only"
    );
    assert_eq!(snapshot(&db).unwrap().rejected.len(), 1);
    let result = ok(&s, "recycle", request.clone());
    assert_eq!(result["files_deleted"], 0);
    assert_eq!(result["items"][0]["decision"], "recycled");
    assert!(s.execute("recycle", request).is_error);
    assert!(snapshot(&db).unwrap().rejected.is_empty());
    assert_eq!(ok(&r, "list", json!({"after_id":0}))["images"], json!([]));
    assert!(
        s.execute(
            "job_submit",
            json!({"request_id":"held","mode":"annotate","media_ids":[m.id]})
        )
        .is_error
    );
    assert!(!f.repo.pending_analysis().unwrap().contains(&m.id));
    let ids = BTreeSet::from([m.id]);
    assert!(f.repo.set_media_keep(m.id, true).is_err());
    assert!(f.repo.clear_agent_rejections(&ids).is_err());
    assert!(f.repo.delete_review_scope(&ids).is_err());
    assert!(f.repo.delete_media(&ids, None, "direct").is_err());
    assert!(f
        .repo
        .write_artifact(&m, "caption", "changed", "manual", "complete")
        .is_err());
    let mut export = f.repo.new_workflow("export", vec![m.id]).unwrap();
    export.mode = "tags".into();
    let output = f.directory.path().join("export");
    crate::export::run(
        &mut f.repo,
        &mut export,
        &output,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    assert!(export.accepted.is_empty());
    assert_eq!(bytes(), before);
    drop(s);
    let reopened = service(&f, true);
    let list = ok(&reopened, "recycle", json!({"action":"list"}));
    assert_eq!(list["items"][0]["model"], "unit-test");
    assert_eq!(list["items"][0]["recycle"]["policy_version"], "fixture-v1");
    let restore = preview(
        &reopened,
        json!({"action":"restore","media_ids":[m.id],"actor":"reviewer"}),
    );
    let reply = ok(&reopened, "recycle", restore);
    assert_eq!(reply["items"][0]["decision"], "defer");
    assert_eq!(reply["items"][0]["recycle"]["restored_by"], "reviewer");
    assert_eq!(
        ok(&r, "recycle", json!({"action":"list"}))["items"],
        json!([])
    );
    assert_eq!(
        ok(
            &r,
            "list",
            json!({"after_id":0,"collection_id":f.collection})
        )["images"][0]["id"],
        m.id
    );
    let restored = f.repo.media_by_id(m.id).unwrap().unwrap();
    assert_eq!(restored.collections, m.collections);
    assert!(!restored.keep);
    assert_eq!(bytes(), before);
    assert!(snapshot(&db).unwrap().rejected.is_empty());
    f.repo.set_media_keep(m.id, true).unwrap();
}

#[test]
fn conflicting_or_stale_reviews_never_apply() {
    let (mut f, _, m) = fixture();
    let s = service(&f, true);
    assert!(s.execute("recycle", stage(&[m.id])).is_error);
    reject(&s, &m);
    let stale = preview(&s, stage(&[m.id]));
    reject(&s, &m);
    assert_eq!(
        s.execute("recycle", stale).metadata["code"],
        "annotation_conflict"
    );
    let new = preview(&s, stage(&[m.id]));
    let original = fs::read(&m.path).unwrap();
    fs::write(&m.path, b"new pixels").unwrap();
    assert_eq!(
        s.execute("recycle", new.clone()).metadata["code"],
        "stale_image"
    );
    fs::write(&m.path, original).unwrap();
    let sidecar = m.path.with_extension("txt");
    let text = fs::read(&sidecar).unwrap();
    fs::write(&sidecar, b"new manual annotation").unwrap();
    assert!(s.execute("recycle", new.clone()).is_error);
    assert_eq!(fs::read(&sidecar).unwrap(), b"new manual annotation");
    fs::write(&sidecar, text).unwrap();
    f.repo.review_artifact(m.id, "tags").unwrap();
    assert!(s.execute("recycle", new).is_error);
    assert!(s.execute("recycle", stage(&[m.id])).is_error);
    assert_eq!(
        f.repo.agent_review_value(m.id).unwrap().unwrap()["decision"],
        "reject"
    );
}

#[test]
fn outstanding_work_prevents_quarantine() {
    let (f, _, m) = fixture();
    let s = service(&f, true);
    reject(&s, &m);
    let request = preview(&s, stage(&[m.id]));
    let (_worker, _, _) = start_work(&f, m.id, "annotate");
    assert_eq!(
        s.execute("recycle", request).metadata["code"],
        "media_leased"
    );
}

#[test]
fn batch_is_atomic_paginated_and_excludes_possible_variations() {
    let (mut f, _, m) = fixture();
    let path = f.directory.path().join("second.png");
    image::RgbImage::from_pixel(96, 96, image::Rgb([71, 72, 73]))
        .save(&path)
        .unwrap();
    let second = f
        .repo
        .import_local_file(
            &f.directory.path().join("library"),
            &LocalImportSpec {
                path,
                collection_id: f.collection,
                minimum_short_side: 96,
                flatten_transparency: false,
                keep: false,
                artist: String::new(),
                character: String::new(),
                general_tags: "landscape".into(),
                rating: "g".into(),
            },
        )
        .unwrap()
        .media;
    let s = service(&f, true);
    reject(&s, &m);
    reject(&s, &second);
    let ids = [m.id, second.id];
    let request = preview(&s, stage(&ids));
    f.repo.connection.execute_batch("CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log WHEN NEW.action='recycle_stage' BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    assert!(s.execute("recycle", request.clone()).is_error);
    let db = f.directory.path().join("catalog.sqlite3");
    assert_eq!(snapshot(&db).unwrap().rejected.len(), 2);
    f.repo
        .connection
        .execute_batch("DROP TRIGGER fail_audit")
        .unwrap();
    let batch = ok(&s, "recycle", request)["batch_id"].clone();
    let page = ok(
        &s,
        "recycle",
        json!({"action":"list","batch_id":batch,"limit":1}),
    );
    assert_eq!(page["items"][0]["media_id"], m.id);
    let last = ok(
        &s,
        "recycle",
        json!({"action":"list","after_id":page["next_after_id"]}),
    );
    assert_eq!(last["items"][0]["media_id"], second.id);
    assert!(last["next_after_id"].is_null());
    let restore = preview(
        &s,
        json!({"action":"restore","batch_id":batch,"actor":"reviewer"}),
    );
    assert_eq!(
        ok(&s, "recycle", restore)["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    reject(&s, &m);
    f.repo
        .connection
        .execute(
            "INSERT INTO duplicate_candidates(first_id,second_id,metadata) VALUES(?1,?2,'{}')",
            ids,
        )
        .unwrap();
    assert!(s.execute("recycle", stage(&[m.id])).is_error);
}

#[tokio::test]
async fn typed_mcp_and_cli_service_share_holds() {
    let (f, _, m) = fixture();
    let s = service(&f, true);
    reject(&s, &m);
    let server = AgentServer::open(
        &f.directory.path().join("catalog.sqlite3"),
        f.directory.path(),
        &f.directory.path().join("library"),
        true,
    )
    .unwrap();
    let req = preview(&s, stage(&[m.id]));
    let reply = server
        .bdm_recycle(Parameters(serde_json::from_value(req).unwrap()))
        .await;
    assert_ne!(reply.is_error, Some(true));
    assert_eq!(
        ok(&s, "recycle", json!({"action":"list"}))["items"][0]["media_id"],
        m.id
    );
}

#[test]
fn scopes_fail_closed() {
    let (f, _, m) = fixture();
    let s = service(&f, true);
    for input in [
        stage(&[]),
        stage(&[m.id, m.id]),
        stage(&[1; 65]),
        json!({"action":"purge","media_ids":[m.id]}),
        json!({"action":"restore","actor":"x"}),
        json!({"action":"restore","media_ids":[m.id],"batch_id":"abc","actor":"x"}),
        json!({"action":"list","limit":0}),
        json!({"action":"list","after_id":-1}),
    ] {
        assert!(s.execute("recycle", input).is_error);
    }
}

#[test]
fn legacy_sql_cannot_demote_replace_delete_or_journal_a_hold() {
    let (f, _, m) = fixture();
    let s = service(&f, true);
    reject(&s, &m);
    ok(&s, "recycle", preview(&s, stage(&[m.id])));
    let db = Connection::open(f.directory.path().join("catalog.sqlite3")).unwrap();
    db.execute_batch("PRAGMA recursive_triggers=OFF; PRAGMA foreign_keys=OFF;")
        .unwrap();
    let original = f.repo.agent_review_value(m.id).unwrap().unwrap();
    for query in [
        "INSERT INTO deletion_journal(media_id,metadata) VALUES(?1,'{}')",
        "UPDATE agent_reviews SET decision='defer' WHERE media_id=?1",
        "UPDATE agent_reviews SET report='{}' WHERE media_id=?1",
        "DELETE FROM agent_reviews WHERE media_id=?1",
        "INSERT OR REPLACE INTO agent_reviews(media_id,image_sha256,decision,report) VALUES(?1,'bad','reject','{}')",
        "INSERT INTO agent_reviews(media_id,image_sha256,decision,report) VALUES(?1,'bad','keep','{}') ON CONFLICT(media_id) DO UPDATE SET decision=excluded.decision",
        "UPDATE media SET keep=1 WHERE id=?1",
        "DELETE FROM media WHERE id=?1",
        "INSERT OR REPLACE INTO media(id,md5,metadata) VALUES(?1,'other','{}')",
        "INSERT OR REPLACE INTO media(md5,metadata) SELECT md5,'{}' FROM media WHERE id=?1",
    ] {
        let error=db.execute(query,[m.id]).expect_err(query);
        assert!(error.to_string().contains("restore_recycled_media_first"),"{query} : {error}");
    }
    let request = preview(
        &s,
        json!({"action":"restore","media_ids":[m.id],"actor":"reviewer"}),
    );
    db.execute_batch("CREATE TRIGGER fail_restore BEFORE UPDATE ON agent_reviews WHEN NEW.decision='defer' BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    assert!(s.execute("recycle", request.clone()).is_error);
    db.execute_batch("DROP TRIGGER fail_restore").unwrap();
    assert!(db
        .execute(
            "UPDATE agent_reviews SET decision='defer' WHERE media_id=?1",
            [m.id]
        )
        .is_err());
    assert_eq!(f.repo.agent_review_value(m.id).unwrap().unwrap(), original);
    ok(&s, "recycle", request);
    reject(&s, &m);
    ok(&s, "recycle", preview(&s, stage(&[m.id])));
    assert!(db
        .execute(
            "UPDATE agent_reviews SET decision='keep' WHERE media_id=?1",
            [m.id]
        )
        .is_err());
    assert_eq!(crate::editing::hash(&m.path).unwrap(), m.sha256);
}

#[test]
fn altered_guard_ddl_fails_closed() {
    let (f, _, m) = fixture();
    let s = service(&f, true);
    reject(&s, &m);
    let request = preview(&s, stage(&[m.id]));
    f.repo.connection.execute_batch("CREATE TRIGGER bdm_recycle_guard_review_update BEFORE UPDATE ON agent_reviews BEGIN SELECT 1; END;").unwrap();
    assert!(s.execute("recycle", request).is_error);
    assert_eq!(
        f.repo.agent_review_value(m.id).unwrap().unwrap()["decision"],
        "reject"
    );
}

#[test]
fn startup_backfill_waits_for_held_media_then_resumes() {
    use bdm_ports::IngestRepository;
    let (mut f, _, m) = fixture();
    let s = service(&f, true);
    reject(&s, &m);
    ok(&s, "recycle", preview(&s, stage(&[m.id])));
    let target:i64=f.repo.connection.query_row(
        "INSERT INTO collections(provider,category,tag) VALUES('danbooru',1,'historical_artist') RETURNING id",
        [],|r|r.get(0)
    ).unwrap();
    let job = f
        .repo
        .new_job(
            target,
            "historical_artist".into(),
            f.directory.path().join("library"),
            800,
        )
        .unwrap();
    f.repo
        .record_source_outcome(job.id, &f.post, "imported")
        .unwrap();
    let mut reopened = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
    let sidecar = m.path.with_extension("tags.txt");
    let previous = fs::read(&sidecar).unwrap();
    fs::write(&sidecar, b"manual change during hold").unwrap();
    reopened.recover_imports().unwrap();
    reopened.recover_repairs().unwrap();
    reopened.recover_deletions().unwrap();
    reopened.attach_known_collections().unwrap();
    reopened.recover_import_tags().unwrap();
    reopened.materialize_artifacts().unwrap();
    reopened.recover_workflows().unwrap();
    assert_eq!(fs::read(&sidecar).unwrap(), b"manual change during hold");
    fs::write(&sidecar, previous).unwrap();
    assert_eq!(
        reopened.media_by_id(m.id).unwrap().unwrap().artist_scope,
        m.artist_scope
    );
    let restore = preview(
        &s,
        json!({"action":"restore","media_ids":[m.id],"actor":"reviewer"}),
    );
    ok(&s, "recycle", restore);
    reopened.attach_known_collections().unwrap();
    assert!(reopened
        .media_by_id(m.id)
        .unwrap()
        .unwrap()
        .artist_scope
        .contains("historical_artist"));
}

#[test]
fn desktop_five_rejections_isolate_one_broken_sidecar_and_recheck_before_commit() {
    let (mut f, _, m) = fixture();
    let mut media = vec![m];
    for i in 1..5 {
        let path = f.directory.path().join(format!("review{i}.png"));
        image::RgbImage::from_pixel(96, 96, image::Rgb([i * 40, 72, 73]))
            .save(&path)
            .unwrap();
        media.push(
            f.repo
                .import_local_file(
                    &f.directory.path().join("library"),
                    &LocalImportSpec {
                        path,
                        collection_id: f.collection,
                        minimum_short_side: 96,
                        flatten_transparency: false,
                        keep: false,
                        artist: String::new(),
                        character: String::new(),
                        general_tags: "landscape".into(),
                        rating: "g".into(),
                    },
                )
                .unwrap()
                .media,
        );
    }
    f.repo.set_media_keep(media[1].id, true).unwrap();
    f.repo.review_artifact(media[2].id, "tags").unwrap();
    let scope: Vec<_> = media.iter().map(|m| (m.id, m.sha256.clone())).collect();
    assert!(f.repo.reject_from_desktop(media[1].id, "stale").is_err());
    assert!(f.repo.media_by_id(media[1].id).unwrap().unwrap().keep);
    for (id, sha) in &scope {
        f.repo.reject_from_desktop(*id, sha).unwrap();
    }
    let db = f.directory.path().join("catalog.sqlite3");
    assert_eq!(snapshot(&db).unwrap().rejected.len(), 5);
    let reader = service(&f, false);
    let writer = service(&f, true);
    let broken = media[3].path.with_extension("txt");
    fs::remove_file(&broken).unwrap();
    let preview = reader.preview_desktop_recycle(&scope).unwrap().metadata;
    assert_eq!(preview["blocked"][0]["media_id"], media[3].id);
    assert_eq!(preview["blocked"][0]["code"], "sidecar_unavailable");
    assert_eq!(preview["items"].as_array().unwrap().len(), 4);
    let eligible: Vec<_> = scope
        .iter()
        .filter(|(id, _)| *id != media[3].id)
        .cloned()
        .collect();
    let hash = preview["plan_sha256"].as_str().unwrap().to_owned();
    assert!(writer
        .desktop_recycle_review(&scope, Some(hash.clone()))
        .is_err());
    f.repo.set_media_keep(media[4].id, true).unwrap();
    assert!(writer
        .desktop_recycle_review(&eligible, Some(hash))
        .is_err());
    assert!(f.repo.recycled_media_ids().unwrap().is_empty());
    f.repo
        .reject_from_desktop(media[4].id, &media[4].sha256)
        .unwrap();
    let fresh = reader.preview_desktop_recycle(&scope).unwrap().metadata;
    writer
        .desktop_recycle_review(
            &eligible,
            Some(fresh["plan_sha256"].as_str().unwrap().to_owned()),
        )
        .unwrap();
    assert_eq!(f.repo.recycled_media_ids().unwrap().len(), 4);
    assert_eq!(
        snapshot(&db).unwrap().rejected,
        BTreeSet::from([media[3].id as usize])
    );
    for m in &media {
        assert!(workflows::matches_working_file(m));
    }
}

#[test]
fn desktop_purge_binds_to_files_and_review_and_requires_write_access() {
    let (mut f, _, m) = fixture();
    let reader = service(&f, false);
    let writer = service(&f, true);
    let scope = [(m.id, m.sha256.clone())];
    f.repo.reject_from_desktop(m.id, &m.sha256).unwrap();
    let preview = reader.desktop_purge(&scope, false, None).unwrap().metadata;
    assert_eq!(preview["items"].as_array().unwrap().len(), 1, "{preview}");
    let plan = preview["plan_sha256"].as_str();
    assert!(reader.desktop_purge(&scope, false, plan).is_err());
    f.repo.set_media_keep(m.id, true).unwrap();
    let stale = writer.desktop_purge(&scope, false, plan).unwrap().metadata;
    assert_eq!(stale["blocked"][0]["media_id"], m.id);
    assert!(m.path.exists());
    // The owner's approval is not something a batch may delete either.
    f.repo.set_media_keep(m.id, false).unwrap();
    let fresh = reader.desktop_purge(&scope, false, None).unwrap().metadata;
    let extra = m.path.with_file_name("unrelated.txt");
    fs::write(&extra, "unrelated").unwrap();
    let blocked = writer
        .desktop_purge(&scope, false, fresh["plan_sha256"].as_str())
        .unwrap()
        .metadata;
    assert_eq!(blocked["blocked"][0]["media_id"], m.id);
    assert!(m.path.exists() && extra.exists());
    f.repo.ensure_download_allowed(&m.post, None).unwrap();
    fs::remove_file(extra).unwrap();
    let ok = writer
        .desktop_purge(&scope, false, fresh["plan_sha256"].as_str())
        .unwrap()
        .metadata;
    assert_eq!(ok["items"][0]["media_id"], m.id, "{ok}");
    assert!(!m.path.parent().unwrap().exists());
    assert!(f.repo.media_by_id(m.id).unwrap().is_none());
}
#[test]
fn review_purge_restores_no_deleted_download_and_blocks_only_committed_sources() {
    use bdm_ports::IngestRepository;
    let (mut f, _, m) = fixture();
    let writer = service(&f, true);
    let scope = [(m.id, m.sha256.clone())];
    let not_reviewed = writer
        .desktop_purge_reviewed(&scope, None)
        .unwrap()
        .metadata;
    assert!(not_reviewed["items"].as_array().unwrap().is_empty());
    f.repo
        .review_from_desktop(m.id, &m.sha256, m.keep, false, false)
        .unwrap();
    let preview = writer
        .desktop_purge_reviewed(&scope, None)
        .unwrap()
        .metadata;
    assert_eq!(preview["items"].as_array().unwrap().len(), 1);
    f.repo.ensure_download_allowed(&m.post, None).unwrap();
    assert!(m.path.exists());
    let done = writer
        .desktop_purge_reviewed(&scope, preview["plan_sha256"].as_str())
        .unwrap()
        .metadata;
    assert_eq!(done["items"].as_array().unwrap().len(), 1, "{done}");
    assert!(!m.path.exists());
    let mut other = m.post.clone();
    other.md5 = "1".repeat(32);
    assert!(f.repo.ensure_download_allowed(&other, None).is_err());
    other.provider = bdm_domain::sources::SourceProvider::Gelbooru;
    f.repo.ensure_download_allowed(&other, None).unwrap();
    other.md5 = m.post.md5.clone();
    assert!(f.repo.ensure_download_allowed(&other, None).is_err());
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    for err in [
        f.repo
            .import(&m.post, &root, f.collection, 1, &cancel, &f.provider),
        f.repo
            .import_training_master(&m.post, &root, f.collection, 1, &cancel, &f.provider),
    ] {
        assert!(matches!(
            err,
            Err(bdm_ports::IngestError::Feedback {
                code: "previously_deleted",
                ..
            })
        ));
    }
    assert!(f.repo.list_media().unwrap().is_empty());
}

#[test]
fn reopened_download_skips_a_deleted_page_without_fetching_it_and_imports_the_next() {
    use bdm_domain::ingest::SourcePost;
    use bdm_ports::{IngestError, MediaProvider};
    use md5::{Digest, Md5};
    use std::result::Result;

    struct Pages(crate::workflow_tests::Provider);
    impl MediaProvider for Pages {
        fn posts(&self, tag: &str, before: Option<i64>) -> Result<Vec<SourcePost>, IngestError> {
            let mut page = self.0.posts(tag, before)?;
            page.truncate(1);
            Ok(page)
        }

        fn download(
            &self,
            post: &SourcePost,
            path: &std::path::Path,
            cancel: &AtomicBool,
        ) -> Result<(), IngestError> {
            assert_eq!(post.id, 99);
            self.0.download(post, path, cancel)
        }
    }

    let (mut f, settings, media) = fixture();
    let writer = service(&f, true);
    f.repo
        .review_from_desktop(media.id, &media.sha256, media.keep, false, false)
        .unwrap();
    let scope = [(media.id, media.sha256)];
    let plan = writer.desktop_purge_reviewed(&scope, None).unwrap();
    writer
        .desktop_purge_reviewed(&scope, plan.metadata["plan_sha256"].as_str())
        .unwrap();
    drop(writer);
    drop(f.repo);
    let database = f.directory.path().join("catalog.sqlite3");
    let mut repo = crate::catalog::SqliteCatalog::open(&database).unwrap();
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(800, 800)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    f.provider.bytes = bytes.into_inner();
    f.provider.calls.set(0);
    let mut next = f.post;
    next.id = 99;
    next.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
    next.file_size = f.provider.bytes.len() as u64;
    f.provider.posts.push(next);
    let pages = Pages(f.provider);
    let mut job = repo
        .new_job(f.collection, "character".into(), settings.library_root, 800)
        .unwrap();
    let cancel = AtomicBool::new(false);
    bdm_application::ingest::run(&pages, &mut repo, &mut job, &cancel, |_| {}).unwrap();
    assert_eq!(pages.0.calls.get(), 1);
    assert_eq!(job.progress.examined, 2);
    assert_eq!(job.progress.previously_deleted, 1);
    assert_eq!(job.progress.imported, 1);
    assert!(job.failed_posts.is_empty());
    assert_eq!(repo.list_media().unwrap()[0].post.id, 99);
}

#[test]
fn desktop_purge_from_bin_skips_stale_item_and_removes_only_confirmed_files() {
    let (f, _, m) = fixture();
    let writer = service(&f, true);
    reject(&writer, &m);
    ok(&writer, "recycle", preview(&writer, stage(&[m.id])));
    let scope = [(m.id, m.sha256.clone()), (m.id + 999, m.sha256.clone())];
    let preview = writer.desktop_purge(&scope, true, None).unwrap().metadata;
    assert_eq!(preview["items"][0]["media_id"], m.id, "{preview}");
    assert_eq!(preview["blocked"][0]["media_id"], m.id + 999);
    assert!(m.path.exists());
    assert!(f
        .repo
        .recycled_media_ids()
        .unwrap()
        .contains(&(m.id as usize)));
    let result = writer
        .desktop_purge(&scope, true, preview["plan_sha256"].as_str())
        .unwrap()
        .metadata;
    assert_eq!(result["items"][0]["media_id"], m.id, "{result}");
    assert!(!m.path.exists() && !m.path.with_extension("txt").exists());
    assert!(f.repo.recycled_media_ids().unwrap().is_empty());
    assert!(f.repo.held_deletion_ids().unwrap().is_empty());
}

fn import_twin(f: &mut crate::workflow_tests::Fixture, shade: u8) -> StoredMedia {
    let path = f.directory.path().join("twin.png");
    image::RgbImage::from_pixel(96, 96, image::Rgb([shade, 75, 76]))
        .save(&path)
        .unwrap();
    f.repo
        .import_local_file(
            &f.directory.path().join("library"),
            &LocalImportSpec {
                path,
                collection_id: f.collection,
                minimum_short_side: 96,
                flatten_transparency: false,
                keep: false,
                artist: String::new(),
                character: String::new(),
                general_tags: "landscape".into(),
                rating: "g".into(),
            },
        )
        .unwrap()
        .media
}

/// A pair decision made by a machine: the twin loses in favour of `m`, and
/// reserving `m` as the survivor is not an approval of it.
fn pair(f: &mut crate::workflow_tests::Fixture, m: &StoredMedia, twin: &StoredMedia) {
    reject(&service(f, true), twin);
    crate::agent::state::save_review(
        &f.repo,
        m.id,
        &m.sha256,
        "keep",
        &json!({"stage":"duplicate","decision":"keep","model":"unit-test"}),
        None,
    )
    .unwrap();
    f.repo
        .connection
        .execute(
            "UPDATE agent_reviews SET survivor_id=?1,survivor_sha256=?2 WHERE media_id=?3",
            params![m.id, m.sha256, twin.id],
        )
        .unwrap();
    f.repo
        .connection
        .execute(
            "INSERT INTO duplicate_candidates(first_id,second_id,metadata) VALUES(?1,?2,'{}')",
            [m.id, twin.id],
        )
        .unwrap();
}

fn relations(f: &crate::workflow_tests::Fixture) -> (i64, i64) {
    f.repo
        .connection
        .query_row(
            "SELECT (SELECT count(*) FROM duplicate_candidates),
             (SELECT count(*) FROM agent_reviews WHERE survivor_id IS NOT NULL
                 OR survivor_sha256 IS NOT NULL)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

#[test]
fn a_persons_rejection_settles_pairs_and_yields_only_to_approval() {
    let (mut f, _, m) = fixture();
    let twin = import_twin(&mut f, 74);
    let writer = service(&f, true);
    let reader = service(&f, false);
    pair(&mut f, &m, &twin);
    // The external flow still refuses a scope that has relations.
    assert!(reader.execute("recycle", stage(&[m.id])).is_error);
    assert!(reader.execute("recycle", stage(&[twin.id])).is_error);
    f.repo.set_media_keep(m.id, true).unwrap();
    let held = reader
        .preview_desktop_recycle(&[(m.id, m.sha256.clone())])
        .unwrap()
        .metadata;
    assert_eq!(held["items"], json!([]));
    assert_eq!(held["blocked"][0]["code"], "approved");
    let spared = reader
        .desktop_purge(&[(m.id, m.sha256.clone())], false, None)
        .unwrap()
        .metadata;
    assert_eq!(spared["items"], json!([]));
    assert_eq!(spared["blocked"][0]["message"], "已通过，未改动。");
    // A deferred image, a pair loser and the survivor reserved for it all move.
    f.repo.set_media_keep(m.id, false).unwrap();
    f.repo.reject_from_desktop(twin.id, &twin.sha256).unwrap();
    let images = [(m.id, m.sha256.clone()), (twin.id, twin.sha256.clone())];
    let plan = reader.preview_desktop_recycle(&images).unwrap().metadata;
    assert_eq!(plan["blocked"], json!([]));
    assert_eq!(plan["items"].as_array().unwrap().len(), 2);
    let committed = writer
        .desktop_recycle_review(
            &images,
            Some(plan["plan_sha256"].as_str().unwrap().to_owned()),
        )
        .unwrap()
        .metadata;
    assert_eq!(committed["applied"], true);
    assert_eq!(
        f.repo.recycled_media_ids().unwrap(),
        BTreeSet::from([m.id as usize, twin.id as usize])
    );
    assert_eq!(relations(&f), (0, 0));
    // What the person replaced stays as evidence of their decision.
    let saved = f.repo.agent_review_value(twin.id).unwrap().unwrap();
    assert_eq!(saved["report"]["previous_review"]["model"], "unit-test");
    assert_eq!(saved["report"]["review_origin"], "desktop-review-v1");
    assert!(m.path.is_file() && twin.path.is_file());
}

#[test]
fn desktop_purge_from_the_queue_settles_pairs_and_spares_approved_images() {
    let (mut f, _, m) = fixture();
    let twin = import_twin(&mut f, 74);
    let writer = service(&f, true);
    pair(&mut f, &m, &twin);
    f.repo.set_media_keep(twin.id, true).unwrap();
    f.repo
        .connection
        .execute(
            "UPDATE agent_reviews SET survivor_id=?1,survivor_sha256=?2 WHERE media_id=?3",
            params![m.id, m.sha256, twin.id],
        )
        .unwrap();
    let scope = [(m.id, m.sha256.clone()), (twin.id, twin.sha256.clone())];
    let preview = writer.desktop_purge(&scope, false, None).unwrap().metadata;
    assert_eq!(preview["items"].as_array().unwrap().len(), 1, "{preview}");
    assert_eq!(preview["blocked"][0]["media_id"], twin.id);
    assert_eq!(preview["blocked"][0]["message"], "已通过，未改动。");
    let purged = writer
        .desktop_purge(&scope, false, preview["plan_sha256"].as_str())
        .unwrap()
        .metadata;
    assert_eq!(purged["items"][0]["media_id"], m.id, "{purged}");
    assert!(!m.path.exists());
    assert!(f.repo.media_by_id(m.id).unwrap().is_none());
    assert!(twin.path.is_file() && twin.path.with_extension("txt").is_file());
    assert_eq!(relations(&f), (0, 0));
    assert!(f.repo.media_by_id(twin.id).unwrap().unwrap().keep);
}
