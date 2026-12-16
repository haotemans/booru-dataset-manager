//! Synthetic host observations exercise routing and persistence, not image recognition.
use super::*;
use serde_json::Value;

fn report(kind: &str, purposes: Value) -> Value {
    json!({"style":"graphic","reason":"Synthetic routing fixture","model":"test",
        "decision":"keep","retained_elements":[],
        "curation":{"artwork_type":kind,"suitable_for":purposes,
            "scores":{"completion":90,"technical_quality":80,"anatomy":null,
                "composition":80,"aesthetics":85,"clarity":83,"detail_quality":77,"training_value":90},
            "confidence":0.95,"strengths":["clear panel boundaries"],"defects":[],"watermarks":[]}})
}

fn standalone(m: &bdm_domain::ingest::StoredMedia) -> Value {
    let mut input = report("finished_illustration", json!(["foundation"]));
    input["media_id"] = json!(m.id);
    input["expected_sha256"] = json!(m.sha256);
    input
}

#[test]
fn low_completion_comic_blocks_compound_annotation_and_preserves_original() {
    let (f, _, m) = fixture();
    let (s, item, job) = start_work(&f, m.id, "curate");
    ok(&s, "work_view", leased_input(&item, "view", json!({})));
    let sidecar = m.path.with_extension("txt");
    let before = fs::read(&sidecar).unwrap();
    let mut assessment = report("low_completion_comic", json!(["foundation"]));
    assessment["curation"]["scores"]["completion"] = json!(25);
    let input = leased_input(
        &json!({"work_id":item["work_id"],"generation":item["generation"],"lease_token":item["lease_token"],"expected_sha256":item["expected_sha256"]}),
        "bad-comic",
        json!({"assessment":assessment,
        "annotation":{"caption":"Not approved.","model":"test","reason":"fixture"}}),
    );
    let saved = ok(&s, "work_finish", input.clone());
    assert_eq!(saved["assessment"]["decision"], "defer");
    assert_eq!(
        saved["assessment"]["curation_route"]["queue"],
        "human_review"
    );
    assert_eq!(saved["annotation_attempted"], false);
    assert_eq!(saved["next_stage"], "deferred");
    assert_eq!(ok(&s, "work_finish", input), saved);
    assert_eq!(
        ok(&s, "job_status", json!({"job_id":job}))["state"],
        "completed"
    );
    assert_eq!(fs::read(sidecar).unwrap(), before);
    assert!(!f.repo.media_by_id(m.id).unwrap().unwrap().keep);
    assert_eq!(crate::editing::hash(&m.path).unwrap(), m.sha256);
    let page = ok(
        &service(&f, false),
        "list",
        json!({"curation_queue":"human_review","collection_id":f.collection}),
    );
    assert_eq!(page["images"][0]["curation"]["scores"]["completion"], 25);
    assert_eq!(
        page["images"][0]["curation"]["scores"]["anatomy"],
        Value::Null
    );
    assert_eq!(page["images"][0]["sha256"], m.sha256);
}

#[test]
fn expression_sheet_has_independent_special_use_and_premium_admission() {
    let (f, _, m) = fixture();
    let s = service(&f, true);
    ok(&s, "view", json!({"media_id":m.id}));
    let mut input = standalone(&m);
    input["curation"]["artwork_type"] = json!("expression_sheet");
    input["curation"]["suitable_for"] = json!(["contact_sheet", "expression_transfer"]);
    let special = ok(&s, "assess", input.clone());
    assert_eq!(special["decision"], "defer");
    assert_eq!(special["curation_route"]["queue"], "special_use");
    assert_eq!(
        special["curation_route"]["eligible_for"],
        json!(["contact_sheet", "expression_transfer"])
    );
    assert_eq!(special["queued_for_deletion"], false);
    assert!(!f.repo.media_by_id(m.id).unwrap().unwrap().keep);
    let mut legacy = input.clone();
    legacy.as_object_mut().unwrap().remove("curation");
    assert_eq!(
        s.execute("assess", legacy).metadata["code"],
        "human_review_required"
    );
    input["curation"]["suitable_for"] = json!(["contact_sheet", "foundation"]);
    let premium = ok(&s, "assess", input);
    assert_eq!(premium["decision"], "keep");
    assert_eq!(premium["curation_route"]["queue"], "premium");
    assert_eq!(premium["image_sha256"], m.sha256);
    assert_eq!(
        premium["curation_route"]["eligible_for"],
        json!(["contact_sheet", "foundation"])
    );
    let checked = ok(&s, "list", json!({}));
    assert_eq!(checked["images"][0]["agent_review"]["aesthetic"], 8.5);
    assert!(f.repo.media_by_id(m.id).unwrap().unwrap().keep);
}

