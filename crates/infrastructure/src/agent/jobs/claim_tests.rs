//! Regression tests through the shared GUI/CLI/MCP service. No external model.
use crate::agent::tests::{fixture, ok, service, start_work};
use bdm_ports::IngestRepository;
use serde_json::json;
use std::sync::atomic::AtomicBool;

#[test]
fn revoked_collection_lease_does_not_consume_the_only_slot() {
    for replay in [false, true] {
        let mut f = crate::workflow_tests::fixture();
        f.post.tag_string = "artist other_artist character scenery".into();
        f.post.tag_string_artist = "artist other_artist".into();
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
        let s = service(&f, true);
        let artist_id = |name| {
            ok(&s, "job_plan", json!({"collection":name}))["collection_id"]
                .as_i64()
                .unwrap()
        };
        let artist = artist_id("artist");
        let other = artist_id("other_artist");
        let path = f.directory.path().join("second.png");
        image::RgbImage::from_pixel(800, 800, image::Rgb([9, 4, 3]))
            .save(&path)
            .unwrap();
        let second = ok(
            &s,
            "import_local",
            json!({"paths":[path],"collection_id":other,
            "reason":"second candidate","model":"test"}),
        )["items"][0]["id"]
            .clone();
        let job = ok(
            &s,
            "job_submit",
            json!({"request_id":"job","collection_id":other,
            "mode":"annotate","outputs":["caption"],"vision_agent":{"max_in_flight":1}}),
        )["job_id"]
            .clone();
        for _ in 0..2 {
            ok(&s, "jobs_tick", json!({}));
        }
        let request = json!({"owner":"first","job_id":job,"request_id":"receipt"});
        let first = ok(&s, "work_claim", request.clone())["items"][0].clone();
        assert!(first["media_id"].is_number());
        assert_ne!(first["media_id"], second);
        let next = json!({"owner":"next","job_id":job});
        assert_eq!(ok(&s, "work_claim", next.clone())["items"], json!([]));
        // Selecting an explicit artist on a duplicate drops unrelated automatic
        // memberships; both source media still exist. No test SQL edits here.
        assert!(f.repo.has_source(&f.post, artist).unwrap());
        assert_eq!(
            ok(&s, "job_plan", json!({"collection_id":other}))["scope_count"],
            1
        );
        let resumed = service(&f, true);
        if replay {
            assert_eq!(
                resumed.execute("work_claim", request).metadata["code"],
                "collection_scope_changed"
            );
        }
        let claim = ok(&resumed, "work_claim", next);
        assert_eq!(
            claim["items"][0]["media_id"], second,
            "replay={replay}: {claim}"
        );
        assert_eq!(
            s.execute("work_heartbeat", first).metadata["code"],
            "lease_lost"
        );
        let status = ok(&s, "job_status", json!({"job_id":job}));
        assert_eq!(status["counts"]["failed"], 1);
        assert_eq!(status["items"][0]["error"], "collection_scope_changed");
        assert_eq!(status["items"][0]["owner"], json!(null));
    }
}

#[test]
fn idle_claims_do_not_republish_historical_recovery_events() {
    let (f, _, m) = fixture();
    let (s, item, job) = start_work(&f, m.id, "annotate");
    // Only fault injection: simulate a killed writer with a passed deadline.
    f.repo
        .connection
        .execute(
            "UPDATE agent_work SET busy=1,expires=1 WHERE id=?1",
            [item["work_id"].as_i64().unwrap()],
        )
        .unwrap();
    let request = json!({"owner":"waiting"});
    assert_eq!(ok(&s, "work_claim", request.clone())["items"], json!([]));
    let status = ok(&s, "job_status", json!({"job_id":job}));
    assert_eq!(status["state"], "failed");
    assert_eq!(status["counts"]["recovery_required"], 1);
    let events = || {
        f.repo.connection.query_row(
        "SELECT count(*) FROM audit_log WHERE action='agent_job_event' AND json_extract(metadata,'$.job_id')=?1",
        [job],|r|r.get::<_,i64>(0)).unwrap()
    };
    let before = events();
    for _ in 0..10 {
        assert_eq!(ok(&s, "work_claim", request.clone())["items"], json!([]));
    }
    assert_eq!(events(), before);
    assert_eq!(
        s.execute("job_control", json!({"job_id":job,"action":"retry"}))
            .metadata["code"],
        "recovery_required"
    );
}

