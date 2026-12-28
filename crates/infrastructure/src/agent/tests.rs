use super::*;
use bdm_ports::{CollectionRepository, IngestRepository};
use sha2::Digest;
use std::{collections::BTreeSet, fs, sync::atomic::AtomicBool};

pub(super) fn fixture() -> (
    crate::workflow_tests::Fixture,
    Settings,
    bdm_domain::ingest::StoredMedia,
) {
    let mut f = crate::workflow_tests::fixture();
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
    let m = f.repo.list_media().unwrap().remove(0);
    let settings = Settings {
        project_root: f.directory.path().to_owned(),
        library_root: f.directory.path().join("library").canonicalize().unwrap(),
        writes: true,
        permit: None,
        seen: Mutex::default(),
        previews: Mutex::default(),
        preview_cache: Default::default(),
    };
    (f, settings, m)
}

pub(super) fn service(f: &crate::workflow_tests::Fixture, writes: bool) -> AgentService {
    AgentService::open(
        &f.directory.path().join("catalog.sqlite3"),
        f.directory.path(),
        &f.directory.path().join("library"),
        writes,
    )
    .unwrap()
}
pub(super) fn ok(service: &AgentService, op: &str, input: serde_json::Value) -> serde_json::Value {
    let reply = service.execute(op, input);
    assert!(!reply.is_error, "{op}: {}", reply.metadata);
    reply.metadata
}
pub(super) fn leased_input(
    item: &serde_json::Value,
    request: &str,
    payload: serde_json::Value,
) -> serde_json::Value {
    let mut input = item.clone();
    input["request_id"] = json!(request);
    input["payload"] = payload;
    input
}
pub(super) fn start_work(
    f: &crate::workflow_tests::Fixture,
    id: i64,
    mode: &str,
) -> (AgentService, serde_json::Value, i64) {
    let s = service(f, true);
    let submitted = ok(
        &s,
        "job_submit",
        json!({"request_id":"job-1","media_ids":[id],"mode":mode,"outputs":["caption"]}),
    );
    let job = submitted["job_id"].as_i64().unwrap();
    ok(&s, "jobs_tick", json!({}));
    let item = ok(&s, "work_claim", json!({"owner":"test","job_id":job}))["items"][0].clone();
    assert!(item["work_id"].as_i64().is_some());
    (s, item, job)
}