#[test]
fn contradictory_or_invalid_evidence_is_repairable_without_partial_review() {
    let (f, _, m) = fixture();
    let (s, item, _) = start_work(&f, m.id, "curate");
    let mut input = report("high_quality_comic", json!(["text_to_image"]));
    assert!(
        s.execute("work_assess", leased_input(&item, "no-view", input.clone()))
            .is_error
    );
    ok(&s, "work_view", leased_input(&item, "view", json!({})));
    for (i, (field, value)) in [
        ("/curation/confidence", json!(1.2)),
        ("/curation/scores/clarity", json!(101)),
        (
            "/curation/suitable_for",
            json!(["foundation", "foundation"]),
        ),
        ("/curation/strengths", json!([" "])),
        (
            "/curation/watermarks",
            json!([{"kind":"logo","impact":"retained","bbox":[940,900,930,910]}]),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut bad = input.clone();
        *bad.pointer_mut(field).unwrap() = value;
        let response = s.execute(
            "work_assess",
            leased_input(&item, &format!("invalid-{i}"), bad),
        );
        assert_eq!(
            response.metadata["code"], "invalid_curation",
            "{}",
            response.metadata
        );
        assert!(f.repo.agent_review_value(m.id).unwrap().is_none());
    }
    input["aesthetic"] = json!(9.9);
    assert_eq!(
        s.execute(
            "work_assess",
            leased_input(&item, "mismatch", input.clone())
        )
        .metadata["code"],
        "invalid_curation"
    );
    input["aesthetic"] = json!(8.5);
    let accepted = ok(&s, "work_assess", leased_input(&item, "corrected", input));
    assert_eq!(accepted["next_stage"], "annotation");
    assert_eq!(accepted["curation_route"]["queue"], "premium");
}

#[test]
fn uncertain_overlapping_or_croppable_watermarks_never_auto_reject() {
    let (f, _, m) = fixture();
    let s = service(&f, true);
    ok(&s, "view", json!({"media_id":m.id}));
    let mut input = standalone(&m);
    input["decision"] = json!("reject");
    input["curation"]["suitable_for"] = json!([]);
    input["curation"]["defects"] = json!(["Large obstruction"]);
    for impact in [
        "subject_overlap",
        "large_occlusion",
        "edge_crop",
        "uncertain",
    ] {
        input["curation"]["watermarks"] =
            json!([{"kind":"watermark","impact":impact,"bbox":[5,900,995,980]}]);
        let row = ok(&s, "assess", input.clone());
        assert_eq!(row["decision"], "defer");
        assert_eq!(row["queued_for_deletion"], false);
    }
    input["decision"] = json!("keep");
    input["curation"]["suitable_for"] = json!(["foundation"]);
    input["curation"]["watermarks"][0]["impact"] = json!("retained");
    assert_eq!(
        s.execute("assess", input.clone()).metadata["code"],
        "invalid_curation"
    );
    input["retained_elements"] = json!(["watermark"]);
    assert_eq!(ok(&s, "assess", input.clone())["decision"], "keep");
    input["curation"]["confidence"] = json!(0.5);
    let deferred = ok(&s, "assess", input);
    assert_eq!(deferred["curation_route"]["reasons"][0], "low_confidence");
    assert!(!f.repo.media_by_id(m.id).unwrap().unwrap().keep);
}

#[test]
fn process_or_variation_and_low_confidence_are_never_queued_for_deletion() {
    let (f, _, m) = fixture();
    let s = service(&f, true);
    ok(&s, "view", json!({"media_id":m.id}));
    let mut input = standalone(&m);
    input["decision"] = json!("reject");
    input["curation"]["suitable_for"] = json!([]);
    input["curation"]["defects"] = json!(["Unfinished lines"]);
    for kind in [
        "sketch",
        "lineart",
        "variation",
        "process_stage",
        "expression_sheet",
    ] {
        input["curation"]["artwork_type"] = json!(kind);
        let row = ok(&s, "assess", input.clone());
        assert_eq!(row["decision"], "defer");
        assert_eq!(row["queued_for_deletion"], false);
    }
    input["curation"]["artwork_type"] = json!("finished_illustration");
    input["curation"]["confidence"] = json!(0.85);
    assert_eq!(ok(&s, "assess", input)["decision"], "defer");
    assert!(snapshot(&f.directory.path().join("catalog.sqlite3"))
        .unwrap()
        .rejected
        .is_empty());
}

#[test]
fn human_override_survives_restart_and_agent_retries_without_duplicate_feedback() {
    let (mut f, _, m) = fixture();
    let s = service(&f, true);
    ok(&s, "view", json!({"media_id":m.id}));
    let mut input = standalone(&m);
    input["decision"] = json!("reject");
    input["curation"]["artwork_type"] = json!("low_completion_comic");
    input["curation"]["suitable_for"] = json!([]);
    input["curation"]["defects"] = json!(["Missing panels"]);
    input["curation"]["scores"]["completion"] = json!(27);
    let row = ok(&s, "assess", input.clone());
    assert_eq!(row["decision"], "reject");
    assert_eq!(row["queued_for_deletion"], true);
    assert_eq!(row["files_deleted"], 0);
    f.repo.set_media_keep(m.id, true).unwrap();
    f.repo.set_media_keep(m.id, true).unwrap();
    let count: i64 = f
        .repo
        .connection
        .query_row(
            "SELECT count(*) FROM audit_log WHERE action='curation_feedback'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
    let s = service(&f, true);
    ok(&s, "view", json!({"media_id":m.id}));
    assert_eq!(
        s.execute("assess", input.clone()).metadata["code"],
        "human_review_required"
    );
    input.as_object_mut().unwrap().remove("curation");
    assert_eq!(
        s.execute("assess", input).metadata["code"],
        "human_review_required"
    );
    let feedback = ok(&s, "list", json!({"curation_queue":"feedback"}));
    assert_eq!(
        feedback["images"][0]["human_override"]["error_type"],
        "false_negative"
    );
    assert_eq!(feedback["images"][0]["decision"], "keep");
    assert!(f.repo.media_by_id(m.id).unwrap().unwrap().keep);
    assert_eq!(crate::editing::hash(&m.path).unwrap(), m.sha256);
}

#[test]
fn sparse_queue_resumes_after_empty_page_and_skips_stale_review() {
    let (f, _, m) = fixture();
    let s = service(&f, true);
    ok(&s, "view", json!({"media_id":m.id}));
    ok(&s, "assess", standalone(&m));
    f.repo.connection.execute_batch("
        WITH RECURSIVE ids(n) AS (VALUES(2) UNION ALL SELECT n+1 FROM ids WHERE n<129)
        INSERT INTO media(id,md5,metadata,keep) SELECT n,'curation-'||n,m.metadata,0 FROM ids,media m WHERE m.id=1;
        INSERT INTO agent_reviews(media_id,image_sha256,decision,report)
          SELECT m.id,CASE WHEN m.id=129 THEN r.image_sha256 ELSE 'stale' END,r.decision,json_set(r.report,'$.media_id',m.id) FROM media m,agent_reviews r WHERE m.id>1 AND r.media_id=1;
        UPDATE agent_reviews SET image_sha256='old' WHERE media_id=1;").unwrap();
    let page = ok(&s, "list", json!({"curation_queue":"premium"}));
    assert_eq!(page["images"], json!([]));
    assert_eq!(page["examined"], 128);
    assert_eq!(page["next_after_id"], 128);
    let end = ok(
        &s,
        "list",
        json!({"curation_queue":"premium","after_id":page["next_after_id"]}),
    );
    assert_eq!(end["images"][0]["id"], 129);
    assert!(end["next_after_id"].is_null());
}

#[test]
fn manual_confirmation_fences_an_in_flight_annotation_even_when_keep_is_unchanged() {
    let (mut f, _, m) = fixture();
    let (s, item, _) = start_work(&f, m.id, "curate");
    ok(&s, "work_view", leased_input(&item, "view", json!({})));
    let approved = ok(
        &s,
        "work_assess",
        leased_input(
            &item,
            "premium",
            report("finished_illustration", json!(["foundation"])),
        ),
    );
    assert_eq!(approved["next_stage"], "annotation");
    let previous = fs::read(m.path.with_extension("txt")).unwrap();
    f.repo.set_media_keep(m.id, true).unwrap();
    let stale = s.execute(
        "work_annotate",
        leased_input(
            &item,
            "stale",
            json!({"caption":"Do not save.","model":"test","reason":"stale"}),
        ),
    );
    assert_eq!(stale.metadata["code"], "annotation_conflict");
    assert_eq!(previous, fs::read(m.path.with_extension("txt")).unwrap());
    assert!(f.repo.media_by_id(m.id).unwrap().unwrap().keep);
    let feedback = ok(&s, "list", json!({"curation_queue":"feedback"}));
    assert_eq!(feedback["images"][0]["assessed_decision"], "keep");
    assert_eq!(
        feedback["images"][0]["human_override"]["error_type"],
        "confirmation"
    );
}

#[test]
fn later_annotation_concern_does_not_erase_a_special_use_or_unlock_legacy_rejection() {
    let (f, _, m) = fixture();
    let s = service(&f, true);
    ok(&s, "view", json!({"media_id":m.id}));
    let mut input = standalone(&m);
    input["curation"]["suitable_for"] = json!(["sketch_to_image"]);
    input["curation"]["artwork_type"] = json!("sketch");
    ok(&s, "assess", input.clone());
    let mut concern = json!({"media_id":m.id,"expected_sha256":m.sha256,"model":"test","reason":"fixture","review_reasons":["uncertain layout"]});
    ok(&s, "annotate", concern.clone());
    let page = ok(&s, "list", json!({"curation_queue":"human_review"}));
    assert_eq!(page["images"][0]["curation"]["artwork_type"], "sketch");
    assert_eq!(
        page["images"][0]["annotation_hold"]["review_reasons"][0],
        "uncertain layout"
    );
    concern["review_reasons"] = json!([]);
    ok(&s, "annotate", concern);
    input["decision"] = json!("reject");
    input.as_object_mut().unwrap().remove("curation");
    assert_eq!(
        s.execute("assess", input).metadata["code"],
        "human_review_required"
    );
    assert!(!f.repo.media_by_id(m.id).unwrap().unwrap().keep);
}
