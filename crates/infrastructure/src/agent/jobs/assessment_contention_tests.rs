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