#[test]
fn durable_work_survives_new_clients_and_replays_once_without_model_or_gui() {
    let (f, _, m) = fixture();
    let (s, item, job) = start_work(&f, m.id, "annotate");
    let input = leased_input(
        &item,
        "save-1",
        json!({"caption":"A blue square with flat color.","reason":"Observed current pixels","model":"test"}),
    );
    assert!(s.execute("work_annotate", input.clone()).is_error);
    ok(&s, "work_view", leased_input(&item, "view", json!({})));
    drop(s);
    let s = service(&f, true);
    let saved = ok(&s, "work_annotate", input.clone());
    assert_eq!(saved["next_stage"], "completed");
    let replay = ok(&service(&f, true), "work_annotate", input.clone());
    assert_eq!(saved, replay);
    let mut changed = input.clone();
    changed["payload"]["caption"] = json!("Another caption.");
    assert_eq!(
        s.execute("work_annotate", changed).metadata["code"],
        "idempotency_conflict"
    );
    let mut forged = input;
    forged["lease_token"] = json!("not-the-lease");
    assert_eq!(
        s.execute("work_annotate", forged).metadata["code"],
        "lease_lost"
    );
    assert_eq!(
        ok(&s, "job_status", json!({"job_id":job}))["state"],
        "completed"
    );
    let logs: i64 = f
        .repo
        .connection
        .query_row(
            "SELECT count(*) FROM audit_log WHERE action='agent_annotation'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(logs, 1);
    assert!(
        f.repo
            .list_workflows()
            .unwrap()
            .iter()
            .find(|j| j.id == job)
            .unwrap()
            .dismissed
    );
}

#[test]
fn catalog_observer_detects_unaudited_commits_and_ignores_rollback() {
    let (mut f, _, m) = fixture();
    let path = f.directory.path().join("catalog.sqlite3");
    let observer = CatalogObserver::open(&path).unwrap();
    let before = observer.snapshot().unwrap().revision;
    {
        let tx = f.repo.connection.transaction().unwrap();
        tx.execute("UPDATE media SET keep=1 WHERE id=?1", [m.id])
            .unwrap();
        tx.rollback().unwrap();
    }
    assert_eq!(observer.snapshot().unwrap().revision, before);
    let audit = snapshot(&path).unwrap().revision;
    f.repo.set_media_keep(m.id, true).unwrap();
    assert_eq!(snapshot(&path).unwrap().revision, audit);
    let changed = observer.snapshot().unwrap().revision;
    assert_ne!(changed, before);
    assert_eq!(observer.snapshot().unwrap().revision, changed);
}

#[test]
fn opening_gui_preserves_managed_jobs_downloads_and_work_leases() {
    for download_state in ["queued", "running"] {
        let (mut f, _, m) = fixture();
        let (s, item, job_id) = start_work(&f, m.id, "annotate");
        let submitted = ok(
            &s,
            "download_submit",
            json!({"request_id":"managed-download","collection_id":f.collection}),
        );
        let download_id = submitted["download_id"].as_i64().unwrap();
        f.repo
            .connection
            .execute(
                "UPDATE agent_downloads SET state=?2,expires=?3 WHERE id=?1",
                rusqlite::params![download_id, download_state, jobs::now() + 300],
            )
            .unwrap();
        f.repo
            .connection
            .execute(
                "UPDATE ingest_jobs SET metadata=json_set(metadata,'$.state',?2) WHERE id=?1",
                rusqlite::params![download_id, download_state],
            )
            .unwrap();
        let legacy_workflow = f.repo.new_workflow("dedup", vec![m.id]).unwrap();
        let mut legacy_download = f
            .repo
            .new_job(
                f.collection,
                "artist".into(),
                f.directory.path().join("library"),
                800,
            )
            .unwrap();
        legacy_download.state = "running".into();
        f.repo.save_job(&legacy_download).unwrap();

        let mut reopened =
            SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
        reopened.recover_imports().unwrap();
        reopened.recover_workflows().unwrap();
        assert_eq!(
            ok(&s, "job_status", json!({"job_id":job_id}))["state"],
            "running"
        );
        let workflows = reopened.list_workflows().unwrap();
        assert_eq!(
            workflows.iter().find(|j| j.id == job_id).unwrap().state,
            "running"
        );
        assert_eq!(
            workflows
                .iter()
                .find(|j| j.id == legacy_workflow.id)
                .unwrap()
                .state,
            "interrupted"
        );
        assert_eq!(
            ok(&s, "download_status", json!({"download_id":download_id}))["state"],
            download_state
        );
        assert_eq!(
            reopened
                .list_jobs()
                .unwrap()
                .iter()
                .find(|j| j.id == legacy_download.id)
                .unwrap()
                .state,
            "interrupted"
        );
        // Recovery must not fence the daemon's already issued work lease.
        ok(
            &s,
            "work_view",
            leased_input(&item, "after-reopen", json!({})),
        );
    }
}

#[test]
fn media_deletion_cleans_receipts_and_finishes_empty_jobs_even_after_retry() {
    for completed in [false, true] {
        let (mut f, _, m) = fixture();
        let (s, item, job_id) = start_work(&f, m.id, "annotate");
        ok(&s, "work_view", leased_input(&item, "view", json!({})));
        let reply = s.execute(
            "work_annotate",
            leased_input(
                &item,
                "save",
                json!({"caption":if completed {"A blue square."} else {""},"reason":"Observed","model":"test"}),
            ),
        );
        assert_eq!(reply.is_error, !completed);
        if !completed {
            ok(&s, "job_control", json!({"job_id":job_id,"action":"pause"}));
        }
        f.repo
            .connection
            .execute_batch(
                "CREATE TRIGGER fail_media_cleanup BEFORE DELETE ON media
             BEGIN SELECT RAISE(ABORT,'synthetic interrupted cleanup'); END;",
            )
            .unwrap();
        assert!(f
            .repo
            .delete_media(&BTreeSet::from([m.id]), None, "test")
            .is_err());
        assert!(m.path.is_file());
        assert!(f.repo.media_by_id(m.id).unwrap().is_some());
        let receipts: i64 = f
            .repo
            .connection
            .query_row(
                "SELECT count(*) FROM agent_receipts WHERE work_id=?1",
                [item["work_id"].as_i64().unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            receipts, 1,
            "failed database cleanup must roll back receipts too"
        );
        f.repo
            .connection
            .execute_batch("DROP TRIGGER fail_media_cleanup")
            .unwrap();
        let mut reopened =
            SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
        reopened.recover_deletions().unwrap();
        reopened.recover_deletions().unwrap();
        // V2 holds interrupted intents for review. Reopening must never replay them.
        assert_eq!(reopened.held_deletion_ids().unwrap(), vec![m.id]);
        assert!(m.path.is_file());
        reopened.keep_interrupted_deletion(m.id, &m.sha256).unwrap();
        reopened
            .delete_media(&BTreeSet::from([m.id]), None, "explicit retry")
            .unwrap();
        assert!(!m.path.exists());
        assert!(reopened.media_by_id(m.id).unwrap().is_none());
        for table in ["agent_receipts", "agent_work", "deletion_journal"] {
            let count: i64 = reopened
                .connection
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 0, "{table}");
        }
        let expected = if completed { "completed" } else { "cancelled" };
        assert_eq!(
            ok(&s, "job_status", json!({"job_id":job_id}))["state"],
            expected
        );
        let job = reopened.list_workflows().unwrap().remove(0);
        assert_eq!(job.state, expected);
        assert!(job.dismissed);
    }
}

#[test]
fn artist_attribution_changes_fence_previously_planned_annotations() {
    let (f, _, m) = fixture();
    let (s, item, _) = start_work(&f, m.id, "annotate");
    ok(&s, "work_view", leased_input(&item, "view", json!({})));
    f.repo.connection.execute("UPDATE media SET metadata=json_set(metadata,'$.artist_scope',json('[\"artist\"]')) WHERE id=?1",[m.id]).unwrap();
    let changed = s.execute(
        "work_annotate",
        leased_input(
            &item,
            "save",
            json!({"caption":"A blue square.","reason":"Observed pixels","model":"test"}),
        ),
    );
    assert!(changed.is_error);
    assert_eq!(changed.metadata["code"], "annotation_conflict");
}

#[test]
fn human_and_agent_handoff_continues_same_job_without_repeating_assessment() {
    let (f, _, m) = fixture();
    check_handoff(&f, m.id);
}

#[test]
#[ignore = "requires one explicitly staged General Safebooru test image"]
fn safebooru_linux_curation_handoff() {
    let path = std::env::var("BDM_SAFEBOORU_TEST_IMAGE").expect("staged test image");
    let (f, _, _) = fixture();
    let s = service(&f, true);
    let imported = ok(
        &s,
        "import_local",
        json!({"paths":[path],"collection_id":f.collection,"reason":"Isolated Linux handoff smoke","model":"test","minimum_short_side":800}),
    );
    let id = imported["items"][0]["id"]
        .as_i64()
        .expect("test image imported");
    check_handoff(&f, id);
    println!("Safebooru smoke: local import, human review, Agent continuation and caption readback passed");
}

fn check_handoff(f: &crate::workflow_tests::Fixture, media_id: i64) {
    let (s, old, job) = start_work(f, media_id, "curate");
    ok(
        &s,
        "job_control",
        json!({"job_id":job,"action":"handoff_human"}),
    );
    assert_eq!(
        ok(&s, "job_status", json!({"job_id":job}))["handoff"],
        "human"
    );
    assert_eq!(
        s.execute("work_view", leased_input(&old, "stale-agent", json!({})))
            .metadata["code"],
        "lease_lost"
    );
    assert_eq!(
        ok(&s, "work_claim", json!({"job_id":job,"owner":"agent"}))["items"],
        json!([])
    );
    let manual = s.claim_human(job);
    assert!(!manual.is_error, "{}", manual.metadata);
    let item = manual.metadata["items"][0].clone();
    assert_eq!(item["work_id"], old["work_id"]);
    let report = json!({"decision":"keep","reason":"Human inspected this image","model":"human","style":"illustration","retained_elements":[]});
    assert_eq!(
        s.execute(
            "work_assess",
            leased_input(&item, "not-viewed", report.clone())
        )
        .metadata["code"],
        "inspection_required"
    );
    ok(
        &s,
        "work_view",
        leased_input(&item, "human-view", json!({})),
    );
    assert_eq!(
        ok(&s, "work_assess", leased_input(&item, "human-keep", report))["next_stage"],
        "annotation"
    );
    ok(
        &s,
        "job_control",
        json!({"job_id":job,"action":"handoff_agent"}),
    );
    assert_eq!(s.claim_human(job).metadata["items"], json!([]));
    let next = ok(&s, "work_claim", json!({"job_id":job,"owner":"agent"}))["items"][0].clone();
    assert_eq!(next["stage"], "annotation");
    assert_eq!(next["work_id"], old["work_id"]);
    assert_eq!(next["expected_sha256"], old["expected_sha256"]);
    ok(
        &s,
        "work_view",
        leased_input(&next, "agent-view", json!({})),
    );
    assert_eq!(
        ok(
            &s,
            "work_annotate",
            leased_input(
                &next,
                "agent-caption",
                json!({"caption":"A picture imported for a local curation workflow test.","reason":"Synthetic annotation to verify the save path","model":"test"})
            )
        )["next_stage"],
        "completed"
    );
}

#[test]
fn pause_fences_old_lease_and_cancel_cannot_be_revived() {
    let (f, _, m) = fixture();
    let (s, item, job) = start_work(&f, m.id, "annotate");
    ok(&s, "job_control", json!({"job_id":job,"action":"pause"}));
    assert_eq!(
        s.execute("work_view", leased_input(&item, "view", json!({})))
            .metadata["code"],
        "lease_lost"
    );
    ok(&s, "job_control", json!({"job_id":job,"action":"resume"}));
    let new = ok(&s, "work_claim", json!({"owner":"new","job_id":job}))["items"][0].clone();
    assert!(new["generation"].as_i64() > item["generation"].as_i64());
    ok(&s, "job_control", json!({"job_id":job,"action":"cancel"}));
    assert!(
        s.execute("job_control", json!({"job_id":job,"action":"resume"}))
            .is_error
    );
    assert_eq!(
        ok(&s, "job_status", json!({"job_id":job}))["state"],
        "cancelled"
    );
}

#[test]
fn two_clients_cannot_claim_same_image_and_expiry_reissues_fenced_generation() {
    let (f, _, m) = fixture();
    let (s, item, job) = start_work(&f, m.id, "annotate");
    assert!(
        ok(&service(&f, true), "work_claim", json!({"owner":"second"}))["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    f.repo
        .connection
        .execute(
            "UPDATE agent_work SET expires=1 WHERE id=?1",
            [item["work_id"].as_i64().unwrap()],
        )
        .unwrap();
    let next = ok(&s, "work_claim", json!({"owner":"second","job_id":job}))["items"][0].clone();
    assert!(next["generation"].as_i64() > item["generation"].as_i64());
    assert_eq!(
        s.execute("work_view", leased_input(&item, "v", json!({})))
            .metadata["code"],
        "lease_lost"
    );
}

#[test]
fn a_new_owner_must_inspect_again_even_if_prior_owner_finished_while_pausing() {
    let (f, _, m) = fixture();
    let (s, item, job) = start_work(&f, m.id, "annotate");
    ok(&s, "work_view", leased_input(&item, "v", json!({})));
    // Models the idle handoff after an in-flight write finished under pause:
    // its token is cleared but its old view receipt still exists in storage.
    f.repo
        .connection
        .execute(
            "UPDATE agent_work SET lease=NULL,owner=NULL WHERE id=?1",
            [item["work_id"].as_i64().unwrap()],
        )
        .unwrap();
    let next = ok(&s, "work_claim", json!({"owner":"new-owner","job_id":job}))["items"][0].clone();
    let response = s.execute(
        "work_annotate",
        leased_input(
            &next,
            "save",
            json!({"caption":"Uninspected suggestion.","reason":"Test","model":"test"}),
        ),
    );
    assert_eq!(response.metadata["code"], "inspection_required");
    assert_eq!(
        s.execute("work_release", item).metadata["code"],
        "lease_lost"
    );
    ok(&s, "work_view", leased_input(&next, "v", json!({})));
    ok(
        &s,
        "work_annotate",
        leased_input(
            &next,
            "save",
            json!({"caption":"A blue square.","reason":"Inspected current image","model":"test"}),
        ),
    );
}

#[test]
fn task_plan_prevents_skipping_curation_or_overwriting_unselected_outputs() {
    let (f, _, m) = fixture();
    let (s, item, _) = start_work(&f, m.id, "curate");
    ok(&s, "work_view", leased_input(&item, "v", json!({})));
    let annotate = leased_input(
        &item,
        "a",
        json!({"caption":"Blue.","reason":"Test","model":"test","require_final_assessment":false}),
    );
    assert_eq!(
        s.execute("work_annotate", annotate).metadata["code"],
        "wrong_stage"
    );
    let mut payload = serde_json::to_value(assessment(&m, Decision::Keep)).unwrap();
    payload.as_object_mut().unwrap().remove("media_id");
    payload.as_object_mut().unwrap().remove("expected_sha256");
    ok(&s, "work_assess", leased_input(&item, "assess", payload));
    let bad = leased_input(
        &item,
        "bad",
        json!({"tags":["1girl"],"reason":"Test","model":"test"}),
    );
    assert_eq!(
        s.execute("work_annotate", bad).metadata["code"],
        "output_not_requested"
    );
    // A validation failure is correctable, not an ambiguous committed write.
    ok(
        &s,
        "work_annotate",
        leased_input(
            &item,
            "good",
            json!({"caption":"A blue square.","reason":"Test","model":"test"}),
        ),
    );
}

#[test]
fn regions_can_be_saved_without_rewriting_text_and_readonly_rejects_job_submission() {
    let (f, settings, m) = fixture();
    let s = service(&f, true);
    let job = ok(
        &s,
        "job_submit",
        json!({"request_id":"regions","media_ids":[m.id],"mode":"annotate","outputs":["regions"]}),
    )["job_id"]
        .clone();
    ok(&s, "jobs_tick", json!({}));
    let item = ok(&s, "work_claim", json!({"owner":"test","job_id":job}))["items"][0].clone();
    ok(&s, "work_view", leased_input(&item, "v", json!({})));
    let before = fs::read(m.path.with_extension("txt")).ok();
    let result = ok(
        &s,
        "work_annotate",
        leased_input(
            &item,
            "regions",
            json!({"text_regions":[],"visual_regions":[],"special_elements":[],"reason":"No visible lettering or insets","model":"test"}),
        ),
    );
    assert_eq!(result["next_stage"], "completed");
    assert_eq!(before, fs::read(m.path.with_extension("txt")).ok());
    let readonly = service(&f, false);
    assert_eq!(
        readonly.execute("job_submit", json!({})).metadata["code"],
        "read_only"
    );
    assert!(tools::media(&f.repo, &settings, m.id, None).is_ok());
}

#[test]
fn desktop_rejection_withdraws_idle_work_and_late_assessments_cannot_reverse_it() {
    let (mut f, settings, m) = fixture();
    let (s, item, job) = start_work(&f, m.id, "curate");
    ok(&s, "work_view", leased_input(&item, "before", json!({})));
    let change = f
        .repo
        .review_from_desktop(m.id, &m.sha256, m.keep, false, false)
        .unwrap();
    let late = s.execute("work_view", leased_input(&item, "after", json!({})));
    assert_eq!(late.metadata["code"], "lease_lost");
    let status = jobs::status(&f.repo, job).unwrap();
    assert_eq!(status["items"][0]["stage"], "deferred");
    assert_eq!(status["pending_review_count"], 0);
    view(&mut f.repo, &settings, m.id);
    assert!(tools::assess(&mut f.repo, &settings, assessment(&m, Decision::Keep)).is_err());
    f.repo.undo_desktop_review(&change).unwrap();
    f.repo
        .review_from_desktop(m.id, &m.sha256, m.keep, false, true)
        .unwrap();
    assert!(tools::assess(&mut f.repo, &settings, assessment(&m, Decision::Reject)).is_err());
    assert!(f.repo.media_by_id(m.id).unwrap().unwrap().keep);
    assert_eq!(crate::editing::hash(&m.path).unwrap(), m.sha256);
}

#[test]
fn visual_defer_shares_a_live_question_between_job_status_and_desktop() {
    let (f, _, m) = fixture();
    let (s, item, job) = start_work(&f, m.id, "curate");
    ok(&s, "work_view", leased_input(&item, "view", json!({})));
    let mut payload = serde_json::to_value(assessment(&m, Decision::Defer)).unwrap();
    payload.as_object_mut().unwrap().remove("media_id");
    payload.as_object_mut().unwrap().remove("expected_sha256");
    payload["reason"] = json!("Signature overlaps the face");
    ok(&s, "work_assess", leased_input(&item, "question", payload));
    let status = super::jobs::status(&f.repo, job).unwrap();
    assert_eq!(status["pending_review_count"], 1);
    assert_eq!(
        status["items"][0]["pending_review_reason"],
        "Signature overlaps the face"
    );
    let read = || {
        super::monitor::read(&s.catalog, Some(-job))
            .unwrap()
            .items
            .remove(0)
    };
    assert_eq!(
        read().review_reason.as_deref(),
        Some("Signature overlaps the face")
    );
    assert!(!read().active);
    f.repo.reject_from_desktop(m.id, &m.sha256).unwrap();
    assert!(read().review_reason.is_none());
    assert_eq!(
        super::jobs::status(&f.repo, job).unwrap()["pending_review_count"],
        0
    );
    assert!(m.path.is_file());
}

#[test]
fn full_curation_crop_has_native_pixels_matching_bucket_and_requires_reinspection() {
    let (f, _, m) = fixture();
    let (s, mut item, job) = start_work(&f, m.id, "curate");
    ok(&s, "work_view", leased_input(&item, "view", json!({})));
    let mut assessment = serde_json::to_value(assessment(&m, Decision::Reject)).unwrap();
    assessment.as_object_mut().unwrap().remove("media_id");
    assessment
        .as_object_mut()
        .unwrap()
        .remove("expected_sha256");
    assessment["crop_candidate"] = json!(true);
    let preliminary = ok(
        &s,
        "work_assess",
        leased_input(&item, "triage", assessment.clone()),
    );
    assert_eq!(preliminary["next_stage"], "crop");
    assert_eq!(preliminary["decision"], "defer");
    let mut crop = json!({"ratio":"1:1","bbox_1000_xyxy":[20,20,980,980],"reason":"Keep subject; trim empty margins","model":"test"});
    let preview = ok(
        &s,
        "work_preview",
        leased_input(&item, "preview", crop.clone()),
    );
    assert_eq!(preview["next"]["operation"], "work_apply");
    let no_echo = s.execute(
        "work_apply",
        leased_input(&item, "missing-preview-proof", crop.clone()),
    );
    assert_eq!(no_echo.metadata["code"], "preview_required");
    crop["preview_sha256"] = preview["preview_sha256"].clone();
    let mut changed_ratio = crop.clone();
    changed_ratio["ratio"] = json!("2:1");
    assert_eq!(
        s.execute(
            "work_apply",
            leased_input(&item, "changed-ratio", changed_ratio)
        )
        .metadata["code"],
        "preview_required"
    );
    drop(s);
    let s = service(&f, true);
    let saved = ok(&s, "work_apply", leased_input(&item, "crop", crop));
    assert_eq!(saved["next"]["operation"], "work_view");
    let current = f.repo.media_by_id(m.id).unwrap().unwrap();
    assert_ne!(current.sha256, m.sha256);
    assert_eq!(current.current_extension(), "png");
    let actual = bdm_domain::training::plan(
        current.dimensions().0,
        current.dimensions().1,
        saved["bucket_plan"]["resolution"].as_u64().unwrap() as u32,
    )
    .unwrap();
    assert_eq!(actual.resized, actual.output);
    assert_eq!(current.dimensions(), (768, 768));
    item["expected_sha256"] = json!(current.sha256);
    assessment["crop_candidate"] = json!(false);
    assessment["crop_outcome"] = json!("applied");
    assessment["decision"] = json!("keep");
    assert_eq!(
        s.execute(
            "work_assess",
            leased_input(&item, "final", assessment.clone())
        )
        .metadata["code"],
        "inspection_required"
    );
    ok(&s, "work_view", leased_input(&item, "new-view", json!({})));
    ok(&s, "work_assess", leased_input(&item, "final", assessment));
    ok(
        &s,
        "work_annotate",
        leased_input(
            &item,
            "caption",
            json!({"caption":"A blue square with uniform color.","reason":"Final current crop inspected","model":"test"}),
        ),
    );
    assert_eq!(
        ok(&s, "job_status", json!({"job_id":job}))["state"],
        "completed"
    );
}

#[test]
fn retained_text_watermark_and_sticker_need_boxes_without_forcing_a_crop() {
    let (f, _, m) = fixture();
    let s = service(&f, true);
    ok(
        &s,
        "job_submit",
        json!({"request_id":"preserve-composition","mode":"curate","media_ids":[m.id],"outputs":["caption","regions"]}),
    );
    ok(&s, "jobs_tick", json!({}));
    let item = ok(&s, "work_claim", json!({"owner":"test"}))["items"][0].clone();
    ok(&s, "work_view", leased_input(&item, "v", json!({})));
    let mut report = serde_json::to_value(assessment(&m, Decision::Keep)).unwrap();
    report.as_object_mut().unwrap().remove("media_id");
    report.as_object_mut().unwrap().remove("expected_sha256");
    report["retained_elements"] = json!(["text", "watermark", "sticker"]);
    report["watermark_present"] = json!(true);
    report["reason"]=json!("Removing these overlays would cut the subject and meaningful setting; preserve the composition and annotate every retained region.");
    let assessed = ok(&s, "work_assess", leased_input(&item, "assess", report));
    assert_eq!(assessed["next_stage"], "annotation");
    let missing = json!({"caption":"A blue field with white lettering and a small decorative sticker.","text_regions":[],"visual_regions":[],"reason":"Test","model":"test"});
    assert_eq!(
        s.execute(
            "work_annotate",
            leased_input(&item, "missing", missing.clone())
        )
        .metadata["code"],
        "retained_elements_bbox_required"
    );
    let mut annotated = missing;
    annotated["text_regions"] = json!([
        {"text":"SAMPLE","bbox_1000_xyxy":[30,700,300,950],"kind":"watermark","legibility":"readable"},
        {"text":"HELLO","bbox_1000_xyxy":[500,50,900,200],"kind":"overlay","legibility":"readable"}
    ]);
    annotated["visual_regions"] = json!([{"kind":"sticker","bbox_1000_xyxy":[800,800,950,950],"description":"A small heart-shaped decoration.","relation":"Overlapping the lower-right background."}]);
    let saved = ok(&s, "work_annotate", leased_input(&item, "boxed", annotated));
    assert_eq!(saved["next_stage"], "completed");
    assert_eq!(saved["annotation_details"]["text_region_count"], 2);
    let current = f.repo.media_by_id(m.id).unwrap().unwrap();
    assert_eq!(current.sha256, m.sha256);
    assert!(current.edit.is_none());
}

#[test]
fn final_overlay_inventory_and_an_agent_chosen_preset_cannot_be_skipped() {
    let (mut f, settings, m) = fixture();
    let (s, item, _) = start_work(&f, m.id, "curate");
    ok(&s, "work_view", leased_input(&item, "v", json!({})));
    let mut report = serde_json::to_value(assessment(&m, Decision::Keep)).unwrap();
    for key in ["media_id", "expected_sha256", "retained_elements"] {
        report.as_object_mut().unwrap().remove(key);
    }
    assert_eq!(
        s.execute("work_assess", leased_input(&item, "no-inventory", report))
            .metadata["code"],
        "retained_elements_required"
    );
    // Standalone crop proposals obey the same fixed ratio contract.
    ok(&s, "work_release", item);
    view(&mut f.repo, &settings, m.id);
    let mut args = crop_args(&m, false);
    args.ratio = None;
    assert_eq!(
        tools::error_result(tools::crop(&mut f.repo, &settings, args).unwrap_err()).metadata
            ["code"],
        "crop_ratio_required"
    );
}

#[test]
fn text_changes_after_planning_are_never_overwritten_even_with_authorized_overwrite() {
    let (f, _, m) = fixture();
    let s = service(&f, true);
    ok(
        &s,
        "job_submit",
        json!({"request_id":"protect","mode":"annotate","media_ids":[m.id],"outputs":["caption"],"overwrite":true}),
    );
    ok(&s, "jobs_tick", json!({}));
    let item = ok(&s, "work_claim", json!({"owner":"test"}))["items"][0].clone();
    ok(&s, "work_view", leased_input(&item, "v", json!({})));
    fs::write(m.path.with_extension("txt"), "New manual edit.").unwrap();
    let response = s.execute(
        "work_annotate",
        leased_input(
            &item,
            "a",
            json!({"caption":"Old model suggestion.","reason":"Test","model":"test"}),
        ),
    );
    assert_eq!(response.metadata["code"], "annotation_conflict");
    assert_eq!(
        fs::read_to_string(m.path.with_extension("txt")).unwrap(),
        "New manual edit."
    );
}

#[test]
fn submission_replay_keeps_original_scope_after_job_changes_and_validation_receipt_stays_error() {
    let (f, _, m) = fixture();
    let (s, item, _) = start_work(&f, m.id, "annotate");
    ok(&s, "work_view", leased_input(&item, "v", json!({})));
    let invalid = leased_input(
        &item,
        "bad",
        json!({"caption":"","reason":"Test","model":"test"}),
    );
    assert!(s.execute("work_annotate", invalid.clone()).is_error);
    assert!(s.execute("work_annotate", invalid).is_error);
    ok(
        &s,
        "work_annotate",
        leased_input(
            &item,
            "save",
            json!({"caption":"A blue square.","reason":"Test","model":"test"}),
        ),
    );
    assert_eq!(
        ok(
            &s,
            "job_submit",
            json!({"request_id":"job-1","media_ids":[m.id],"mode":"annotate","outputs":["caption"]})
        )["replayed"],
        true
    );
}

#[test]
fn pixiv_submission_replays_by_user_id_and_preserves_work_limit() {
    let (mut fixture, _, _) = fixture();
    let artist = bdm_domain::catalog::SourceTag {
        provider: bdm_domain::sources::SourceProvider::Pixiv,
        id: 87610448,
        category: 1,
        name: "test_pixiv_artist".into(),
        post_count: 15,
    };
    let collection = fixture
        .repo
        .add(bdm_domain::catalog::CollectionKind::Artist, &artist)
        .unwrap()
        .record
        .id;
    let service = service(&fixture, true);
    let input = json!({"request_id":"pixiv-test","user_id":artist.id,"max_works":3});
    let submitted = ok(&service, "download_pixiv_submit", input.clone());
    assert_eq!(submitted["collection_id"], collection);
    let repeated = ok(&service, "download_pixiv_submit", input.clone());
    assert_eq!(repeated["download_id"], submitted["download_id"]);
    assert_eq!(repeated["replayed"], true);
    let status = ok(
        &service,
        "download_status",
        json!({"download_id":submitted["download_id"]}),
    );
    assert_eq!(status["provider"], "pixiv");
    assert_eq!(status["pixiv_max_works"], 3);
    let mut changed = input;
    changed["max_works"] = json!(4);
    assert!(service.execute("download_pixiv_submit", changed).is_error);
}

#[test]
fn queued_download_reuses_existing_collection_and_is_idempotent_without_network() {
    let (f, _, _) = fixture();
    let s = service(&f, true);
    let input = json!({"request_id":"download-1","collection_id":f.collection,"source":"gelbooru","minimum_short_side":800});
    let submitted = ok(&s, "download_submit", input.clone());
    assert_eq!(
        ok(&s, "download_submit", input)["download_id"],
        submitted["download_id"]
    );
    let id = submitted["download_id"].as_i64().unwrap();
    ok(
        &s,
        "download_control",
        json!({"download_id":id,"action":"pause"}),
    );
    assert_eq!(
        ok(&s, "download_status", json!({"download_id":id}))["state"],
        "paused"
    );
    ok(
        &s,
        "download_control",
        json!({"download_id":id,"action":"resume"}),
    );
    assert_eq!(
        ok(&s, "download_status", json!({"download_id":id}))["state"],
        "queued"
    );
    assert_eq!(f.repo.list_jobs().unwrap().len(), 1);
}

#[test]
fn queued_query_download_creates_and_reuses_collection_idempotently() {
    let (f, _, _) = fixture();
    let s = service(&f, true);
    let input = json!({
        "request_id": "query-download-1",
        "query": "  Kay_(Arknights)  Arknights:_Endfield ",
        "source": "gelbooru",
        "minimum_short_side": 800
    });
    let submitted = ok(&s, "download_query_submit", input.clone());
    let collection_id = submitted["collection_id"].as_i64().unwrap();
    let download_id = submitted["download_id"].as_i64().unwrap();

    let replayed = ok(&s, "download_query_submit", input);
    assert_eq!(replayed["download_id"], download_id);
    assert_eq!(replayed["replayed"], true);

    assert!(
        s.execute(
            "download_query_submit",
            json!({
                "request_id": "query-download-1",
                "query": "other_tag",
                "source": "gelbooru"
            }),
        )
        .is_error
    );

    let second = ok(
        &s,
        "download_query_submit",
        json!({
            "request_id": "query-download-2",
            "query": "kay_(arknights) arknights:_endfield",
            "source": "gelbooru"
        }),
    );
    assert_eq!(second["collection_id"], collection_id);
    assert_ne!(second["download_id"], download_id);

    let status = ok(&s, "download_status", json!({"download_id": download_id}));
    assert_eq!(status["tag"], "kay_(arknights) arknights:_endfield");
    assert_eq!(status["source_mode"], "Gelbooru");

    assert!(
        s.execute(
            "download_query_submit",
            json!({"request_id": "query-invalid", "query": "-invalid_tag"}),
        )
        .is_error
    );
}

fn reviewed_delete(
    service: &AgentService,
    op: &str,
    input: serde_json::Value,
) -> serde_json::Value {
    let denied = service.execute(op, input.clone());
    assert!(denied.is_error);
    assert_eq!(denied.metadata["code"], "permission_denied");
    let review = service.review_deletion(op, input).unwrap();
    assert_eq!(review.impact()["operation"], op);
    let reply = service.approve_deletion(review).unwrap();
    assert!(!reply.is_error);
    reply.metadata
}

#[test]
fn delete_rejected_requires_confirm_and_reject_decision_and_preserves_survivor() {
    use image::ImageEncoder;
    let (mut f, _, m1) = fixture();
    let decoded = image::load_from_memory(&f.provider.bytes)
        .unwrap()
        .to_rgb8();
    let mut bytes = Vec::new();
    image::codecs::png::PngEncoder::new_with_quality(
        &mut bytes,
        image::codecs::png::CompressionType::Fast,
        image::codecs::png::FilterType::NoFilter,
    )
    .write_image(decoded.as_raw(), 800, 800, image::ExtendedColorType::Rgb8)
    .unwrap();
    f.provider.bytes = bytes;
    f.post.id += 1;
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
    let m2 = f
        .repo
        .list_media()
        .unwrap()
        .into_iter()
        .find(|m| m.id != m1.id)
        .unwrap();
    let first = m1.id;
    let second = m2.id;
    let s = service(&f, true);
    ok(&s, "view", json!({"media_id": first}));
    ok(&s, "view", json!({"media_id": second}));

    // Cannot delete before the item is queued with decision='reject'.
    assert!(
        s.execute(
            "delete_rejected",
            json!({
                "media_ids": [second],
                "confirm": true,
                "reason": "test",
                "model": "test-model"
            }),
        )
        .is_error
    );

    let pair_input = json!({
        "first_id": first,
        "second_id": second,
        "expected_sha256": [m1.sha256, m2.sha256],
        "survivor_id": first,
        "reason": "duplicate",
        "model": "test-model"
    });
    assert_eq!(
        s.execute("pair", pair_input.clone()).metadata["code"],
        "invalid_transition"
    );
    // Supply candidate evidence from a fixture; no external DINO or graphics
    // service is used here. Re-encoded source pixels still need to match.
    f.repo
        .save_candidate(&bdm_domain::dedup::DuplicateCandidate {
            first,
            second,
            phash_distance: Some(0),
            cosine: Some(1.0),
            category: None,
            model_version: Some("synthetic-test".into()),
            state: "pending".into(),
        })
        .unwrap();
    ok(&s, "pair", pair_input);

    // Must pass confirm=true.
    assert!(
        s.execute(
            "delete_rejected",
            json!({
                "media_ids": [second],
                "confirm": false,
                "reason": "user confirmed",
                "model": "test-model"
            }),
        )
        .is_error
    );

    let deleted = reviewed_delete(
        &s,
        "delete_rejected",
        json!({
            "media_ids": [second],
            "confirm": true,
            "reason": "user confirmed",
            "model": "test-model"
        }),
    );
    assert_eq!(deleted["deleted_ids"], json!([second]));
    assert_eq!(deleted["deleted_count"], 1);
    assert_eq!(deleted["files_deleted"], 1);
    assert!(f.repo.media_by_id(second).unwrap().is_none());
    assert!(f.repo.media_by_id(first).unwrap().is_some());
}

#[test]
fn import_local_validates_inputs_imports_new_images_and_deduplicates_md5() {
    let (f, _, m1) = fixture();
    let local_path = f.directory.path().join("local_new.png");
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
        800,
        960,
        image::Rgb([12, 34, 56]),
    ))
    .save(&local_path)
    .unwrap();
    let local_str = local_path.to_str().unwrap().to_owned();

    // Read-only servers cannot import local files.
    assert!(
        service(&f, false)
            .execute(
                "import_local",
                json!({
                    "paths": [local_str],
                    "collection_id": f.collection,
                    "reason": "test",
                    "model": "test-model",
                }),
            )
            .is_error
    );

    let s = service(&f, true);
    // Rejects invalid path combinations, missing files, internal paths, and duplicates.
    let missing = f.directory.path().join("missing.png");
    for bad in [
        json!({"paths": [], "collection_id": f.collection, "reason": "test", "model": "m"}),
        json!({
            "paths": [local_str],
            "collection_id": f.collection,
            "collection": "x",
            "reason": "test",
            "model": "m"
        }),
        json!({"paths": [local_str], "reason": "test", "model": "m"}),
        json!({
            "paths": ["relative.png"],
            "collection_id": f.collection,
            "reason": "test",
            "model": "m"
        }),
        json!({
            "paths": [missing],
            "collection_id": f.collection,
            "reason": "test",
            "model": "m"
        }),
        json!({
            "paths": [m1.path],
            "collection_id": f.collection,
            "reason": "test",
            "model": "m"
        }),
        json!({
            "paths": [local_str, local_str],
            "collection_id": f.collection,
            "reason": "test",
            "model": "m"
        }),
    ] {
        assert!(s.execute("import_local", bad).is_error);
    }

    let imported = ok(
        &s,
        "import_local",
        json!({
            "paths": [local_str],
            "collection_id": f.collection,
            "character": "local_character",
            "general_tags": "1girl solo",
            "keep": true,
            "reason": "Import local frame",
            "model": "test-model",
        }),
    );
    assert_eq!(imported["collection_id"], f.collection);
    assert_eq!(imported["collection_created"], false);
    assert_eq!(imported["imported_count"], 1);
    assert_eq!(imported["duplicate_count"], 0);
    assert_eq!(imported["items"][0]["status"], "imported");
    assert_eq!(imported["items"][0]["dimensions"], json!([800, 960]));
    assert_eq!(imported["items"][0]["keep"], true);

    let new_id = imported["items"][0]["id"].as_i64().unwrap();
    let stored = f.repo.media_by_id(new_id).unwrap().unwrap();
    assert_eq!(stored.post.id, 0);
    assert!(stored.post.file_url.is_none());
    assert!(stored.path.is_file());
    let sources: i64 = f
        .repo
        .connection
        .query_row(
            "SELECT count(*) FROM media_sources WHERE media_id=?1",
            [new_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sources, 0);

    // Downstream view, 32-aligned crop, and annotation work cleanly on imported local media.
    let viewed = ok(&s, "view", json!({"media_id": new_id}));
    let sha = viewed["sha256"].as_str().unwrap().to_owned();
    let preview = ok(
        &s,
        "crop",
        json!({
            "media_id": new_id,
            "expected_sha256": sha,
            "bbox_1000_xyxy": [0, 0, 1000, 1000],
            "ratio": "1:1",
            "apply": false,
            "reason": "32-aligned crop",
            "model": "test-model",
        }),
    );
    let preview_sha = preview["preview_sha256"].as_str().unwrap().to_owned();
    let applied = ok(
        &s,
        "crop",
        json!({
            "media_id": new_id,
            "expected_sha256": sha,
            "bbox_1000_xyxy": [0, 0, 1000, 1000],
            "ratio": "1:1",
            "preview_sha256": preview_sha,
            "apply": true,
            "reason": "32-aligned crop",
            "model": "test-model",
        }),
    );
    let cropped_sha = applied["media"]["sha256"].as_str().unwrap().to_owned();
    ok(&s, "view", json!({"media_id": new_id}));
    let saved = ok(
        &s,
        "annotate",
        json!({
            "media_id": new_id,
            "expected_sha256": cropped_sha,
            "caption": "A solo frame in dark blue tones.",
            "tags": ["1girl", "solo"],
            "text_regions": [],
            "special_elements": [],
            "visual_regions": [],
            "reason": "Annotate imported local frame",
            "model": "test-model",
        }),
    );
    assert_eq!(saved["status"], "saved");

    // Re-importing the exact same file into a new named collection deduplicates by MD5 and attaches it.
    let dedup = ok(
        &s,
        "import_local",
        json!({
            "paths": [local_str],
            "collection": "local_extra_batch",
            "reason": "Attach duplicate to new collection",
            "model": "test-model",
        }),
    );
    assert_eq!(dedup["collection_created"], true);
    assert_eq!(dedup["imported_count"], 0);
    assert_eq!(dedup["duplicate_count"], 1);
    assert_eq!(dedup["items"][0]["id"], new_id);
    assert_eq!(dedup["items"][0]["status"], "duplicate_attached");
    let extra_col = dedup["collection_id"].as_i64().unwrap();
    let refreshed = f.repo.media_by_id(new_id).unwrap().unwrap();
    assert!(refreshed.collections.contains(&f.collection));
    assert!(refreshed.collections.contains(&extra_col));
}

#[test]
fn safe_download_queue_keeps_its_route_on_resume_and_reuses_source_identity() {
    use bdm_domain::{
        catalog::{CollectionKind, SourceTag},
        sources::{DownloadSource, SourceProvider},
    };
    let (mut f, _, _) = fixture();
    let col = f
        .repo
        .add(
            CollectionKind::Character,
            &SourceTag {
                provider: SourceProvider::Gelbooru,
                id: 9,
                name: "character".into(),
                category: 4,
                post_count: 5,
            },
        )
        .unwrap()
        .record
        .id;
    let s = service(&f, true);
    let saved = ok(
        &s,
        "download_submit",
        json!({"request_id":"safe-download","collection_id":col,"source":"safebooru"}),
    );
    let id = saved["download_id"].as_i64().unwrap();
    let replay = ok(
        &s,
        "download_submit",
        json!({"request_id":"safe-download","collection_id":col,"source":"safedanbooru"}),
    );
    assert_eq!(replay["download_id"], id);
    drop(s);
    let s = service(&f, true);
    let state = ok(&s, "download_status", json!({"download_id":id}));
    assert_eq!(state["provider"], "danbooru");
    assert_eq!(state["source_mode"], "Safebooru");
    assert_eq!(state["source_label"], "Safebooru");
    ok(
        &s,
        "download_control",
        json!({"download_id":id,"action":"pause"}),
    );
    ok(
        &s,
        "download_control",
        json!({"download_id":id,"action":"resume"}),
    );
    let job = f
        .repo
        .list_jobs()
        .unwrap()
        .into_iter()
        .find(|j| j.id == id)
        .unwrap();
    assert_eq!(job.source_mode, DownloadSource::Safebooru);
    assert_eq!(job.provider, SourceProvider::Danbooru);
    assert!(job.fallback_reason.is_none());
}

#[test]
fn complete_annotation_is_skipped_and_job_status_pages_keep_full_counts() {
    let (mut f, _, m) = fixture();
    let (s, item, _) = start_work(&f, m.id, "annotate");
    ok(&s, "work_view", leased_input(&item, "v", json!({})));
    ok(
        &s,
        "work_annotate",
        leased_input(
            &item,
            "save",
            json!({"caption":"A flat blue square.","reason":"Test","model":"test"}),
        ),
    );
    let submitted = ok(
        &s,
        "job_submit",
        json!({"request_id":"skip","media_ids":[m.id],"mode":"annotate","outputs":["caption"]}),
    );
    ok(&s, "jobs_tick", json!({}));
    let state = ok(&s, "job_status", json!({"job_id":submitted["job_id"]}));
    assert_eq!(state["counts"]["completed"], 1);
    assert!(ok(
        &s,
        "work_claim",
        json!({"owner":"test","job_id":submitted["job_id"]})
    )["items"]
        .as_array()
        .unwrap()
        .is_empty());
    // Synthetic catalog rows exercise pagination without downloading or writing
    // hundreds of image copies. Batch fixture setup into one transaction so
    // the test does not pay two durable commits per synthetic row.
    let tx = f.repo.connection.transaction().unwrap();
    let mut ids = vec![m.id];
    for index in 0..129 {
        tx.execute(
            "INSERT INTO media(md5,metadata,keep) SELECT ?2,metadata,0 FROM media WHERE id=?1",
            rusqlite::params![m.id, format!("synthetic-page-{index}")],
        )
        .unwrap();
        let id = tx.last_insert_rowid();
        tx.execute(
            "UPDATE media SET metadata=json_set(metadata,'$.id',?1) WHERE id=?1",
            [id],
        )
        .unwrap();
        ids.push(id);
    }
    tx.commit().unwrap();
    let submitted = ok(
        &s,
        "job_submit",
        json!({"request_id":"pages","media_ids":ids,"mode":"bucket"}),
    );
    let mut after = 0;
    let mut seen = BTreeSet::new();
    loop {
        let page = ok(
            &s,
            "job_status",
            json!({"job_id":submitted["job_id"],"after_id":after,"limit":17}),
        );
        assert_eq!(page["counts"]["local"], 130);
        assert!(page["plan"]["items"].is_null());
        let rows = page["items"].as_array().unwrap();
        assert!(rows.len() <= 17);
        for row in rows {
            assert!(seen.insert(row["work_id"].as_i64().unwrap()));
        }
        let Some(next) = page["next_after_id"].as_i64() else {
            break;
        };
        after = next;
    }
    assert_eq!(seen.len(), 130);
}

#[test]
fn export_job_runs_one_batch_and_reports_ineligible_images_as_deferred() {
    let (f, _, m) = fixture();
    let s = service(&f, true);
    let destination = f.directory.path().join("flat-export");
    let submitted = ok(
        &s,
        "job_submit",
        json!({"request_id":"export","mode":"export","media_ids":[m.id],"destination":destination,"text_kind":"caption"}),
    );
    ok(&s, "jobs_tick", json!({}));
    let state = ok(&s, "job_status", json!({"job_id":submitted["job_id"]}));
    assert_eq!(state["counts"]["deferred"], 1);
    assert_eq!(state["items"][0]["result"]["exported"], false);
    assert_eq!(
        f.repo
            .list_workflows()
            .unwrap()
            .iter()
            .filter(|j| j.kind == "export")
            .count(),
        1
    );
    assert!(!destination.join(format!("media_{}.png", m.id)).exists());
}
fn view(repo: &mut SqliteCatalog, settings: &Settings, id: i64) {
    tools::view(
        repo,
        settings,
        ViewArgs {
            media_id: id,
            original: false,
            bbox_1000_xyxy: None,
            preview: Default::default(),
        },
    )
    .unwrap();
}
fn crop_args(m: &bdm_domain::ingest::StoredMedia, apply: bool) -> CropArgs {
    CropArgs {
        media_id: m.id,
        expected_sha256: m.sha256.clone(),
        bbox_1000_xyxy: [20, 20, 980, 980],
        ratio: Some("1:1".into()),
        preview_sha256: None,
        apply,
        overwrite_original: false,
        reason: "Retain the complete subject with balanced margins".into(),
        model: "unit-test".into(),
        preview: Default::default(),
    }
}
fn assessment(m: &bdm_domain::ingest::StoredMedia, decision: Decision) -> AssessArgs {
    AssessArgs {
        curation: None,
        media_id: m.id,
        expected_sha256: m.sha256.clone(),
        aesthetic: Some(8.0),
        training_suitability: Some(9.0),
        composition: Some(8.0),
        detail: Some(9.0),
        watermark_present: None,
        retained_elements: Some(Vec::new()),
        style: "textured illustration".into(),
        decision,
        stage: AssessmentStage::Final,
        crop_candidate: false,
        crop_outcome: None,
        reason: "Clear retained detail and composition".into(),
        model: "unit-test".into(),
    }
}

#[test]
fn crop_requires_actual_view_and_preview_keeps_native_pixels_and_original_and_rejects_stale_hash() {
    let (mut f, settings, m) = fixture();
    let bytes = fs::read(&m.path).unwrap();
    assert!(tools::crop(&mut f.repo, &settings, crop_args(&m, true)).is_err());
    view(&mut f.repo, &settings, m.id);
    assert!(tools::crop(&mut f.repo, &settings, crop_args(&m, true)).is_err());
    tools::crop(&mut f.repo, &settings, crop_args(&m, false)).unwrap();
    assert_eq!(fs::read(&m.path).unwrap(), bytes);
    tools::crop(&mut f.repo, &settings, crop_args(&m, true)).unwrap();
    let saved = f.repo.media_by_id(m.id).unwrap().unwrap();
    assert_eq!(saved.dimensions(), (768, 768));
    assert_eq!(saved.current_extension(), "png");
    let original = image::load_from_memory(&bytes).unwrap();
    assert_eq!(
        image::open(&saved.path).unwrap().to_rgba8(),
        original.crop_imm(16, 16, 768, 768).to_rgba8()
    );
    assert_eq!(
        fs::read(
            &saved
                .edit
                .as_ref()
                .unwrap()
                .source_archive
                .as_ref()
                .unwrap()
                .path
        )
        .unwrap(),
        bytes
    );
    assert!(!saved.path.parent().unwrap().join(".edit-source").exists());
    assert!(tools::crop(&mut f.repo, &settings, crop_args(&m, true)).is_err());
    assert!(tools::assess(&mut f.repo, &settings, assessment(&saved, Decision::Keep)).is_err());
    view(&mut f.repo, &settings, m.id);
    tools::assess(&mut f.repo, &settings, assessment(&saved, Decision::Keep)).unwrap();
}

#[test]
fn annotations_use_local_identity_format_preserve_source_manual_bytes_and_quality() {
    let (mut f, settings, m) = fixture();
    view(&mut f.repo, &settings, m.id);
    let raw = fs::read(m.path.with_extension("raw_tags.txt")).unwrap();
    tools::assess(&mut f.repo, &settings, assessment(&m, Decision::Keep)).unwrap();
    let mut args = AnnotationArgs {
        training: None,
        instance_patch: None,
        expected_annotation_revision: None,
        media_id: m.id,
        expected_sha256: m.sha256.clone(),
        caption: Some("A colorful landscape with textured strokes.".into()),
        tags: Some(vec![
            "scenery".into(),
            "masterpiece".into(),
            "unknown tag".into(),
        ]),
        text_regions: Some(vec![]),
        special_elements: Some(vec![]),
        visual_regions: None,
        review_reasons: None,
        require_final_assessment: false,
        overwrite: false,
        reason: "Caption grounded in the actual image".into(),
        model: "unit-test".into(),
    };
    tools::annotate(&mut f.repo, &settings, args.clone()).unwrap();
    let caption = fs::read_to_string(m.path.with_extension("txt")).unwrap();
    assert_eq!(
        caption,
        "@artist, character, A colorful landscape with textured strokes."
    );
    let tags = fs::read_to_string(m.path.with_extension("tags.txt")).unwrap();
    assert_eq!(tags, "@artist, character, scenery");
    let score: f64 = f
        .repo
        .connection
        .query_row(
            "SELECT aesthetic FROM media_quality WHERE media_id=?1",
            [m.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(score, 8.0);
    let manual = b"\xef\xbb\xbfManual TXT\r\n\xff";
    fs::write(m.path.with_extension("txt"), manual).unwrap();
    args.caption = Some("A different factual description.".into());
    tools::annotate(&mut f.repo, &settings, args.clone()).unwrap();
    assert_eq!(fs::read(m.path.with_extension("txt")).unwrap(), manual);
    args.overwrite = true;
    tools::annotate(&mut f.repo, &settings, args).unwrap();
    assert!(fs::read_to_string(m.path.with_extension("txt"))
        .unwrap()
        .ends_with("A different factual description."));
    assert_eq!(
        fs::read(m.path.with_extension("raw_tags.txt")).unwrap(),
        raw
    );
    assert_eq!(f.repo.media_by_id(m.id).unwrap().unwrap().post, m.post);
}

#[test]
fn rejection_never_deletes_and_human_cancel_or_override_persists() {
    let (mut f, settings, m) = fixture();
    view(&mut f.repo, &settings, m.id);
    tools::assess(&mut f.repo, &settings, assessment(&m, Decision::Reject)).unwrap();
    let db = f.directory.path().join("catalog.sqlite3");
    assert!(snapshot(&db).unwrap().rejected.contains(&(m.id as usize)));
    assert!(m.path.exists());
    assert_eq!(crate::editing::hash(&m.path).unwrap(), m.sha256);
    f.repo
        .clear_agent_rejections(&BTreeSet::from([m.id]))
        .unwrap();
    assert!(snapshot(&db).unwrap().rejected.is_empty());
    tools::assess(&mut f.repo, &settings, assessment(&m, Decision::Reject)).unwrap();
    f.repo.set_media_keep(m.id, true).unwrap();
    assert!(snapshot(&db).unwrap().rejected.is_empty());
    let mut invalid = assessment(&m, Decision::Keep);
    invalid.aesthetic = Some(99.0);
    assert!(tools::assess(&mut f.repo, &settings, invalid).is_err());
}

#[test]
fn duplicate_scan_cannot_auto_delete_and_final_review_preserves_associations() {
    use image::ImageEncoder;
    let (mut f, settings, first) = fixture();
    let decoded = image::load_from_memory(&f.provider.bytes)
        .unwrap()
        .to_rgb8();
    let mut bytes = Vec::new();
    image::codecs::png::PngEncoder::new_with_quality(
        &mut bytes,
        image::codecs::png::CompressionType::Fast,
        image::codecs::png::FilterType::NoFilter,
    )
    .write_image(decoded.as_raw(), 800, 800, image::ExtendedColorType::Rgb8)
    .unwrap();
    let collection = f
        .repo
        .add(
            bdm_domain::catalog::CollectionKind::Character,
            &bdm_domain::catalog::SourceTag {
                provider: bdm_domain::sources::SourceProvider::Danbooru,
                id: 2,
                name: "other_character".into(),
                category: 4,
                post_count: 1,
            },
        )
        .unwrap()
        .record
        .id;
    f.provider.bytes = bytes;
    f.post.id += 1;
    f.post.file_size = f.provider.bytes.len() as u64;
    f.post.md5 = format!("{:x}", md5::Md5::digest(&f.provider.bytes));
    f.repo
        .import(
            &f.post,
            &f.directory.path().join("library"),
            collection,
            800,
            &AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    let second = f
        .repo
        .list_media()
        .unwrap()
        .into_iter()
        .find(|m| m.id != first.id)
        .unwrap();
    let mut vector = vec![0.0f32; 384];
    vector[0] = 1.0;
    for m in [&first, &second] {
        let hash = crate::workflows::phash(&m.path).unwrap();
        f.repo
            .connection
            .execute(
                "INSERT OR REPLACE INTO visual_features VALUES(?1,?2,?3,?4)",
                rusqlite::params![
                    m.id,
                    crate::visual::VERSION,
                    format!("{hash:016x}"),
                    serde_json::to_string(&vector).unwrap()
                ],
            )
            .unwrap();
    }
    tools::scan(
        &mut f.repo,
        &settings,
        ScanArgs {
            media_ids: vec![first.id, second.id],
            similarity: Some(0.95),
        },
    )
    .unwrap();
    assert_eq!(f.repo.list_media().unwrap().len(), 2);
    assert!(first.path.exists() && second.path.exists());
    assert!(f
        .repo
        .list_candidates()
        .unwrap()
        .iter()
        .any(|p| p.dual_confirmed() && p.state == "pending"));
    view(&mut f.repo, &settings, first.id);
    view(&mut f.repo, &settings, second.id);
    tools::pair(
        &mut f.repo,
        &settings,
        PairArgs {
            first_id: first.id,
            second_id: second.id,
            expected_sha256: [first.sha256.clone(), second.sha256.clone()],
            survivor_id: Some(first.id),
            reason: "Same pixels in different source encodings".into(),
            model: "unit-test".into(),
        },
    )
    .unwrap();
    assert_eq!(f.repo.list_media().unwrap().len(), 2);
    assert!(f
        .repo
        .candidate_rejected(first.id.min(second.id), first.id.max(second.id))
        .unwrap());
    assert!(f
        .repo
        .delete_review_scope(&BTreeSet::from([first.id, second.id]))
        .is_err());
    f.repo
        .delete_review_scope(&BTreeSet::from([second.id]))
        .unwrap();
    let retained = f.repo.media_by_id(first.id).unwrap().unwrap();
    assert!(retained.collections.contains(&collection));
    assert!(retained.collections.contains(&f.collection));
}

#[test]
fn read_only_and_library_boundary_are_enforced_and_mcp_tools_are_discoverable() {
    let (mut f, mut settings, m) = fixture();
    view(&mut f.repo, &settings, m.id);
    settings.writes = false;
    assert!(tools::assess(&mut f.repo, &settings, assessment(&m, Decision::Keep)).is_err());
    settings.library_root = f.directory.path().join("unrelated");
    fs::create_dir(&settings.library_root).unwrap();
    assert!(tools::view(
        &mut f.repo,
        &settings,
        ViewArgs {
            media_id: m.id,
            original: false,
            bbox_1000_xyxy: None,
            preview: Default::default(),
        }
    )
    .is_err());
    let server = AgentServer::open(
        &f.directory.path().join("catalog.sqlite3"),
        f.directory.path(),
        &f.directory.path().join("library"),
        false,
    )
    .unwrap();
    assert!(server
        .tool_router
        .list_all()
        .iter()
        .any(|t| t.name == "bdm_agent"));
}

#[test]
fn media_mutation_lock_is_an_os_file_lock_not_only_a_process_mutex() {
    let f = crate::workflow_tests::fixture();
    let lock = f.repo.media_lock.clone();
    let guard = lock.lock().unwrap();
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(f.directory.path().join("catalog.media.lock"))
        .unwrap();
    assert!(fs2::FileExt::try_lock_exclusive(&file).is_err());
    drop(guard);
    fs2::FileExt::try_lock_exclusive(&file).unwrap();
}

#[test]
fn collection_and_image_pages_are_bounded_and_can_be_traversed_without_dropped_ids() {
    fn text(result: ServiceReply) -> serde_json::Value {
        result.metadata
    }
    let (mut f, settings, m) = fixture();
    let mut after = 0;
    let mut seen = BTreeSet::new();
    loop {
        let page = text(
            tools::collections(
                &mut f.repo,
                &settings,
                ListArgs {
                    curation_queue: None,
                    limit: Some(1),
                    after_id: after,
                    collection: None,
                    collection_id: None,
                },
            )
            .unwrap(),
        );
        assert!(page.to_string().len() < 8192);
        let rows = page["collections"].as_array().unwrap();
        if rows.is_empty() {
            break;
        }
        assert_eq!(rows.len(), 1);
        assert!(seen.insert(rows[0]["id"].as_i64().unwrap()));
        after = page["next_after_id"].as_i64().unwrap();
    }
    assert_eq!(seen.len(), f.repo.list().unwrap().len());
    let page = text(tools::list(&mut f.repo, &settings, ListArgs::default()).unwrap());
    assert_eq!(page["images"][0]["id"], m.id);
    assert_eq!(page["next_after_id"], m.id);
}

fn payload(result: &ServiceReply) -> serde_json::Value {
    result.metadata.clone()
}

fn annotation_args(m: &bdm_domain::ingest::StoredMedia) -> AnnotationArgs {
    AnnotationArgs {
        training: None,
        instance_patch: None,
        expected_annotation_revision: None,
        media_id: m.id,
        expected_sha256: m.sha256.clone(),
        caption: Some("A landscape painted with textured strokes.".into()),
        tags: Some(vec!["scenery".into()]),
        text_regions: None,
        special_elements: None,
        visual_regions: None,
        review_reasons: None,
        require_final_assessment: false,
        overwrite: false,
        reason: "Inspect visible details".into(),
        model: "unit-test".into(),
    }
}

#[test]
fn redundancy_cleanup_is_allowed_but_large_tag_reduction_is_atomic_and_cannot_be_padded() {
    let (mut f, settings, mut m) = fixture();
    m.post.tag_string_general = "scenery blue_hair smile long_sleeves hair_ornament soft_lighting looking_at_viewer shirt skirt blush hairclip highres commentary_request".into();
    f.repo
        .connection
        .execute(
            "UPDATE media SET metadata=?1 WHERE id=?2",
            rusqlite::params![serde_json::to_string(&m).unwrap(), m.id],
        )
        .unwrap();
    let mut rules = f.repo.tag_rules().unwrap();
    for term in [
        "rim_lighting",
        "tree",
        "sky",
        "cloud",
        "grass",
        "flower",
        "water",
        "red_hair",
    ] {
        rules.categories.insert(term.into(), 0);
    }
    rules
        .aliases
        .insert("azure_hair".into(), "blue_hair".into());
    f.repo.save_tag_rules(&rules).unwrap();
    let inspected = payload(
        &tools::view(
            &mut f.repo,
            &settings,
            ViewArgs {
                media_id: m.id,
                original: false,
                bbox_1000_xyxy: None,
                preview: Default::default(),
            },
        )
        .unwrap(),
    );
    let baseline: Vec<String> =
        serde_json::from_value(inspected["tag_vocabulary"]["baseline_tags"].clone()).unwrap();
    assert_eq!(baseline.len(), 11);
    assert!(!baseline.contains(&"highres".into()));
    let old: Vec<_> = ["txt", "tags.txt", "raw_tags.txt"]
        .into_iter()
        .map(|ext| {
            (
                m.path.with_extension(ext),
                fs::read(m.path.with_extension(ext)).ok(),
            )
        })
        .collect();
    let mut args = annotation_args(&m);
    args.overwrite = true;
    args.reason = "Keep only concise highlights; authorized overwrite".into();
    args.tags = Some(vec!["scenery".into(), "smile".into()]);
    let error =
        tools::error_result(tools::annotate(&mut f.repo, &settings, args.clone()).unwrap_err())
            .metadata;
    assert_eq!(error["code"], "tag_coverage_incomplete");
    assert_eq!(error["next"]["removed_tags"].as_array().unwrap().len(), 9);
    for (path, bytes) in &old {
        assert_eq!(fs::read(path).ok(), *bytes);
    }
    args.tags = Some(
        [
            "scenery", "smile", "tree", "sky", "cloud", "grass", "flower", "water", "red hair",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
    );
    assert_eq!(
        tools::error_result(tools::annotate(&mut f.repo, &settings, args.clone()).unwrap_err())
            .metadata["code"],
        "tag_coverage_incomplete"
    );
    let mut complete = baseline;
    *complete.iter_mut().find(|t| *t == "blue hair").unwrap() = "azure hair".into();
    complete.extend(
        [
            "highres",
            "commentary request",
            "azure hair",
            "rim lighting",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    args.tags = Some(complete);
    let saved = payload(&tools::annotate(&mut f.repo, &settings, args.clone()).unwrap());
    assert_eq!(saved["status"], "partial"); // only excluded quality/management terms
    let tags = fs::read_to_string(m.path.with_extension("tags.txt")).unwrap();
    assert!(tags.contains("blue hair"));
    assert!(!tags.contains("highres"));
    assert_eq!(tags.matches("blue hair").count(), 1);
    // A small deletion is permitted; the model remains responsible for judging
    // whether this term actually duplicates retained visual information.
    args.tags.as_mut().unwrap().retain(|t| t != "rim lighting");
    let refined = payload(&tools::annotate(&mut f.repo, &settings, args).unwrap());
    assert_eq!(
        refined["tag_changes"]["removed_tags"],
        json!(["rim lighting"])
    );
    assert_eq!(refined["tag_changes"]["large_reduction"], false);
    assert!(!fs::read_to_string(m.path.with_extension("tags.txt"))
        .unwrap()
        .contains("rim lighting"));
    let (raw, bytes) = old
        .iter()
        .find(|(p, _)| {
            p.extension().is_some_and(|e| e == "txt")
                && p.to_string_lossy().ends_with("raw_tags.txt")
        })
        .unwrap();
    assert_eq!(fs::read(raw).ok(), *bytes);
    assert_eq!(crate::editing::hash(&m.path).unwrap(), m.sha256);
}

#[test]
fn edited_pixel_tag_baselines_do_not_reuse_old_source_terms_or_rebind_old_region_boxes() {
    let (mut f, settings, m) = fixture();
    let mut rules = f.repo.tag_rules().unwrap();
    for term in ["blue_hair", "smile", "shirt", "skirt", "blush", "long_hair"] {
        rules.categories.insert(term.into(), 0);
    }
    f.repo.save_tag_rules(&rules).unwrap();
    view(&mut f.repo, &settings, m.id);
    let mut args = annotation_args(&m);
    args.text_regions = Some(vec![crate::ai::TextRegion {
        text: "unreadable text".into(),
        kind: "watermark".into(),
        legibility: "unreadable".into(),
        bbox_1000_xyxy: [900, 900, 990, 990],
        ..Default::default()
    }]);
    tools::annotate(&mut f.repo, &settings, args).unwrap();
    let old_regions = tools::annotation_details(&f.repo, m.id).unwrap();
    tools::crop(&mut f.repo, &settings, crop_args(&m, false)).unwrap();
    tools::crop(&mut f.repo, &settings, crop_args(&m, true)).unwrap();
    let current = f.repo.media_by_id(m.id).unwrap().unwrap();
    // Simulate legacy metadata retained by another client after the crop.
    f.repo.save_annotation_details(m.id, &old_regions).unwrap();
    let inspected = payload(
        &tools::view(
            &mut f.repo,
            &settings,
            ViewArgs {
                media_id: m.id,
                original: false,
                bbox_1000_xyxy: None,
                preview: Default::default(),
            },
        )
        .unwrap(),
    );
    assert_eq!(inspected["tag_vocabulary"]["baseline_tags"], json!([]));
    let mut args = annotation_args(&current);
    args.caption = None;
    args.tags = Some(
        ["blue hair", "smile", "shirt", "skirt", "blush", "long hair"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
    );
    args.overwrite = true;
    // A stale region still requires explicit correction; don't silently relabel it.
    let stale =
        tools::error_result(tools::annotate(&mut f.repo, &settings, args.clone()).unwrap_err())
            .metadata;
    assert_eq!(stale["code"], "stale_annotation_details");
    args.text_regions = Some(vec![]);
    tools::annotate(&mut f.repo, &settings, args.clone()).unwrap();
    let before = tools::annotation_details(&f.repo, m.id).unwrap();
    assert_eq!(
        before.tags_image_sha256.as_deref(),
        Some(current.sha256.as_str())
    );
    assert_eq!(
        before.image_sha256.as_deref(),
        Some(current.sha256.as_str())
    );
    args.tags = Some(vec!["scenery".into()]);
    args.text_regions = None;
    let rejected =
        tools::error_result(tools::annotate(&mut f.repo, &settings, args).unwrap_err()).metadata;
    assert_eq!(rejected["code"], "tag_coverage_incomplete");
    assert_eq!(
        rejected["next"]["removed_tags"].as_array().unwrap().len(),
        6
    );
    assert_eq!(tools::annotation_details(&f.repo, m.id).unwrap(), before);
}

#[test]
fn annotation_rejections_explain_exact_terms_and_do_not_discard_caption_or_leak_source_metadata() {
    let (mut f, settings, mut m) = fixture();
    m.post.tag_string.push_str(" highres commentary_request");
    f.repo
        .connection
        .execute(
            "UPDATE media SET metadata=?1 WHERE id=?2",
            rusqlite::params![serde_json::to_string(&m).unwrap(), m.id],
        )
        .unwrap();
    view(&mut f.repo, &settings, m.id);
    let mut args = annotation_args(&m);
    args.tags = Some(vec![
        "invented visual term".into(),
        "masterpiece".into(),
        "artist".into(),
    ]);
    let response = payload(&tools::annotate(&mut f.repo, &settings, args.clone()).unwrap());
    assert_eq!(response["status"], "partial");
    assert_eq!(response["saved"], serde_json::json!(["caption"]));
    assert_eq!(response["tag_rejections"][0]["code"], "unknown_category");
    assert_eq!(response["tag_rejections"][1]["code"], "non_visual_metadata");
    assert_eq!(
        response["tag_rejections"][2]["code"],
        "identity_merged_locally"
    );
    assert!(response["tag_vocabulary"]["source_general"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("scenery")));
    assert_eq!(response["verification"]["sidecars_match"], true);
    assert_eq!(
        response["readback"][0]["content"],
        fs::read_to_string(m.path.with_extension("txt")).unwrap()
    );
    // A bad *unused* replacement caption must not prevent saving valid tags.
    args.caption = Some("@artist: this replacement must be preserved, not validated".into());
    args.tags = Some(vec!["scenery".into(), "unknown term".into()]);
    let response = payload(&tools::annotate(&mut f.repo, &settings, args).unwrap());
    assert_eq!(response["preserved"], serde_json::json!(["caption"]));
    assert_eq!(response["saved"], serde_json::json!(["tags"]));
    assert_eq!(
        fs::read_to_string(m.path.with_extension("tags.txt")).unwrap(),
        "@artist, character, scenery"
    );
}

#[test]
fn all_rejected_tags_leave_existing_files_untouched_and_omitted_details_are_preserved() {
    let (mut f, settings, m) = fixture();
    view(&mut f.repo, &settings, m.id);
    let regions = vec![crate::ai::TextRegion {
        text: "unreadable text".into(),
        bbox_1000_xyxy: [20, 20, 100, 50],
        kind: "watermark".into(),
        legibility: "unreadable".into(),
        ..Default::default()
    }];
    f.repo
        .save_annotation_details(
            m.id,
            &crate::ai::AnnotationDetails {
                schema_version: "test".into(),
                text_regions: regions.clone(),
                special_elements: vec!["cross_section".into()],
                user_hint: None,
                ..Default::default()
            },
        )
        .unwrap();
    let mut args = annotation_args(&m);
    args.caption = None;
    args.tags = Some(vec!["unknown term".into()]);
    let old = fs::read(m.path.with_extension("tags.txt")).unwrap();
    let response = payload(&tools::annotate(&mut f.repo, &settings, args.clone()).unwrap());
    assert_eq!(response["status"], "needs_correction");
    assert!(response["saved"].as_array().unwrap().is_empty());
    assert_eq!(fs::read(m.path.with_extension("tags.txt")).unwrap(), old);
    args.tags = Some(vec!["scenery".into()]);
    tools::annotate(&mut f.repo, &settings, args.clone()).unwrap();
    let details = f.repo.list_annotation_details().unwrap();
    assert_eq!(details[&m.id].text_regions, regions);
    assert_eq!(details[&m.id].special_elements, vec!["cross_section"]);
    args.overwrite = true;
    args.text_regions = Some(vec![]);
    tools::annotate(&mut f.repo, &settings, args).unwrap();
    let details = f.repo.list_annotation_details().unwrap();
    assert!(details[&m.id].text_regions.is_empty());
    assert_eq!(details[&m.id].special_elements, vec!["cross_section"]);
}

#[test]
fn view_supplies_usable_vocabulary_and_crop_errors_include_a_recovery_step() {
    let (mut f, settings, m) = fixture();
    let response = payload(
        &tools::view(
            &mut f.repo,
            &settings,
            ViewArgs {
                media_id: m.id,
                original: false,
                bbox_1000_xyxy: None,
                preview: Default::default(),
            },
        )
        .unwrap(),
    );
    assert!(response["tag_vocabulary"]["source_general"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("scenery")));
    assert!(response["next"].is_object());
    let error = tools::crop(&mut f.repo, &settings, crop_args(&m, true)).unwrap_err();
    let error = tools::error_result(error);
    assert!(error.is_error);
    assert_eq!(payload(&error)["code"], "crop_preview_required");
    assert_eq!(payload(&error)["next"]["tool"], "bdm_crop");
    assert_eq!(payload(&error)["next"]["args"]["apply"], false);
}

#[test]
fn compound_regions_roundtrip_to_dataset_index_and_preserve_review_history() {
    let (mut f, settings, m) = fixture();
    view(&mut f.repo, &settings, m.id);
    let mut args = annotation_args(&m);
    args.text_regions = Some(vec![crate::ai::TextRegion {
        text: "HELLO SPRING".into(),
        bbox_1000_xyxy: [30, 40, 390, 150],
        kind: "overlay".into(),
        legibility: "readable".into(),
        language: Some("en".into()),
        appearance: Some("Pale blue uppercase lettering.".into()),
        confidence: Some(0.8),
    }]);
    args.visual_regions = Some(vec![crate::ai::VisualRegion {
        kind: "detail_inset".into(),
        bbox_1000_xyxy: [700, 700, 980, 980],
        description: "An enlarged view of the flower.".into(),
        relation: "Separate framed inset at the lower right.".into(),
        confidence: None,
    }]);
    let response = payload(&tools::annotate(&mut f.repo, &settings, args).unwrap());
    assert_eq!(response["annotation_details"]["visual_region_count"], 1);
    f.repo.set_media_keep(m.id, true).unwrap();
    f.repo.review_artifact(m.id, "caption").unwrap();
    let raw = fs::read(m.path.with_extension("raw_tags.txt")).unwrap();
    let mut job = f.repo.new_workflow("export", vec![m.id]).unwrap();
    job.mode = "caption".into();
    job.export_layout = "flat".into();
    let root = f.directory.path().join("export");
    crate::export::run(
        &mut f.repo,
        &mut job,
        &root,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    let index_path = root.join("annotations.jsonl");
    let original = fs::read(&index_path).unwrap();
    let record: serde_json::Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(
        record["annotation_details"]["text_regions"][0]["confidence"],
        0.8
    );
    assert_eq!(
        record["annotation_details"]["visual_regions"][0]["kind"],
        "detail_inset"
    );
    assert_eq!(record["annotation_matches_source_current"], true);
    assert!(record["history"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["actor"] == "human"));
    assert!(record["history"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["data"]["annotation_details"]["visual_regions"][0]["kind"] == "detail_inset"));
    // Resume and repeated export update one row, not one duplicate per run.
    crate::export::run(
        &mut f.repo,
        &mut job,
        &root,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    assert_eq!(fs::read_to_string(&index_path).unwrap().lines().count(), 1);
    assert_eq!(
        fs::read(m.path.with_extension("raw_tags.txt")).unwrap(),
        raw
    );
    let receipt = root.join(".bdm-manifests/annotations-index.json");
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    fs::write(&receipt,serde_json::to_vec(&serde_json::json!({"schema":"bdm-annotation-index-receipt-v1","sha256":"old-sha","pending_sha256":saved["sha256"]})).unwrap()).unwrap();
    crate::export::run(
        &mut f.repo,
        &mut job,
        &root,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    // A user-modified index cannot be silently replaced.
    fs::write(&index_path, b"manual user index\n").unwrap();
    assert!(crate::export::run(
        &mut f.repo,
        &mut job,
        &root,
        &AtomicBool::new(false),
        |_| {}
    )
    .is_err());
    assert_eq!(fs::read(&index_path).unwrap(), b"manual user index\n");
}

#[test]
fn partial_decorative_text_confidence_and_stale_region_hash_are_checked() {
    let (mut f, settings, m) = fixture();
    view(&mut f.repo, &settings, m.id);
    let mut args = annotation_args(&m);
    let mut text = crate::ai::TextRegion {
        text: "SPR".into(),
        bbox_1000_xyxy: [30, 40, 390, 150],
        kind: "sign".into(),
        legibility: "partial".into(),
        ..Default::default()
    };
    assert!(text.is_valid());
    text.confidence = Some(1.1);
    assert!(!text.is_valid());
    text.confidence = None;
    let mut decorative = text.clone();
    decorative.legibility = "decorative".into();
    assert!(!decorative.is_valid());
    decorative.text = "unreadable text".into();
    assert!(decorative.is_valid());
    args.text_regions = Some(vec![text, decorative]);
    tools::annotate(&mut f.repo, &settings, args.clone()).unwrap();
    let old_details = f.repo.list_annotation_details().unwrap()[&m.id].clone();
    tools::crop(&mut f.repo, &settings, crop_args(&m, false)).unwrap();
    tools::crop(&mut f.repo, &settings, crop_args(&m, true)).unwrap();
    let cropped = f.repo.media_by_id(m.id).unwrap().unwrap();
    // Cropping normally invalidates quality details. Simulate stale imported
    // region metadata to check that it cannot be silently relabelled as fresh.
    f.repo.save_annotation_details(m.id, &old_details).unwrap();
    view(&mut f.repo, &settings, m.id);
    args.expected_sha256 = cropped.sha256.clone();
    args.overwrite = true;
    args.text_regions = None;
    let error =
        tools::error_result(tools::annotate(&mut f.repo, &settings, args.clone()).unwrap_err());
    assert_eq!(payload(&error)["code"], "stale_annotation_details");
    args.text_regions = Some(vec![]);
    args.visual_regions = Some(vec![]);
    args.special_elements = Some(vec![]);
    tools::annotate(&mut f.repo, &settings, args).unwrap();
    assert_eq!(
        f.repo.list_annotation_details().unwrap()[&m.id].image_sha256,
        Some(cropped.sha256)
    );
}

#[test]
fn uncertain_content_defers_training_without_deleting_originals() {
    let (mut f, settings, m) = fixture();
    f.repo.set_media_keep(m.id, true).unwrap();
    view(&mut f.repo, &settings, m.id);
    let mut args = annotation_args(&m);
    args.caption = None;
    args.tags = None;
    args.review_reasons = Some(vec![
        "Age cannot be determined reliably; manual review required.".into(),
    ]);
    let response = payload(&tools::annotate(&mut f.repo, &settings, args).unwrap());
    assert_eq!(response["status"], "review_saved");
    assert_eq!(response["next"]["action"], "human_review_queued");
    assert!(!f.repo.media_by_id(m.id).unwrap().unwrap().keep);
    assert_eq!(
        f.repo.agent_review_value(m.id).unwrap().unwrap()["decision"],
        "defer"
    );
    assert!(m.path.is_file());
    let mut preliminary = assessment(&m, Decision::Defer);
    preliminary.stage = AssessmentStage::Preliminary;
    preliminary.crop_candidate = true;
    assert!(tools::assess(&mut f.repo, &settings, preliminary).is_err());
    assert!(
        !f.repo.agent_review_value(m.id).unwrap().unwrap()["report"]["review_reasons"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let error = tools::assess(&mut f.repo, &settings, assessment(&m, Decision::Keep)).unwrap_err();
    assert_eq!(
        payload(&tools::error_result(error))["code"],
        "human_review_required"
    );
}

#[test]
fn crop_first_candidate_cannot_reject_or_annotate_until_final_crop_assessment() {
    let (mut f, settings, m) = fixture();
    f.repo.set_media_keep(m.id, true).unwrap();
    view(&mut f.repo, &settings, m.id);
    let mut initial = assessment(&m, Decision::Reject);
    initial.stage = AssessmentStage::Preliminary;
    initial.crop_candidate = true;
    initial.aesthetic = Some(3.0);
    let response = payload(&tools::assess(&mut f.repo, &settings, initial.clone()).unwrap());
    assert_eq!(response["decision"], "defer");
    assert_eq!(response["queued_for_deletion"], false);
    assert_eq!(response["next"]["tool"], "bdm_crop");
    assert!(!f.repo.media_by_id(m.id).unwrap().unwrap().keep);
    assert!(snapshot(&f.directory.path().join("catalog.sqlite3"))
        .unwrap()
        .rejected
        .is_empty());
    let error =
        tools::assess(&mut f.repo, &settings, assessment(&m, Decision::Reject)).unwrap_err();
    assert_eq!(
        payload(&tools::error_result(error))["code"],
        "crop_first_required"
    );
    initial.crop_candidate = false;
    assert!(tools::assess(&mut f.repo, &settings, initial).is_err());
    let mut annotation = annotation_args(&m);
    annotation.require_final_assessment = true;
    assert!(tools::annotate(&mut f.repo, &settings, annotation.clone()).is_err());
    tools::crop(&mut f.repo, &settings, crop_args(&m, false)).unwrap();
    tools::crop(&mut f.repo, &settings, crop_args(&m, true)).unwrap();
    let cropped = f.repo.media_by_id(m.id).unwrap().unwrap();
    annotation.expected_sha256 = cropped.sha256.clone();
    view(&mut f.repo, &settings, m.id);
    assert!(tools::annotate(&mut f.repo, &settings, annotation.clone()).is_err());
    let mut final_result = assessment(&cropped, Decision::Keep);
    final_result.crop_outcome = Some(CropOutcome::Applied);
    tools::assess(&mut f.repo, &settings, final_result).unwrap();
    let response = payload(&tools::annotate(&mut f.repo, &settings, annotation).unwrap());
    assert_eq!(response["status"], "saved");
    assert!(f.repo.media_by_id(m.id).unwrap().unwrap().keep);
    let mut export = f.repo.new_workflow("export", vec![m.id]).unwrap();
    export.mode = "caption".into();
    export.export_layout = "flat".into();
    let destination = f.directory.path().join("curated-export");
    crate::export::run(
        &mut f.repo,
        &mut export,
        &destination,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    let row: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(destination.join("annotations.jsonl")).unwrap())
            .unwrap();
    assert!(row["history"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["action"] == "agent_assessment" && e["data"]["stage"] == "preliminary"));
    assert!(row["history"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["action"] == "agent_assessment" && e["data"]["stage"] == "final"));
}

#[test]
fn unhelpful_crop_requires_preview_then_final_rejection_removes_training_approval() {
    let (mut f, settings, m) = fixture();
    view(&mut f.repo, &settings, m.id);
    let original = fs::read(&m.path).unwrap();
    let mut initial = assessment(&m, Decision::Defer);
    initial.stage = AssessmentStage::Preliminary;
    initial.crop_candidate = true;
    tools::assess(&mut f.repo, &settings, initial).unwrap();
    let mut final_result = assessment(&m, Decision::Reject);
    final_result.crop_outcome = Some(CropOutcome::NotImproved);
    assert!(tools::assess(&mut f.repo, &settings, final_result.clone()).is_err());
    tools::crop(&mut f.repo, &settings, crop_args(&m, false)).unwrap();
    let response = payload(&tools::assess(&mut f.repo, &settings, final_result).unwrap());
    assert_eq!(response["queued_for_deletion"], true);
    assert!(!f.repo.media_by_id(m.id).unwrap().unwrap().keep);
    assert_eq!(fs::read(&m.path).unwrap(), original);
    f.repo.set_media_keep(m.id, true).unwrap();
    tools::assess(&mut f.repo, &settings, assessment(&m, Decision::Reject)).unwrap();
    assert!(!f.repo.media_by_id(m.id).unwrap().unwrap().keep);
}

#[test]
fn preliminary_score_and_state_roll_back_together_if_review_commit_fails() {
    let (mut f, settings, m) = fixture();
    view(&mut f.repo, &settings, m.id);
    f.repo.connection.execute_batch("CREATE TRIGGER fail_assessment_commit BEFORE UPDATE OF keep ON media BEGIN SELECT RAISE(ABORT,'test rollback'); END;").unwrap();
    let mut initial = assessment(&m, Decision::Keep);
    initial.stage = AssessmentStage::Preliminary;
    initial.crop_candidate = true;
    assert!(tools::assess(&mut f.repo, &settings, initial).is_err());
    assert!(f.repo.agent_review_value(m.id).unwrap().is_none());
}

#[test]
fn delete_media_deletes_unreviewed_or_leased_guarded_items_and_preserves_survivor() {
    use image::ImageEncoder;
    let (mut f, _, m1) = fixture();
    let decoded = image::load_from_memory(&f.provider.bytes)
        .unwrap()
        .to_rgb8();
    let mut bytes = Vec::new();
    image::codecs::png::PngEncoder::new_with_quality(
        &mut bytes,
        image::codecs::png::CompressionType::Fast,
        image::codecs::png::FilterType::NoFilter,
    )
    .write_image(decoded.as_raw(), 800, 800, image::ExtendedColorType::Rgb8)
    .unwrap();
    f.provider.bytes = bytes;
    f.post.id += 1;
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
    let m2 = f
        .repo
        .list_media()
        .unwrap()
        .into_iter()
        .find(|m| m.id != m1.id)
        .unwrap();

    // A conflict on the last member must leave the entire batch untouched,
    // even when a native host attempts to prepare the actual approval.
    assert!(service(&f, true)
        .review_deletion(
            "delete_media",
            json!({
                "media_ids":[m1.id,m2.id], "expected_sha256":[m1.sha256,"stale"],
                "confirm":true, "reason":"batch conflict", "model":"test-model"
            })
        )
        .is_err());
    let stale = service(&f, true).execute(
        "delete_media",
        json!({
            "media_ids": [m1.id, m2.id],
            "expected_sha256": [m1.sha256, "stale"],
            "confirm": true,
            "reason": "batch conflict",
            "model": "test-model",
        }),
    );
    assert!(stale.is_error);
    for item in [&m1, &m2] {
        assert!(item.path.is_file());
        assert!(f.repo.media_by_id(item.id).unwrap().is_some());
    }

    // Read-only servers cannot delete media.
    assert!(
        service(&f, false)
            .execute(
                "delete_media",
                json!({
                    "media_ids": [m2.id],
                    "confirm": true,
                    "reason": "test",
                    "model": "test-model",
                }),
            )
            .is_error
    );

    let s = service(&f, true);
    // Requires confirm=true and valid expected_sha256 when provided.
    assert!(
        s.execute(
            "delete_media",
            json!({
                "media_ids": [m2.id],
                "confirm": false,
                "reason": "user confirmed",
                "model": "test-model",
            }),
        )
        .is_error
    );
    assert!(
        s.execute(
            "delete_media",
            json!({
                "media_ids": [m2.id],
                "expected_sha256": ["wrong-hash"],
                "confirm": true,
                "reason": "user confirmed",
                "model": "test-model",
            }),
        )
        .is_error
    );

    // Direct deletion works without prior agent_reviews rejection and preserves survivor links.
    let deleted = reviewed_delete(
        &s,
        "delete_media",
        json!({
            "media_ids": [m2.id],
            "expected_sha256": [m2.sha256],
            "survivor_id": m1.id,
            "confirm": true,
            "reason": "user deleted duplicate directly",
            "model": "test-model",
        }),
    );
    assert_eq!(deleted["deleted_ids"], json!([m2.id]));
    assert_eq!(deleted["deleted_count"], 1);
    assert_eq!(deleted["files_deleted"], 1);
    assert_eq!(deleted["survivor_id"], m1.id);
    assert!(f.repo.media_by_id(m2.id).unwrap().is_none());
    assert!(!m2.path.exists());
    assert!(f.repo.media_by_id(m1.id).unwrap().is_some());

    // Media referenced by completed agent_work rows can also be deleted without FK failure.
    let (s_work, item, _) = start_work(&f, m1.id, "annotate");
    ok(&s_work, "work_view", leased_input(&item, "view", json!({})));
    ok(
        &s_work,
        "work_annotate",
        leased_input(
            &item,
            "save",
            json!({"caption": "A blue square.", "reason": "Observed", "model": "test"}),
        ),
    );
    let deleted_after_work = reviewed_delete(
        &s_work,
        "delete_media",
        json!({
            "media_ids": [m1.id],
            "expected_sha256": [m1.sha256],
            "confirm": true,
            "reason": "delete after completed work",
            "model": "test-model",
        }),
    );
    assert_eq!(deleted_after_work["deleted_count"], 1);
    assert!(f.repo.media_by_id(m1.id).unwrap().is_none());
}

#[test]
fn overwrite_media_commits_cropped_edit_and_replaces_pixels_from_local_file() {
    let (f, _, m) = fixture();
    let s = service(&f, true);
    let viewed = ok(&s, "view", json!({"media_id": m.id}));
    let initial_sha = viewed["sha256"].as_str().unwrap().to_owned();

    let mut other = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
    let before = other.media_by_id(m.id).unwrap().unwrap();

    // Crop with overwrite_original=false leaves preserved original on disk.
    let preview = ok(
        &s,
        "crop",
        json!({
            "media_id": m.id,
            "expected_sha256": initial_sha,
            "bbox_1000_xyxy": [20, 20, 980, 980],
            "ratio": "1:1",
            "apply": false,
            "reason": "Center 1:1 crop",
            "model": "test-model",
        }),
    );
    let preview_sha = preview["preview_sha256"].as_str().unwrap().to_owned();
    let applied = ok(
        &s,
        "crop",
        json!({
            "media_id": m.id,
            "expected_sha256": initial_sha,
            "bbox_1000_xyxy": [20, 20, 980, 980],
            "ratio": "1:1",
            "preview_sha256": preview_sha,
            "apply": true,
            "reason": "Center 1:1 crop",
            "model": "test-model",
        }),
    );
    let cropped_sha = applied["media"]["sha256"].as_str().unwrap().to_owned();
    let cropped = f.repo.media_by_id(m.id).unwrap().unwrap();
    let archive_path = cropped
        .edit
        .as_ref()
        .and_then(|e| e.source_archive.as_ref())
        .unwrap()
        .path
        .clone();
    assert!(archive_path.is_file());

    // The other connection still holds the pre-crop version.
    assert!(matches!(
        other.commit_current_edit_overwrite(m.id, &before.sha256),
        Err(IngestError::Integrity)
    ));
    assert!(archive_path.is_file());
    let after = other.media_by_id(m.id).unwrap().unwrap();
    assert_eq!(after.sha256, cropped_sha);

    // Commit current edit permanently removes the preserved original archive.
    let committed = ok(
        &s,
        "overwrite_media",
        json!({
            "media_id": m.id,
            "expected_sha256": cropped_sha,
            "commit_current_edit": true,
            "confirm": true,
            "reason": "Overwrite original with cropped image",
            "model": "test-model",
        }),
    );
    assert_eq!(committed["overwritten"], true);
    assert_eq!(committed["mode"], "commit_current_edit");
    assert!(!archive_path.exists());
    let after_commit = f.repo.media_by_id(m.id).unwrap().unwrap();
    assert!(after_commit
        .edit
        .as_ref()
        .and_then(|e| e.source_archive.as_ref())
        .is_none());

    // Overwrite from an external local file replaces stored pixels, thumbnail, and dimensions.
    let replacement_path = f.directory.path().join("replacement.png");
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
        960,
        1280,
        image::Rgb([200, 100, 50]),
    ))
    .save(&replacement_path)
    .unwrap();
    let replacement_bytes = fs::read(&replacement_path).unwrap();
    let expected_new_sha = format!("{:x}", sha2::Sha256::digest(&replacement_bytes));

    assert!(
        s.execute(
            "overwrite_media",
            json!({
                "media_id": m.id,
                "expected_sha256": cropped_sha,
                "source_path": replacement_path,
                "commit_current_edit": true,
                "confirm": true,
                "reason": "Invalid conflicting args",
                "model": "test-model",
            }),
        )
        .is_error
    );

    let replaced = ok(
        &s,
        "overwrite_media",
        json!({
            "media_id": m.id,
            "expected_sha256": cropped_sha,
            "source_path": replacement_path,
            "confirm": true,
            "reason": "Replace image with externally edited crop",
            "model": "test-model",
        }),
    );
    assert_eq!(replaced["overwritten"], true);
    assert_eq!(replaced["mode"], "source_path");
    assert_eq!(replaced["media"]["dimensions"], json!([960, 1280]));
    assert_eq!(replaced["media"]["sha256"], expected_new_sha);
    let final_media = f.repo.media_by_id(m.id).unwrap().unwrap();
    assert_eq!(final_media.dimensions(), (960, 1280));
    assert_eq!(fs::read(&final_media.path).unwrap(), replacement_bytes);

    // One-step bdm_crop with overwrite_original=true also leaves no preserved original archive.
    let v2 = ok(&s, "view", json!({"media_id": m.id}));
    let sha2 = v2["sha256"].as_str().unwrap().to_owned();
    let p2 = ok(
        &s,
        "crop",
        json!({
            "media_id": m.id,
            "expected_sha256": sha2,
            "bbox_1000_xyxy": [0, 0, 1000, 1000],
            "ratio": "3:4",
            "apply": false,
            "reason": "Aligned 3:4 crop",
            "model": "test-model",
        }),
    );
    let p2_sha = p2["preview_sha256"].as_str().unwrap().to_owned();
    ok(
        &s,
        "crop",
        json!({
            "media_id": m.id,
            "expected_sha256": sha2,
            "bbox_1000_xyxy": [0, 0, 1000, 1000],
            "ratio": "3:4",
            "preview_sha256": p2_sha,
            "apply": true,
            "overwrite_original": true,
            "reason": "Aligned 3:4 crop with overwrite",
            "model": "test-model",
        }),
    );
    let post_crop = f.repo.media_by_id(m.id).unwrap().unwrap();
    assert!(post_crop
        .edit
        .as_ref()
        .and_then(|e| e.source_archive.as_ref())
        .is_none());
}

#[test]
fn agent_character_review_blocks_ambiguous_keep_until_overridden_and_supports_decide_workflow() {
    struct MockProvider;
    impl bdm_ports::TagProvider for MockProvider {
        fn lookup(
            &self,
            name: &str,
        ) -> Result<Option<bdm_domain::catalog::SourceTag>, bdm_ports::CatalogError> {
            Ok(Some(bdm_domain::catalog::SourceTag {
                provider: bdm_domain::sources::SourceProvider::Danbooru,
                id: 7,
                name: name.into(),
                category: 4,
                post_count: 10,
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

    let (mut f, settings, mut m) = fixture();
    m.post.tag_string = "ceobe_(arknights) kay_(arknights) 2girls".into();
    m.post.tag_string_character = "ceobe_(arknights) kay_(arknights)".into();
    m.post.tag_string_general = "2girls".into();
    f.repo
        .connection
        .execute(
            "UPDATE media SET metadata=?1 WHERE id=?2",
            rusqlite::params![serde_json::to_string(&m).unwrap(), m.id],
        )
        .unwrap();
    let mut rules = f.repo.tag_rules().unwrap();
    rules.categories.insert("kay_(arknights)".into(), 4);
    rules.categories.insert("ceobe_(arknights)".into(), 4);
    f.repo.save_tag_rules(&rules).unwrap();

    let discovered = payload(
        &tools::character_relations_discover_with_provider(
            &mut f.repo,
            &MockProvider,
            CharacterRelationsDiscoverArgs {
                collection: None,
                collection_id: None,
                media_ids: Some(vec![m.id]),
                refresh: false,
                auto_verify: false,
            },
            false,
        )
        .unwrap(),
    );
    assert_eq!(discovered["discovery"]["pending_total"], 1);
    assert_eq!(discovered["pending"][0]["base"], "ceobe_(arknights)");

    let s = service(&f, true);
    let decided = ok(
        &s,
        "character_relations_decide",
        json!({
            "decisions": [{
                "base": "ceobe_(arknights)",
                "variant": "kay_(arknights)",
                "action": "confirm"
            }]
        }),
    );
    assert_eq!(decided["verified"].as_array().unwrap().len(), 1);
    assert_eq!(decided["ambiguous_media"].as_array().unwrap().len(), 1);

    let status = ok(
        &s,
        "character_relations_status",
        json!({"media_ids": [m.id]}),
    );
    assert_eq!(
        status["ambiguous_media"][0]["hierarchy"]["ambiguous_bases"],
        json!(["ceobe_(arknights)"])
    );

    let viewed = payload(
        &tools::view(
            &mut f.repo,
            &settings,
            ViewArgs {
                media_id: m.id,
                original: false,
                bbox_1000_xyxy: None,
                preview: Default::default(),
            },
        )
        .unwrap(),
    );
    assert_eq!(viewed["character_hierarchy"]["needs_review"], true);

    let saved = payload(
        &tools::annotate(
            &mut f.repo,
            &settings,
            AnnotationArgs {
                training: None,
                instance_patch: None,
                expected_annotation_revision: None,
                media_id: m.id,
                expected_sha256: m.sha256.clone(),
                caption: Some("Two dog-eared girls eating waffles side by side.".into()),
                tags: Some(vec!["2girls".into()]),
                text_regions: None,
                special_elements: None,
                visual_regions: None,
                review_reasons: None,
                require_final_assessment: false,
                overwrite: true,
                reason: "Initial visual annotation".into(),
                model: "unit-test".into(),
            },
        )
        .unwrap(),
    );
    assert!(saved["readback"][0]["content"]
        .as_str()
        .unwrap()
        .starts_with("ceobe (arknights), kay (arknights),"));
    assert_eq!(saved["character_hierarchy"]["needs_review"], true);

    let blocked = tools::assess(
        &mut f.repo,
        &settings,
        AssessArgs {
            curation: None,
            media_id: m.id,
            expected_sha256: m.sha256.clone(),
            stage: AssessmentStage::Final,
            aesthetic: Some(8.0),
            training_suitability: Some(8.0),
            composition: Some(8.0),
            detail: Some(8.0),
            watermark_present: Some(false),
            retained_elements: Some(Vec::new()),
            style: "anime".into(),
            decision: Decision::Keep,
            crop_candidate: false,
            crop_outcome: None,
            reason: "Attempt approve before resolving ambiguous base".into(),
            model: "unit-test".into(),
        },
    )
    .unwrap_err();
    assert!(blocked
        .to_string()
        .contains("character_hierarchy_review_required"));

    let resolved = payload(
        &tools::character_override(
            &mut f.repo,
            &settings,
            CharacterOverrideArgs {
                media_id: m.id,
                expected_sha256: m.sha256.clone(),
                keep_bases: vec!["ceobe_(arknights)".into()],
                drop_bases: Vec::new(),
                reason: "Confirmed original Ceobe and Endfield Kay appear separately".into(),
                model: "unit-test".into(),
            },
        )
        .unwrap(),
    );
    assert_eq!(resolved["character_hierarchy"]["needs_review"], false);

    let approved = payload(
        &tools::assess(
            &mut f.repo,
            &settings,
            AssessArgs {
                curation: None,
                media_id: m.id,
                expected_sha256: m.sha256.clone(),
                stage: AssessmentStage::Final,
                aesthetic: Some(8.0),
                training_suitability: Some(8.0),
                composition: Some(8.0),
                detail: Some(8.0),
                watermark_present: Some(false),
                retained_elements: Some(Vec::new()),
                style: "anime".into(),
                decision: Decision::Keep,
                crop_candidate: false,
                crop_outcome: None,
                reason: "Approved after resolving dual depiction".into(),
                model: "unit-test".into(),
            },
        )
        .unwrap(),
    );
    assert_eq!(approved["decision"], "keep");
}

mod curation;
mod training;

#[test]
fn human_confirmed_private_visual_tag_reaches_sidecar_without_changing_source() {
    let (mut f, settings, media) = fixture();
    f.repo.set_private_visual_tag("纸纹 雾光", true).unwrap();
    view(&mut f.repo, &settings, media.id);
    let mut args = annotation_args(&media);
    args.tags = Some(vec!["scenery".into(), "纸纹 雾光".into(), "未知词".into()]);
    let response = payload(&tools::annotate(&mut f.repo, &settings, args).unwrap());
    assert_eq!(
        response["verification"]["sidecars_match"], true,
        "{response}"
    );
    assert_eq!(response["tag_rejections"][0]["code"], "unknown_category");
    let saved = fs::read_to_string(media.path.with_extension("tags.txt")).unwrap();
    assert!(
        saved.contains("纸纹 雾光") && !saved.contains("未知词"),
        "{saved}"
    );
    let fresh = f.repo.media_by_id(media.id).unwrap().unwrap();
    assert_eq!(fresh.post.tag_string, media.post.tag_string);
    f.repo.set_private_visual_tag("纸纹 雾光", false).unwrap();
    assert_eq!(
        fs::read_to_string(media.path.with_extension("tags.txt")).unwrap(),
        saved
    );
}
