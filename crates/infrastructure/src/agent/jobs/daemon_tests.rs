use super::*;
use crate::agent::{
    monitor,
    tests::{fixture, ok, service},
};
use std::time::{Duration, Instant};

#[test]
fn daemon_resumes_the_durable_queue_without_a_live_submitter_or_duplicate_effects() {
    let (f, _, m) = fixture();
    let db = f.directory.path().join("catalog.sqlite3");
    let request = json!({"request_id":"daemon-recovery","mode":"bucket","media_ids":[m.id]});
    let submitter = service(&f, true);
    let job = ok(&submitter, "job_submit", request.clone())["job_id"]
        .as_i64()
        .unwrap();
    drop(submitter);

    // The service only runs a queue if the OS lock and DB registration are both held.
    let srv = service(&f, true);
    assert!(daemon_loop(
        &srv,
        &mut srv.connection(false).unwrap(),
        std::process::id(),
        None,
    )
    .is_err());
    let before = monitor::read(&db, Some(-job)).unwrap();
    assert_eq!(before.items[0].stage, "local");
    drop(before);
    for _ in 0..2 {
        let worker = service(&f, true);
        let thread = std::thread::spawn(move || serve_daemon(worker).map_err(|e| e.to_string()));
        let deadline = Instant::now() + Duration::from_secs(8);
        let complete = loop {
            if let Ok(snapshot) = monitor::read(&db, Some(-job)) {
                if snapshot.daemon
                    && snapshot
                        .items
                        .first()
                        .is_some_and(|i| i.stage == "completed")
                {
                    break true;
                }
            }
            if thread.is_finished() || Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        let stop = srv.execute("daemon_stop", json!({"expected_pid":std::process::id()}));
        assert_eq!(stop.metadata["stop_requested"], true, "{}", stop.metadata);
        thread.join().unwrap().unwrap();
        assert!(complete);
        let after = monitor::read(&db, Some(-job)).unwrap();
        assert!(!after.daemon);
        assert_eq!(after.batches[0].state, "completed");
        assert_eq!(after.items.len(), 1);
        assert_eq!(
            ok(&service(&f, true), "job_submit", request.clone())["job_id"],
            job
        );
    }
    let effects: i64 = f
        .repo
        .connection
        .query_row(
            "SELECT count(*) FROM audit_log WHERE action='agent_bucket_plan'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(effects, 1);
}
