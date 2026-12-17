use super::*;
use crate::{
    agent::tests::{fixture, ok, service},
    workflow_tests::Fixture,
};
use std::sync::atomic::AtomicBool;

fn complete(f: &mut Fixture, id: i64) {
    let mut job = f
        .repo
        .list_jobs()
        .unwrap()
        .into_iter()
        .find(|j| j.id == id)
        .unwrap();
    bdm_application::ingest::run(
        &f.provider,
        &mut f.repo,
        &mut job,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    assert_eq!(job.state, "completed");
    f.repo
        .connection
        .execute(
            "UPDATE agent_downloads SET state='completed',expires=0 WHERE id=?1",
            [id],
        )
        .unwrap();
}
fn setup() -> (Fixture, AgentService, i64, Value) {
    let (mut f, _, _) = fixture();
    let s = service(&f, true);
    let first = ok(
        &s,
        "download_submit",
        json!({"collection_id":f.collection,"source":"safebooru","request_id":"first"}),
    )["download_id"]
        .as_i64()
        .unwrap();
    complete(&mut f, first);
    let input = json!({"action":"create","download_id":first,"collection_id":f.collection,"source":"safebooru","request_id":"subscribe","interval_seconds":1800});
    (f, s, first, input)
}
fn control(s: &AgentService, command: &str) -> Value {
    ok(
        s,
        "download_subscription",
        json!({"action":"control","command":command,"subscription_id":1}),
    )
}

#[test]
fn opted_in_subscription_uses_due_time_and_existing_worker_no_catch_up() {
    let (mut f, s, first, input) = setup();
    assert!(
        service(&f, false)
            .execute("download_subscription", input.clone())
            .is_error
    );
    for change in [json!(1), json!(2_592_001)] {
        let mut invalid = input.clone();
        invalid["interval_seconds"] = change;
        assert!(s.execute("download_subscription", invalid).is_error);
    }
    let item = ok(&s, "download_subscription", input.clone());
    assert_eq!(item, ok(&s, "download_subscription", input));
    assert_eq!(item["bound_here"], true);
    assert_eq!(item["head_download_id"], first);
    let due = item["next_due_unix"].as_i64().unwrap();
    let binding = Binding::open(&s).unwrap();
    assert!(claim(&s, &mut f.repo, &binding, due - 1).unwrap().is_none());
    assert_eq!(ok(&s, "jobs_tick", json!({}))["processed"], 0);
    assert!(s.execute("download_refresh", json!({"request_id":"manual","download_id":first,"collection_id":f.collection,"source":"safebooru"})).is_error);
    let late = due + 10 * 86_400;
    let job = claim(&s, &mut f.repo, &binding, late).unwrap().unwrap();
    assert_eq!(job.state, "running");
    assert_eq!(job.progress.refresh.unwrap().after_post_id, 100);
    assert_eq!(ok(&s, "jobs_tick", json!({}))["processed"], 0);
    complete(&mut f, job.id);
    let restarted = service(&f, true);
    let binding = Binding::open(&restarted).unwrap();
    assert!(claim(&restarted, &mut f.repo, &binding, late + 1799)
        .unwrap()
        .is_none());
    assert_eq!(f.repo.list_jobs().unwrap().len(), 2);
    let next = claim(&restarted, &mut f.repo, &binding, late + 1800)
        .unwrap()
        .unwrap();
    assert_eq!(next.progress.refresh.unwrap().after_post_id, 100);
    assert_eq!(control(&s, "pause")["state"], "paused");
    complete(&mut f, next.id);
    assert!(claim(&s, &mut f.repo, &binding, late + 4000)
        .unwrap()
        .is_none());
    assert_eq!(control(&s, "resume")["state"], "active");
    assert_eq!(control(&s, "cancel")["state"], "cancelled");
    assert!(claim(&s, &mut f.repo, &binding, late + 5000)
        .unwrap()
        .is_none());
    assert!(
        s.execute(
            "download_subscription",
            json!({"action":"control","command":"resume","subscription_id":1})
        )
        .is_error
    );
    assert!(!s.execute("download_refresh",json!({"request_id":"manual","download_id":next.id,"collection_id":f.collection,"source":"safebooru"})).is_error);
}

#[test]
fn failed_or_interrupted_refresh_waits_for_user_without_requeueing() {
    let (mut f, s, first, input) = setup();
    let item = ok(&s, "download_subscription", input);
    let due = item["next_due_unix"].as_i64().unwrap();
    let binding = Binding::open(&s).unwrap();
    let job = claim(&s, &mut f.repo, &binding, due).unwrap().unwrap();
    // Simulate process loss after the atomic claim. The ordinary worker
    // detects the expired lease and does not retry it.
    f.repo
        .connection
        .execute("UPDATE agent_downloads SET expires=0 WHERE id=?1", [job.id])
        .unwrap();
    assert_eq!(ok(&s, "jobs_tick", json!({}))["processed"], 0);
    assert_eq!(
        read_one(&f.repo.connection, 1, &binding).unwrap()["head_state"],
        "paused"
    );
    assert!(claim(&s, &mut f.repo, &binding, due + 1799)
        .unwrap()
        .is_none());
    assert!(claim(&s, &mut f.repo, &binding, due + 1800)
        .unwrap()
        .is_none());
    assert_eq!(
        read_one(&f.repo.connection, 1, &binding).unwrap()["state"],
        "blocked"
    );
    assert!(
        s.execute(
            "download_subscription",
            json!({"action":"control","command":"resume","subscription_id":1})
        )
        .is_error
    );
    assert_eq!(f.repo.list_jobs().unwrap().len(), 2);
    complete(&mut f, job.id);
    let s = service(&f, true);
    assert_eq!(control(&s, "resume")["state"], "active");
    let status = ok(&s, "download_status", json!({"download_id":first}));
    assert_eq!(status["progress"]["next_refresh_id"], job.id);
}

#[test]
fn same_path_replacement_fences_authorized_subscriptions() {
    let (mut f, s, _first, input) = setup();
    let item = ok(&s, "download_subscription", input);
    let due = item["next_due_unix"].as_i64().unwrap();
    let binding = Binding::open(&s).unwrap();
    let staging = f.directory.path().join("copy.sqlite3");
    f.repo
        .connection
        .backup(rusqlite::DatabaseName::Main, &staging, None)
        .unwrap();
    drop(f.repo);
    std::fs::rename(&s.catalog, f.directory.path().join("previous.sqlite3")).unwrap();
    std::fs::rename(staging, &s.catalog).unwrap();
    f.repo = s.connection(false).unwrap();
    assert!(claim(&s, &mut f.repo, &binding, due).is_err());
    let replacement = Binding::open(&s).unwrap();
    assert!(claim(&s, &mut f.repo, &replacement, due).unwrap().is_none());
    let listed = ok(
        &service(&f, false),
        "download_subscription",
        json!({"action":"list"}),
    );
    assert_eq!(listed["subscriptions"][0]["bound_here"], false);
    assert_eq!(f.repo.list_jobs().unwrap().len(), 1);
    assert!(
        s.execute(
            "download_subscription",
            json!({"action":"control","subscription_id":1,"command":"resume"})
        )
        .is_error
    );
}

#[test]
fn scheduled_claim_and_successor_link_roll_back_together() {
    let (mut f, s, first, input) = setup();
    let item = ok(&s, "download_subscription", input);
    let due = item["next_due_unix"].as_i64().unwrap();
    let binding = Binding::open(&s).unwrap();
    f.repo.connection.execute_batch("CREATE TEMP TRIGGER injected_failure BEFORE UPDATE ON agent_refresh_subscriptions BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    assert!(claim(&s, &mut f.repo, &binding, due).is_err());
    assert_eq!(f.repo.list_jobs().unwrap().len(), 1);
    assert_eq!(
        read_one(&f.repo.connection, 1, &binding).unwrap()["head_download_id"],
        first
    );
    let status = ok(&s, "download_status", json!({"download_id":first}));
    assert!(status["progress"]["next_refresh_id"].is_null());
    f.repo
        .connection
        .execute_batch("DROP TRIGGER injected_failure")
        .unwrap();
    assert!(claim(&s, &mut f.repo, &binding, due).unwrap().is_some());
}

#[test]
fn dashboard_and_edits_share_scope_and_force_due_never_runs_a_provider() {
    let (mut f, s, first, input) = setup();
    let readonly = service(&f, false);
    let page = || {
        ok(
            &readonly,
            "download_subscription",
            json!({"action":"dashboard"}),
        )
    };
    let initial = page();
    let job = &initial["downloads"][0];
    assert_eq!(job["eligible"], true);
    assert_eq!(job["download_id"], first);
    assert_eq!(job["source"], "safebooru");
    assert!(job["progress"]["examined"].as_u64().unwrap() > 0);
    assert!(!initial.to_string().contains("failed_posts"));
    assert!(!initial
        .to_string()
        .contains(&f.directory.path().display().to_string()));
    let created = ok(&s, "download_subscription", input);
    let board = page();
    assert_eq!(board["subscriptions"][0], created);
    assert_eq!(board["downloads"][0]["eligible"], false);
    assert_eq!(board["downloads"][0]["subscribed"], true);
    let edit = json!({"action":"reschedule","subscription_id":1,"expected_version":created["version"],"interval_seconds":3600});
    assert!(
        readonly
            .execute("download_subscription", edit.clone())
            .is_error
    );
    let edited = ok(&s, "download_subscription", edit.clone());
    assert_eq!(edited["interval_seconds"], 3600);
    assert!(s.execute("download_subscription", edit).is_error);
    let issue = |item: &Value| json!({"subscription_id":1,"expected_version":item["version"]});
    let attempt = json!({"action":"expedite","items":[issue(&edited),issue(&edited)]});
    assert!(s.execute("download_subscription", attempt).is_error);
    assert_eq!(page()["subscriptions"][0], edited); // entire selection rolled back
    let expedite = json!({"action":"expedite","items":[issue(&edited)]});
    assert!(
        readonly
            .execute("download_subscription", expedite.clone())
            .is_error
    );
    let applied = ok(&s, "download_subscription", expedite.clone());
    assert_eq!(applied["started"], false);
    assert_eq!(applied["due"], json!([1]));
    assert_eq!(ok(&s, "jobs_tick", json!({}))["processed"], 0);
    assert_eq!(f.repo.list_jobs().unwrap().len(), 1);
    let binding = Binding::open(&s).unwrap();
    let at = super::super::now();
    let next = claim(&s, &mut f.repo, &binding, at).unwrap().unwrap();
    assert_eq!(next.progress.refresh.unwrap().after_post_id, 100);
    assert!(s.execute("download_subscription", expedite).is_error);
    complete(&mut f, next.id);
    let final_row = &page()["subscriptions"][0];
    assert_eq!(final_row["head_download_id"], next.id);
    assert_eq!(final_row["next_due_unix"], at + 3600);
    assert_eq!(final_row["head_state"], "completed");
    let paused = control(&s, "pause");
    assert!(
        s.execute(
            "download_subscription",
            json!({"action":"expedite","items":[issue(&paused)]})
        )
        .is_error
    );
    let paused_edit = ok(
        &s,
        "download_subscription",
        json!({"action":"reschedule","subscription_id":1,"expected_version":paused["version"],"interval_seconds":1800}),
    );
    assert_eq!(paused_edit["state"], "paused");
    assert!(s.execute("download_subscription",json!({"action":"control","subscription_id":1,"command":"resume","expected_version":paused["version"]})).is_error);
    assert!(claim(&s, &mut f.repo, &binding, at + 7200)
        .unwrap()
        .is_none());
}

#[test]
fn subscription_dashboard_downloads_are_keyset_paged_and_do_not_join_pipelines() {
    let (f, s, first, _) = setup();
    for counter in 1..=24 {
        ok(
            &s,
            "download_submit",
            json!({"collection_id":f.collection,"source":"safebooru","request_id":format!("full-{counter}")}),
        );
    }
    let page = ok(&s, "download_subscription", json!({"action":"dashboard"}));
    assert_eq!(page["downloads"].as_array().unwrap().len(), 24);
    assert_eq!(page["downloads"][0]["eligible"], false);
    let page = ok(
        &s,
        "download_subscription",
        json!({"action":"dashboard","before_download_id":page["next_before_download_id"]}),
    );
    assert_eq!(page["downloads"][0]["download_id"], first);
    assert!(page["next_before_download_id"].is_null());
}

#[test]
fn interrupted_refresh_does_not_consume_another_sources_due_poll() {
    let (mut f, s, _, input) = setup();
    let second = ok(
        &s,
        "download_submit",
        json!({"collection_id":f.collection,"source":"danbooru","request_id":"second"}),
    )["download_id"]
        .as_i64()
        .unwrap();
    complete(&mut f, second);
    let first = ok(&s, "download_subscription", input);
    let other = ok(
        &s,
        "download_subscription",
        json!({
            "action":"create","download_id":second,"source":"danbooru",
            "collection_id":f.collection,"request_id":"subscribe-other","interval_seconds":3600
        }),
    );
    let binding = Binding::open(&s).unwrap();
    let due = first["next_due_unix"].as_i64().unwrap();
    let interrupted = claim(&s, &mut f.repo, &binding, due).unwrap().unwrap();
    // Simulate worker loss before its transfer starts. Let the normal worker
    // expire the lease; no live provider request is needed in this fixture.
    f.repo
        .connection
        .execute(
            "UPDATE agent_downloads SET expires=0 WHERE id=?1",
            [interrupted.id],
        )
        .unwrap();
    assert_eq!(ok(&s, "jobs_tick", json!({}))["processed"], 0);

    let at = other["next_due_unix"].as_i64().unwrap();
    let next = claim(&s, &mut f.repo, &binding, at)
        .unwrap()
        .expect("a blocked Safebooru head must not defer a due Danbooru refresh");
    assert_eq!(next.progress.refresh.unwrap().parent_download_id, second);
    let blocked = read_one(&f.repo.connection, 1, &binding).unwrap();
    assert_eq!(blocked["state"], "blocked");
    assert_eq!(blocked["head_download_id"], interrupted.id);
    assert_eq!(blocked["head_state"], "paused");
    assert_eq!(
        read_one(&f.repo.connection, 2, &binding).unwrap()["head_download_id"],
        next.id
    );
    assert!(claim(&s, &mut f.repo, &binding, at).unwrap().is_none());
    assert_eq!(f.repo.list_jobs().unwrap().len(), 4);
}
