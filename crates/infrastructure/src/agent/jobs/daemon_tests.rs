use super::*;
use crate::agent::{
    monitor,
    tests::{fixture, ok, service},
};
use rusqlite::TransactionBehavior::{Exclusive, Immediate};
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

fn with_writer<T>(
    writer: &mut Connection,
    behavior: rusqlite::TransactionBehavior,
    f: impl FnOnce() -> T,
) -> T {
    let hold = writer.transaction_with_behavior(behavior).unwrap();
    let result = f();
    hold.rollback().unwrap();
    result
}

fn assert_busy(result: Result<Value, IngestError>) {
    assert!(
        matches!(&result, Err(IngestError::DatabaseBusy)),
        "{result:?}"
    );
}

#[test]
fn idle_daemon_avoids_writer_slots_but_local_claim_and_recovery_still_reserve_one() {
    for mode in ["delete", "wal"] {
        let (f, _, m) = fixture();
        let journal: String = f
            .repo
            .connection
            .query_row(&format!("PRAGMA journal_mode={mode}"), [], |row| row.get(0))
            .unwrap();
        assert_eq!(journal, mode);
        let s = service(&f, true);
        let mut worker = s.connection(false).unwrap();
        worker.connection.busy_timeout(Duration::ZERO).unwrap();
        let mut writer = Connection::open(&s.catalog).unwrap();
        with_writer(&mut writer, Immediate, || {
            assert_eq!(
                daemon_tick(&s, &mut worker).unwrap()["processed"],
                0,
                "{mode}"
            );
            assert!(worker.connection.is_autocommit());
            assert_busy(tick(&s, &mut worker)); // public jobs_tick still takes its original write path
        });
        if mode == "delete" {
            // Rollback-journal EXCLUSIVE blocks readers too. Do not disguise
            // that real contention as an empty queue or retry it here.
            with_writer(&mut writer, Exclusive, || {
                assert_busy(daemon_tick(&s, &mut worker))
            });
        }

        let job = ok(
            &s,
            "job_submit",
            json!({"request_id":"local-ready","mode":"bucket","media_ids":[m.id]}),
        )["job_id"]
            .as_i64()
            .unwrap();
        with_writer(&mut writer, Immediate, || {
            assert_busy(daemon_tick(&s, &mut worker))
        });
        let done = daemon_tick(&s, &mut worker).unwrap();
        assert_eq!(done["job_id"], job);
        assert_eq!(done["stage"], "completed");
        assert!(worker.connection.is_autocommit());

        let interrupted = ok(
            &s,
            "job_submit",
            json!({"request_id":"local-interrupted","mode":"bucket","media_ids":[m.id]}),
        )["job_id"]
            .as_i64()
            .unwrap();
        let expiry = now();
        f.repo
            .connection
            .execute(
                "UPDATE agent_work SET stage='local_running',busy=1,expires=?2 WHERE job_id=?1",
                params![interrupted, expiry],
            )
            .unwrap();
        assert!(!local_work_due(&worker.connection, 0, expiry - 1).unwrap());
        assert!(local_work_due(&worker.connection, 0, expiry).unwrap());
        with_writer(&mut writer, Immediate, || {
            assert_busy(daemon_tick(&s, &mut worker))
        });
        assert_eq!(daemon_tick(&s, &mut worker).unwrap()["processed"], 0);
        let state: (String, bool) = f
            .repo
            .connection
            .query_row(
                "SELECT stage,busy FROM agent_work WHERE job_id=?1",
                [interrupted],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, ("recovery_required".into(), false));
        with_writer(&mut writer, Immediate, || {
            assert_eq!(daemon_tick(&s, &mut worker).unwrap()["processed"], 0);
            assert!(worker.connection.is_autocommit());
        });
        let effects: i64 = f
            .repo
            .connection
            .query_row(
                "SELECT count(*) FROM audit_log WHERE action='agent_bucket_plan'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(effects, 1);
    }
}

#[test]
fn daemon_download_probe_respects_serial_claim_and_recovers_a_due_worker_without_a_queue() {
    let (f, _, _) = fixture();
    let s = service(&f, true);
    let mut worker = s.connection(false).unwrap();
    worker.connection.busy_timeout(Duration::ZERO).unwrap();
    let mut writer = Connection::open(&s.catalog).unwrap();
    let queue = |request| {
        ok(
            &s,
            "download_query_submit",
            json!({"request_id":request,"query":"synthetic_daemon_poll","source":"danbooru"}),
        )["download_id"]
            .as_i64()
            .unwrap()
    };
    let first = queue("download-holder");
    // A ready download takes the real SQLite claim path. As a second guard
    // for this synthetic probe, the queued record cannot dispatch a provider.
    let checkpoint_id = |id| {
        f.repo
            .connection
            .execute(
                "UPDATE ingest_jobs SET metadata=json_set(metadata,'$.id',?2) WHERE id=?1",
                params![first, id],
            )
            .unwrap()
    };
    checkpoint_id(-1);
    with_writer(&mut writer, Immediate, || {
        assert_busy(daemon_tick(&s, &mut worker))
    });
    checkpoint_id(first);
    let second = queue("download-behind-holder");
    assert_ne!(first, second);
    let set_state = |id, state: &str, expiry| {
        f.repo
            .connection
            .execute(
                "UPDATE agent_downloads SET state=?2,expires=?3 WHERE id=?1",
                params![id, state, expiry],
            )
            .unwrap();
        f.repo
            .connection
            .execute(
                "UPDATE ingest_jobs SET metadata=json_set(metadata,'$.state',?2) WHERE id=?1",
                params![id, state],
            )
            .unwrap();
    };
    let expiry = now() + 600;
    set_state(first, "running", expiry);
    assert!(!crate::agent::downloads::daemon_work_due(&worker.connection, expiry).unwrap());
    assert!(crate::agent::downloads::daemon_work_due(&worker.connection, expiry + 1).unwrap());
    with_writer(&mut writer, Immediate, || {
        assert_eq!(daemon_tick(&s, &mut worker).unwrap()["processed"], 0);
        assert_busy(crate::agent::downloads::tick(&s, &mut worker));
    });

    // A due worker is retained as paused even without any queue or new download.
    set_state(second, "paused", 0);
    set_state(first, "pausing", now() - 1);
    let read_state = || {
        f.repo.connection.query_row(
        "SELECT a.state,json_extract(i.metadata,'$.state'),json_extract(i.metadata,'$.progress')
         FROM agent_downloads a JOIN ingest_jobs i ON a.id=i.id WHERE a.id=?1", [first],
        |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)),
    ).unwrap()
    };
    let old = read_state();
    with_writer(&mut writer, Immediate, || {
        assert_busy(daemon_tick(&s, &mut worker))
    });
    assert_eq!(read_state(), old);
    assert_eq!(daemon_tick(&s, &mut worker).unwrap()["processed"], 0);
    assert_eq!(read_state(), ("paused".into(), "paused".into(), old.2));
    with_writer(&mut writer, Immediate, || {
        assert_eq!(daemon_tick(&s, &mut worker).unwrap()["processed"], 0);
        assert!(worker.connection.is_autocommit());
    });
}
