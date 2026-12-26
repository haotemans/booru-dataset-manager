use super::*;
use crate::agent::{
    tests::{fixture, ok, service},
    AgentService,
};
use crate::workflow_tests::Fixture;
use bdm_ports::IngestRepository;
use image::ImageEncoder;
use serde_json::Value;

struct PairFixture {
    f: Fixture,
    service: AgentService,
    first: StoredMedia,
    second: StoredMedia,
    pair: DuplicateCandidate,
}

impl PairFixture {
    fn new(change: impl FnOnce(&mut image::RgbImage)) -> Self {
        let (mut f, _, first) = fixture();
        let mut rgb = image::load_from_memory(&f.provider.bytes)
            .unwrap()
            .into_rgb8();
        change(&mut rgb);
        let mut data = Vec::new();
        image::codecs::png::PngEncoder::new_with_quality(
            &mut data,
            image::codecs::png::CompressionType::Fast,
            image::codecs::png::FilterType::NoFilter,
        )
        .write_image(rgb.as_raw(), 800, 800, image::ExtendedColorType::Rgb8)
        .unwrap();
        f.provider.bytes = data;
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
        let second = f.repo.list_media().unwrap().pop().unwrap();
        assert_ne!(first.sha256, second.sha256);
        let pair = DuplicateCandidate {
            first: first.id,
            second: second.id,
            phash_distance: Some(0),
            cosine: Some(1.0),
            category: None,
            model_version: Some("synthetic-test".into()),
            state: "pending".into(),
        };
        let service = service(&f, true);
        Self {
            f,
            service,
            first,
            second,
            pair,
        }
    }

    fn inspect(&mut self) {
        self.f.repo.save_candidate(&self.pair).unwrap();
        for m in [&self.first, &self.second] {
            ok(&self.service, "view", json!({"media_id":m.id}));
        }
    }

    fn input(&self) -> Value {
        // Reverse order deliberately. Candidate keys are sorted; caller SHA order is not.
        json!({"first_id":self.second.id,"second_id":self.first.id,
            "expected_sha256":[self.second.sha256,self.first.sha256],
            "survivor_id":self.first.id,"reason":"Inspect duplicate pair","model":"synthetic-test"})
    }

    fn unchanged(&self) {
        for media in [&self.first, &self.second] {
            assert_eq!(crate::editing::hash(&media.path).unwrap(), media.sha256);
            assert!(self.f.repo.agent_review_value(media.id).unwrap().is_none());
        }
        assert_eq!(
            self.f.repo.list_candidates().unwrap(),
            vec![self.pair.clone()]
        );
    }
}

#[test]
fn human_keep_both_and_unscanned_images_cannot_be_requeued_by_an_agent() {
    let mut p = PairFixture::new(|_| {});
    for id in [p.first.id, p.second.id] {
        ok(&p.service, "view", json!({"media_id":id}));
    }
    assert_eq!(
        p.service.execute("pair", p.input()).metadata["code"],
        "invalid_transition"
    );
    p.f.repo.save_candidate(&p.pair).unwrap();
    p.f.repo
        .resolve_candidate(
            &p.pair,
            &[p.first.sha256.clone(), p.second.sha256.clone()],
            None,
        )
        .unwrap();
    p.pair.state = "rejected".into();
    assert_eq!(
        p.service.execute("pair", p.input()).metadata["code"],
        "invalid_transition"
    );
    p.unchanged();
}

#[test]
fn a_local_variation_is_protected_even_with_two_perfect_retrieval_signals() {
    let mut p = PairFixture::new(|rgb| {
        for y in 200..240 {
            for x in 400..440 {
                rgb.put_pixel(x, y, image::Rgb([255, 255, 255]));
            }
        }
    });
    p.inspect();
    let reply = p.service.execute("pair", p.input());
    assert!(reply.is_error);
    assert_eq!(
        reply.metadata["next"]["action"],
        "keep_both_or_request_local_review"
    );
    let bbox = reply.metadata["next"]["difference_hint_bbox_1000_xyxy"]
        .as_array()
        .unwrap();
    assert!(bbox[0].as_u64().unwrap() <= 500 && bbox[2].as_u64().unwrap() >= 550);
    assert!(bbox[1].as_u64().unwrap() <= 250 && bbox[3].as_u64().unwrap() >= 300);
    p.unchanged();
    let mut input = p.input();
    input["survivor_id"] = Value::Null;
    let reply = ok(&p.service, "pair", input);
    assert_eq!(reply["queued_for_deletion"], false);
    p.pair.state = "rejected".into();
    p.unchanged();
}

