use super::*;
use crate::agent::tests::ok;
use bdm_ports::IngestRepository;
use std::{fs, sync::atomic::AtomicBool};

fn disabled<T>(result: Result<T>) {
    assert!(matches!(
        result,
        Err(IngestError::Feedback {
            code: "cleanup_disabled",
            ..
        })
    ));
}

#[test]
fn default_build_blocks_native_approval_and_all_advance_lanes_even_for_a_valid_prior_grant() {
    assert!(!AgentService::rejected_cleanup_enabled());
    let mut f = crate::workflow_tests::fixture();
    let root = f.directory.path();
    let library = root.join("library");
    f.post.tag_string_artist.clear();
    f.post.tag_string = "character scenery special_term".into();
    f.repo
        .import(
            &f.post,
            &library,
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    let m = f.repo.list_media().unwrap().remove(0);
    let before = fs::read(&m.path).unwrap();
    let s =
        AgentService::open_for_local_cleanup(&root.join("catalog.sqlite3"), root, &library, true)
            .unwrap();
    ok(&s, "view", json!({"media_id":m.id}));
    ok(
        &s,
        "assess",
        json!({"media_id":m.id,"expected_sha256":m.sha256,"decision":"reject","stage":"final","style":"illustration","reason":"synthetic gate test","model":"offline","retained_elements":[]}),
    );
    let now = jobs::now();
    let expires = now + 600;
    let host = binding(&s).unwrap();
    let candidates = inventory(&s, &f.repo, &[m.id]).unwrap();
    // Build the private test fixture as if an explicit non-release test build
    // had just reviewed it. The ordinary approval API must refuse it too.
    let review = CleanupReview {
        session: Arc::downgrade(&s.settings),
        created: Instant::now(),
        binding: host.clone(),
        expires_at: expires,
        candidates: candidates.clone(),
        impact: Value::Null,
    };
    disabled(s.review_rejected_cleanup(vec![m.id], expires));
    disabled(s.approve_rejected_cleanup(review));
    assert!(s.latest_rejected_cleanup().unwrap().is_none());
    assert!(f
        .repo
        .connection
        .query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='agent_cleanup_grants')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .unwrap());

    let cap = fresh_capability().unwrap();
    let scope = jobs::digest(&json!(["cleanup-grant-v1", host, expires, candidates]));
    f.repo.connection.execute_batch(SCHEMA).unwrap();
    f.repo.connection.execute(
        "INSERT INTO agent_cleanup_grants(binding,capability_sha,scope_sha,issued_at,expires_at,state) VALUES(?1,?2,?3,?4,?5,'active')",
        params![host,capability_digest(&cap).unwrap(),scope,now,expires],
    ).unwrap();
    let id = f.repo.connection.last_insert_rowid();
    f.repo.connection.execute(
        "INSERT INTO agent_cleanup_members(grant_id,media_id,frozen,phase) VALUES(?1,?2,?3,'pending')",
        params![id,m.id,serde_json::to_string(&candidates[0]).unwrap()],
    ).unwrap();
    assert_eq!(
        attested_scope(&f.repo.connection, &host, id, expires)
            .unwrap()
            .len(),
        1
    );
    let status = ok(
        &s,
        "approved_cleanup",
        json!({"action":"status","capability":cap}),
    );
    assert_eq!(status["state"], "active");
    assert_eq!(status["items"][0]["phase"], "pending");
    disabled(s.advance_rejected_cleanup(id));
    let wire = s.execute(
        "approved_cleanup",
        json!({"action":"advance","capability":cap}),
    );
    assert!(wire.is_error);
    assert_eq!(wire.metadata["code"], "cleanup_disabled");
    {
        let lock = f.repo.media_lock.clone();
        let _guard = lock.lock().unwrap();
        disabled(f.repo.delete_media_locked_measured_checked(
            &BTreeSet::from([m.id]),
            None,
            "synthetic gate test",
            |_, _, _| panic!("disabled checked deletion called its authorization verifier"),
        ));
    }
    assert_eq!(s.rejected_cleanup_status(id).unwrap(), status);
    assert_eq!(f.repo.held_deletion_ids().unwrap(), Vec::<i64>::new());
    assert_eq!(fs::read(&m.path).unwrap(), before);
    assert!(f.repo.media_by_id(m.id).unwrap().is_some());
    assert_eq!(s.revoke_rejected_cleanup(id).unwrap()["state"], "revoked");
}