#[test]
fn another_job_waits_for_a_busy_writer_but_not_its_revoked_idle_lease() {
    let (f, _, m) = fixture();
    let s = service(&f, true);
    let submit = |input| {
        let id = ok(&s, "job_submit", input)["job_id"].clone();
        ok(&s, "jobs_tick", json!({}));
        id
    };
    let collection = submit(
        json!({"request_id":"collection","collection_id":f.collection,
        "mode":"annotate","outputs":["caption"]}),
    );
    let initial = json!({"owner":"old","request_id":"old-claim","job_id":collection});
    let item = ok(&s, "work_claim", initial.clone())["items"][0].clone();
    let other = submit(json!({"request_id":"direct","media_ids":[m.id],
        "mode":"annotate","outputs":["caption"]}));
    let claim = json!({"owner":"new","job_id":other});
    assert_eq!(ok(&s, "work_claim", claim.clone())["items"], json!([]));

    // Inject a concurrent membership edit while the first owner has an active write.
    let db = &f.repo.connection;
    let work = item["work_id"].as_i64().unwrap();
    db.execute("UPDATE agent_work SET busy=1 WHERE id=?1", [work])
        .unwrap();
    db.execute(
        "DELETE FROM collection_media WHERE collection_id=?1 AND media_id=?2",
        [f.collection, m.id],
    )
    .unwrap();
    assert_eq!(
        s.execute("work_claim", initial).metadata["code"],
        "collection_scope_changed"
    );
    assert_eq!(ok(&s, "work_claim", claim.clone())["items"], json!([]));
    db.execute("UPDATE agent_work SET busy=0 WHERE id=?1", [work])
        .unwrap();
    let result = ok(&s, "work_claim", claim);
    assert_eq!(result["items"][0]["media_id"], m.id);
    assert!(result.get("scope_changed_jobs").is_none());
    assert_eq!(
        ok(&s, "job_status", json!({"job_id":collection}))["state"],
        "failed"
    );
    assert_eq!(
        s.execute("work_heartbeat", item).metadata["code"],
        "lease_lost"
    );
}

#[test]
fn recovery_and_progress_roll_back_together_and_tick_can_resume() {
    let (f, _, m) = fixture();
    let (s, _, job) = start_work(&f, m.id, "annotate");
    let db = &f.repo.connection;
    db.execute_batch(
        "UPDATE agent_work SET busy=1,expires=1;
        CREATE TRIGGER fail_event BEFORE INSERT ON audit_log WHEN NEW.action='agent_job_event'
        BEGIN SELECT RAISE(ABORT,'simulated event write failure'); END;",
    )
    .unwrap();
    let input = json!({"owner":"waiting","request_id":"interrupted"});
    assert!(s.execute("work_claim", input.clone()).is_error);
    let status = || ok(&s, "job_status", json!({"job_id":job}));
    assert_eq!(status()["items"][0]["owner"], "test");
    db.execute_batch("DROP TRIGGER fail_event").unwrap();
    ok(&s, "jobs_tick", json!({}));
    assert_eq!(status()["state"], "failed");
    assert_eq!(status()["counts"]["recovery_required"], 1);
    assert_eq!(ok(&s, "work_claim", input)["replayed"], false);

    // Simulate a legacy crash after persisting recovery but before finish().
    db.execute("UPDATE agent_jobs SET state='running' WHERE id=?1", [job])
        .unwrap();
    ok(&s, "work_claim", json!({"owner":"waiting"}));
    assert_eq!(status()["state"], "failed");
}