#[test]
fn subtle_pixel_change_without_a_preview_hint_still_blocks_queueing() {
    let mut p = PairFixture::new(|rgb| rgb.put_pixel(0, 0, image::Rgb([1, 0, 0])));
    p.inspect();
    let reply = p.service.execute("pair", p.input());
    assert_eq!(
        reply.metadata["next"]["action"],
        "keep_both_or_request_local_review"
    );
    assert!(reply.metadata["next"]["difference_hint_bbox_1000_xyxy"].is_null());
    p.unchanged();
}

#[test]
fn manual_keep_and_existing_reviews_survive_overlapping_decisions() {
    let mut p = PairFixture::new(|_| {});
    p.inspect();
    p.f.repo.set_media_keep(p.second.id, true).unwrap();
    assert!(p.service.execute("pair", p.input()).is_error);
    p.unchanged();
    p.f.repo.set_media_keep(p.second.id, false).unwrap();
    state::save_review(
        &p.f.repo,
        p.second.id,
        &p.second.sha256,
        "defer",
        &json!({"reason":"manual review"}),
        None,
    )
    .unwrap();
    let before = p.f.repo.agent_review_value(p.second.id).unwrap();
    assert!(p.service.execute("pair", p.input()).is_error);
    assert_eq!(p.f.repo.agent_review_value(p.second.id).unwrap(), before);
    assert_eq!(p.f.repo.list_candidates().unwrap(), vec![p.pair]);
}

