use super::*;
use crate::agent::tests::{fixture, leased_input, ok, start_work};
use rusqlite::{
    hooks::{AuthAction, AuthContext, Authorization, TransactionOperation},
    Connection,
};
use std::cell::Cell;

thread_local! {
    static COMPETING_WRITER: Cell<Option<Connection>> = const { Cell::new(None) };
}

#[test]
fn work_assess_waits_for_another_writer_without_replaying_the_assessment() {
    let (f, _, media) = fixture();
    let (service, item, _) = start_work(&f, media.id, "curate");
    ok(
        &service,
        "work_view",
        leased_input(&item, "view", json!({})),
    );
    let request = leased_input(
        &item,
        "contended-assessment",
        json!({"decision":"keep","aesthetic":8.0,"retained_elements":[],
               "style":"illustration","reason":"Inspected entire image","model":"synthetic-fixture"}),
    );
    let mut worker = service.connection(false).unwrap();
    let writer = Connection::open(f.directory.path().join("catalog.sqlite3")).unwrap();
    let journal: String = writer
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(journal, "delete");
    COMPETING_WRITER.set(Some(writer));

    // The first BEGIN stores the durable intent. Right before the second
    // BEGIN (the assessment itself), reserve the writer slot in a separate
    // connection. The reserved lock lets the old deferred transaction read,
    // but makes its first write fail without honoring SQLite's busy handler.
    let mut begins = 0;
    worker
        .connection
        .authorizer(Some(move |context: AuthContext<'_>| {
            if matches!(
                context.action,
                AuthAction::Transaction {
                    operation: TransactionOperation::Begin
                }
            ) {
                begins += 1;
                if begins == 2 {
                    let writer = COMPETING_WRITER.take().unwrap();
                    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
                    COMPETING_WRITER.set(Some(writer));
                }
            }
            Authorization::Allow
        }));
    worker
        .connection
        .busy_handler(Some(|_| {
            let Some(writer) = COMPETING_WRITER.take() else {
                return false;
            };
            // Release only on the actual busy callback, no sleep or timing window.
            writer.execute_batch("ROLLBACK").is_ok()
        }))
        .unwrap();

    let reply = dispatch(&service, &mut worker, "work_assess", request.clone());
    assert!(
        COMPETING_WRITER.take().is_none(),
        "expected the busy handler to run"
    );
    let reply = reply.unwrap();
    assert!(!reply.is_error, "{}", reply.metadata);
    assert_eq!(reply.metadata["next_stage"], "annotation");
    assert_eq!(reply.metadata["decision"], "keep");
    assert_eq!(
        f.repo.agent_review_value(media.id).unwrap().unwrap()["decision"],
        "keep"
    );
    assert_eq!(ok(&service, "work_assess", request), reply.metadata);
    let audits: i64 = f
        .repo
        .connection
        .query_row(
            "SELECT count(*) FROM audit_log WHERE action='agent_assessment'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(audits, 1);
}

#[test]
fn annotation_receipt_cannot_advance_without_job_progress() {
    let (f, _, media) = fixture();
    let (service, item, job) = start_work(&f, media.id, "annotate");
    ok(
        &service,
        "work_view",
        leased_input(&item, "view", json!({})),
    );
    let work_id = item["work_id"].as_i64().unwrap();
    let request = leased_input(
        &item,
        "progress-fault",
        json!({"caption":"A blue square with flat color.",
               "reason":"Observed current pixels","model":"synthetic-fixture"}),
    );
    let db = &f.repo.connection;
    // Fail only progress publication; authorization and the real sidecar write
    // still run. No timer or assumed order between independent threads.
    db.execute_batch(
        "CREATE TRIGGER fail_leased_progress BEFORE INSERT ON audit_log
         WHEN NEW.action='agent_job_event'
         BEGIN SELECT RAISE(ABORT,'simulated progress publication failure'); END;",
    )
    .unwrap();
    assert!(service.execute("work_annotate", request.clone()).is_error);
    let sidecar = std::fs::read_to_string(media.path.with_extension("txt")).unwrap();
    let saved_caption: String = db
        .query_row(
            "SELECT content FROM text_artifacts WHERE media_id=?1 AND kind='caption' AND is_current",
            [media.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(sidecar, saved_caption);
    assert!(saved_caption.ends_with("A blue square with flat color."));
    let state: (String, bool, String) = db
        .query_row(
            "SELECT w.stage, w.busy, r.state FROM agent_work w
             JOIN agent_receipts r ON r.work_id=w.id WHERE w.id=?1",
            [work_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(state, ("annotation".to_owned(), true, "intent".to_owned()));
    assert_eq!(
        service.execute("work_annotate", request.clone()).metadata["code"],
        "recovery_required"
    );
    db.execute_batch("DROP TRIGGER fail_leased_progress")
        .unwrap();
    // Inject expiry only. Recover via the real claim path, without redoing the
    // sidecar mutation that had already escaped the rolled-back transaction.
    db.execute("UPDATE agent_work SET expires=1 WHERE id=?1", [work_id])
        .unwrap();
    assert_eq!(
        ok(&service, "work_claim", json!({"owner":"new","job_id":job}))["items"],
        json!([])
    );
    let status = ok(&service, "job_status", json!({"job_id":job}));
    assert_eq!(status["state"], "failed");
    assert_eq!(status["counts"]["recovery_required"], 1);
    assert!(status["items"][0]["result"]["checkpoint"].is_null());
    assert_eq!(
        service.execute("work_annotate", request).metadata["code"],
        "recovery_required"
    );
    let writes: i64 = db
        .query_row(
            "SELECT count(*) FROM audit_log WHERE action='agent_annotation'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(writes, 1);
}
