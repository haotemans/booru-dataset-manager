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