#[test]
fn failure_at_last_write_rolls_back_both_reviews_and_discovery_state() {
    let mut p = PairFixture::new(|_| {});
    p.inspect();
    p.f.repo
        .connection
        .execute_batch(
            "CREATE TRIGGER reject_duplicate_audit BEFORE INSERT ON audit_log
         WHEN NEW.action='agent_duplicate_decision'
         BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;",
        )
        .unwrap();
    assert!(p.service.execute("pair", p.input()).is_error);
    p.unchanged();
    p.f.repo
        .connection
        .execute_batch("DROP TRIGGER reject_duplicate_audit")
        .unwrap();
    let success = ok(&p.service, "pair", p.input());
    assert_eq!(
        success["decision"]["native_pixel_sha256"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    assert_eq!(success["queued_for_deletion"], true);
    assert_eq!(success["files_deleted"], 0);
    p.pair.state = "rejected".into();
    assert_eq!(p.f.repo.list_candidates().unwrap(), vec![p.pair.clone()]);
    assert!(p.service.execute("pair", p.input()).is_error);
    let retained = p.f.repo.media_by_id(p.first.id).unwrap().unwrap();
    assert!(!retained.keep);
    let annotate = p.service.execute("annotate",json!({"media_id":p.first.id,"expected_sha256":p.first.sha256,
        "caption":"A synthetic test.","require_final_assessment":true,"reason":"test","model":"synthetic-test"}));
    assert_eq!(annotate.metadata["code"], "final_assessment_required");
    assert_eq!(
        p.f.repo
            .connection
            .query_row(
                "SELECT count(*) FROM audit_log WHERE action='agent_duplicate_decision'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
}

#[test]
fn scoped_lookup_ignores_unrelated_rows_and_returns_accurate_truncation() {
    let f = crate::workflow_tests::fixture();
    // A temporary SQLite table shadows the real one with the same key; these
    // synthetic edges do not need a library of 27 decoded fixture images.
    f.repo.connection.execute_batch(
        "CREATE TEMP TABLE duplicate_candidates(first_id INTEGER, second_id INTEGER, metadata TEXT, PRIMARY KEY(first_id,second_id));
         INSERT INTO duplicate_candidates VALUES(1,500,'not in scope');"
    ).unwrap();
    for i in 2..=27 {
        let row = DuplicateCandidate {
            first: 1,
            second: i,
            phash_distance: None,
            cosine: None,
            category: None,
            model_version: None,
            state: if i == 2 {
                "rejected".into()
            } else {
                "pending".into()
            },
        };
        f.repo
            .connection
            .execute(
                "INSERT INTO duplicate_candidates VALUES(1,?1,?2)",
                params![i, serde_json::to_string(&row).unwrap()],
            )
            .unwrap();
    }
    let (count, items) = scoped_candidates(&f.repo, &(1..=27).collect()).unwrap();
    assert_eq!(count, 25);
    assert_eq!(items.len(), 24);
    assert_eq!(items[0].second, 3);
    assert_eq!(items[23].second, 26);
    let mut stmt = f
        .repo
        .connection
        .prepare(&format!("EXPLAIN QUERY PLAN {SCOPED}"))
        .unwrap();
    let rows = stmt
        .query_map(["[1,2]"], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(
        rows.iter()
            .any(|row| row.contains("SEARCH c") && row.contains("first_id=? AND second_id=?")),
        "{rows:?}"
    );
}

#[test]
fn current_reviewed_artifacts_protect_the_would_be_loser() {
    let mut p = PairFixture::new(|_| {});
    p.inspect();
    p.f.repo
        .write_artifact(
            &p.second,
            "caption",
            "Preserve this manual caption.",
            "manual",
            "complete",
        )
        .unwrap();
    p.f.repo.review_artifact(p.second.id, "caption").unwrap();
    let result = p.service.execute("pair", p.input());
    assert_eq!(result.metadata["code"], "invalid_transition");
    p.unchanged();
}

#[test]
fn keeper_final_assessment_is_never_replaced_by_pair_provenance() {
    let mut p = PairFixture::new(|_| {});
    p.inspect();
    state::save_review(
        &p.f.repo,
        p.first.id,
        &p.first.sha256,
        "keep",
        &json!({"stage":"final","reason":"checked separately"}),
        None,
    )
    .unwrap();
    let before = p.f.repo.agent_review_value(p.first.id).unwrap();
    let result = ok(&p.service, "pair", p.input());
    assert_eq!(result["queued_for_deletion"], true);
    assert_eq!(p.f.repo.agent_review_value(p.first.id).unwrap(), before);
}

#[test]
#[ignore = "explicit synthetic scale benchmark; creates one million temporary candidate edges"]
fn compare_million_candidate_lookup() {
    let f = crate::workflow_tests::fixture();
    f.repo.connection.execute_batch(
        "CREATE TEMP TABLE duplicate_candidates(first_id INTEGER, second_id INTEGER, metadata TEXT,
         PRIMARY KEY(first_id,second_id));
         WITH RECURSIVE ids(n) AS (SELECT 2 UNION ALL SELECT n+1 FROM ids WHERE n<=1000000)
         INSERT INTO duplicate_candidates SELECT 1,n,
         json_object('first',1,'second',n,'phash_distance',0,'cosine',NULL,'model_version',NULL,'state','pending')
         FROM ids;"
    ).unwrap();
    let ids: BTreeSet<i64> = std::iter::once(1).chain(999939..=1000001).collect();
    let before = std::time::Instant::now();
    let all = f.repo.list_candidates().unwrap();
    assert_eq!(all.len(), 1_000_000);
    let baseline: Vec<_> = all
        .into_iter()
        .filter(|p| p.state == "pending" && ids.contains(&p.first) && ids.contains(&p.second))
        .collect();
    let full = before.elapsed();
    let after = std::time::Instant::now();
    let (count, page) = scoped_candidates(&f.repo, &ids).unwrap();
    let scoped = after.elapsed();
    assert_eq!(count, 63);
    assert_eq!(count, baseline.len());
    assert_eq!(page, baseline[..24]);
    eprintln!("synthetic SQLite candidate edges=1000000 scope=64 hits={count} returned={} full-table={full:?} scoped={scoped:?}",page.len());
}

#[test]
fn manual_sidecar_and_live_lease_fence_duplicate_decisions() {
    let mut p = PairFixture::new(|_| {});
    p.inspect();
    let txt = p.second.path.with_extension("txt");
    let original = std::fs::read(&txt).unwrap();
    std::fs::write(&txt, "Handwritten caption").unwrap();
    assert!(p.service.execute("pair", p.input()).is_error);
    assert_eq!(
        std::fs::read_to_string(&txt).unwrap(),
        "Handwritten caption"
    );
    p.unchanged();
    std::fs::write(&txt, original).unwrap();
    let (_service, work, _) = crate::agent::tests::start_work(&p.f, p.second.id, "annotate");
    assert!(work["work_id"].is_number());
    assert_eq!(
        p.service.execute("pair", p.input()).metadata["code"],
        "media_leased"
    );
    p.unchanged();
}
