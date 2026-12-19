use super::*;
use crate::agent::tests::{fixture, ok, service};
use crate::datasets::intake::sidecar::BYTE_LIMIT;
use std::fs;

#[test]
fn sidecar_budget_legacy_revision_preserves_opaque_bytes_and_absence() {
    let (f, _, mut media) = fixture();
    let repo = SqliteCatalog::in_memory().unwrap();
    // A clear synthetic directory + empty metadata give a known V6 digest shape.
    media.path = f.directory.path().join("isolated.png");
    media.artist_scope.clear();
    let revision = || annotation_revision(&repo, &media).unwrap();
    assert_eq!(revision(), digest(&json!([[], null, null, null])));
    let raw: Vec<u8> = [0xff, 0, b' ', b'Z']
        .into_iter()
        .cycle()
        .take(BYTE_LIMIT)
        .collect();
    fs::write(media.path.with_extension("txt"), &raw).unwrap();
    fs::write(media.path.with_extension("tags.txt"), b"").unwrap();
    let legacy = json!([
        [],
        format!("{:x}", Sha256::digest(&raw)),
        format!("{:x}", Sha256::digest(b"")),
        null
    ]);
    assert_eq!(revision(), digest(&legacy));
}

#[test]
fn sidecar_budget_fails_before_new_job_and_keeps_existing_idempotent_receipt() {
    let (f, _, media) = fixture();
    let service = service(&f, true);
    let mut request = json!({"mode":"annotate","media_ids":[media.id],"outputs":["caption"],"overwrite":false,"request_id":"existing"});
    let first = ok(&service, "job_submit", request.clone())["job_id"].clone();
    let txt = media.path.with_extension("txt");
    let large = vec![b'h'; BYTE_LIMIT + 1];
    fs::write(&txt, &large).unwrap();
    assert_eq!(ok(&service, "job_submit", request.clone())["job_id"], first);
    request["request_id"] = json!("must-not-submit");
    for tool in ["job_plan", "job_submit"] {
        let rejected = service.execute(tool, request.clone());
        assert!(rejected.is_error);
        assert_eq!(
            rejected.metadata["code"], "sidecar_too_large",
            "{:?}",
            rejected.metadata
        );
    }
    let total: i64 = f
        .repo
        .connection
        .query_row("SELECT count(*) FROM agent_jobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(fs::read(&txt).unwrap(), large);
}
