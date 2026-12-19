use super::*;
use crate::{
    agent::{
        tests::{ok, service},
        AgentServer,
    },
    workflow_tests::Fixture,
};
use bdm_domain::ingest::StoredMedia;
use bdm_ports::IngestRepository;
use md5::Md5;
use rmcp::handler::server::wrapper::Parameters;
use sha2::Digest;
use std::{fs, io::Cursor, sync::atomic::AtomicBool};

fn exclusive_fixture() -> (Fixture, StoredMedia) {
    let mut f = crate::workflow_tests::fixture();
    // The ordinary fixture's artist tag creates a second real collection
    // during import. That shared reference must not be an eligible positive.
    f.post.tag_string_artist.clear();
    f.post.tag_string = "character scenery special_term".into();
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
    let m = f.repo.list_media().unwrap().remove(0);
    assert_eq!(m.collections.len(), 1);
    (f, m)
}

fn host(f: &Fixture, writes: bool) -> AgentService {
    AgentService::open_for_local_cleanup(
        &f.directory.path().join("catalog.sqlite3"),
        f.directory.path(),
        &f.directory.path().join("library"),
        writes,
    )
    .unwrap()
}
fn reject(s: &AgentService, m: &StoredMedia) {
    ok(s, "view", json!({"media_id":m.id}));
    ok(
        s,
        "assess",
        json!({"media_id":m.id,"expected_sha256":m.sha256,"decision":"reject",
        "stage":"final","style":"illustration","reason":"ordinary synthetic rejection",
        "model":"offline-test","retained_elements":[]}),
    );
}
fn second(f: &mut Fixture) -> StoredMedia {
    extra(f, 1, [87, 21, 233])
}
fn extra(f: &mut Fixture, offset: i64, rgb: [u8; 3]) -> StoredMedia {
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(800, 800, image::Rgb(rgb)))
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    f.provider.bytes = out.into_inner();
    let mut p = f.post.clone();
    p.id += offset;
    p.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
    p.file_size = f.provider.bytes.len() as u64;
    f.repo
        .import(
            &p,
            &f.directory.path().join("library"),
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    f.repo
        .list_media()
        .unwrap()
        .into_iter()
        .find(|m| m.post.id == p.id)
        .unwrap()
}
fn issue(s: &AgentService, ids: Vec<i64>) -> Value {
    let plan = s.review_rejected_cleanup(ids, jobs::now() + 600).unwrap();
    assert_eq!(plan.impact()["execute_on_approve"], false);
    s.approve_rejected_cleanup(plan).unwrap()
}
fn access(action: &str, cap: &str) -> Value {
    json!({"action":action,"capability":cap})
}
fn denied_code(s: &AgentService, op: &str, input: Value, code: &str) {
    let r = s.execute(op, input);
    assert!(r.is_error, "{op}: {:?}", r);
    assert_eq!(r.metadata["code"], code, "{op}: {:?}", r);
}

#[test]
fn frozen_cleanup_uses_one_native_grant_and_real_unlinks_across_restart() {
    let (mut f, first) = exclusive_fixture();
    let second = second(&mut f);
    let marker = f.directory.path().join("unassociated-user-file.txt");
    fs::write(&marker, b"not managed").unwrap();
    let editor = service(&f, true);
    reject(&editor, &first);
    reject(&editor, &second);
    let s = host(&f, true);
    let read = host(&f, false);
    assert!(read
        .review_rejected_cleanup(vec![first.id], jobs::now() + 60)
        .is_err());
    assert!(s
        .review_rejected_cleanup(vec![first.id; 65], jobs::now() + 60)
        .is_err());
    assert!(s
        .review_rejected_cleanup(vec![first.id], jobs::now())
        .is_err());
    assert!(s
        .review_rejected_cleanup(vec![first.id], jobs::now() + 7200)
        .is_err());
    denied_code(
        &s,
        "delete_rejected",
        json!({"media_ids":[first.id],"confirm":true,"reason":"old gate","model":"offline-test"}),
        "permission_denied",
    );
    denied_code(
        &s,
        "approved_cleanup",
        access("advance", &"ee".repeat(32)),
        "permission_denied",
    );
    assert!(first.path.exists() && second.path.exists());
    let preview = s
        .review_rejected_cleanup(vec![first.id, second.id], jobs::now() + 600)
        .unwrap();
    assert_eq!(preview.impact()["item_count"], 2);
    assert!(s.latest_rejected_cleanup().unwrap().is_none());
    let approval = s.approve_rejected_cleanup(preview).unwrap();
    let grant = approval["grant_id"].as_i64().unwrap();
    let cap = approval["capability"].as_str().unwrap().to_owned();
    assert_eq!(cap.len(), 64);
    assert_eq!(approval["completed"], 0);
    assert!(first.path.exists() && second.path.exists());
    let stored: String = f
        .repo
        .connection
        .query_row(
            "SELECT capability_sha FROM agent_cleanup_grants WHERE id=?1",
            [grant],
            |r| r.get(0),
        )
        .unwrap();
    assert_ne!(stored, cap);
    assert_eq!(stored, capability_digest(&cap).unwrap());
    assert!(ok(&read, "approved_cleanup", access("status", &cap))
        .get("capability")
        .is_none());
    denied_code(
        &read,
        "approved_cleanup",
        access("advance", &cap),
        "read_only",
    );
    denied_code(
        &s,
        "approved_cleanup",
        json!({"action":"advance","grant_id":grant}),
        "invalid_arguments",
    );
    denied_code(
        &s,
        "approved_cleanup",
        access("approve", &cap),
        "invalid_arguments",
    );
    denied_code(
        &s,
        "approved_cleanup",
        json!({"action":"advance","capability":cap,"media_ids":[99]}),
        "invalid_arguments",
    );
    let other = tempfile::tempdir().unwrap();
    let db = other.path().join("catalog.sqlite3");
    let lib = other.path().join("library");
    fs::create_dir(&lib).unwrap();
    SqliteCatalog::open(&db).unwrap();
    let other = AgentService::open_for_local_cleanup(&db, other.path(), &lib, true).unwrap();
    denied_code(
        &other,
        "approved_cleanup",
        access("advance", &cap),
        "permission_denied",
    );

    drop(s);
    let db = f.directory.path().join("catalog.sqlite3");
    let lib = f.directory.path().join("library");
    let mcp = AgentServer::open(&db, f.directory.path(), &lib, true).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let args = serde_json::from_value(access("advance", &cap)).unwrap();
    let raw =
        serde_json::to_value(runtime.block_on(mcp.bdm_approved_cleanup(Parameters(args)))).unwrap();
    assert_ne!(raw["isError"], true, "{raw}");
    let mid: Value = serde_json::from_str(raw["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(mid["completed"], 1);
    assert_eq!(mid["state"], "active");
    assert_eq!(mid["items"][0]["receipt"]["unlinked_file_entries"], 5);
    assert!(
        mid["items"][0]["receipt"]["unlinked_logical_bytes"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(!first.path.exists() && second.path.exists());
    assert_ne!(fs::read(&marker).unwrap(), b"");
    let restarted = host(&f, true);
    let done = ok(&restarted, "approved_cleanup", access("advance", &cap));
    assert_eq!(done["state"], "completed");
    assert_eq!(done["completed"], 2);
    assert!(!second.path.exists());
    assert_eq!(
        ok(&restarted, "approved_cleanup", access("advance", &cap)),
        done
    );
    assert_eq!(fs::read(&marker).unwrap(), b"not managed");
    assert_eq!(restarted.latest_rejected_cleanup().unwrap(), Some(done));
}

#[test]
fn revoked_and_expired_capabilities_cannot_start_a_job() {
    let (f, m) = exclusive_fixture();
    let s = service(&f, true);
    reject(&s, &m);
    let grant = issue(&s, vec![m.id]);
    let id = grant["grant_id"].as_i64().unwrap();
    let cap = grant["capability"].as_str().unwrap();
    let reopened = host(&f, true);
    assert_eq!(
        reopened.revoke_rejected_cleanup(id).unwrap()["state"],
        "revoked"
    );
    assert_eq!(
        ok(&s, "approved_cleanup", access("advance", cap))["state"],
        "revoked"
    );
    assert!(m.path.exists());
    let next = issue(&s, vec![m.id]);
    let next_id = next["grant_id"].as_i64().unwrap();
    let next_cap = next["capability"].as_str().unwrap();
    let current = s.rejected_cleanup_status(next_id).unwrap();
    assert!(assert_active(
        &f.repo.connection,
        &binding(&s).unwrap(),
        next_id,
        current["expires_at_utc"].as_i64().unwrap()
    )
    .is_err());
    // Preserve the scope digest while arranging an actual expired persisted
    // grant. There is no wait and no fake physical workflow error.
    let at = jobs::now() - 1;
    let raw: String = f
        .repo
        .connection
        .query_row(
            "SELECT frozen FROM agent_cleanup_members WHERE grant_id=?1",
            [next_id],
            |r| r.get(0),
        )
        .unwrap();
    let c: Candidate = serde_json::from_str(&raw).unwrap();
    let seal = jobs::digest(&json!(["cleanup-grant-v1", binding(&s).unwrap(), at, [c]]));
    f.repo
        .connection
        .execute(
            "UPDATE agent_cleanup_grants SET issued_at=?2,expires_at=?3,scope_sha=?4 WHERE id=?1",
            params![next_id, at - 50, at, seal],
        )
        .unwrap();
    assert_eq!(
        ok(&reopened, "approved_cleanup", access("advance", next_cap))["state"],
        "expired"
    );
    assert!(m.path.exists());
}

#[test]
fn protected_text_hard_links_and_a_pending_journal_refuse_cleanup() {
    let (shared, _, shared_item) = crate::agent::tests::fixture();
    assert!(shared_item.collections.len() > 1);
    let shared_host = service(&shared, true);
    reject(&shared_host, &shared_item);
    let shared_bytes = fs::read(&shared_item.path).unwrap();
    assert!(shared_host
        .review_rejected_cleanup(vec![shared_item.id], jobs::now() + 600)
        .is_err());
    assert_eq!(fs::read(&shared_item.path).unwrap(), shared_bytes);
    assert!(shared_host.latest_rejected_cleanup().unwrap().is_none());

    let (mut f, m) = exclusive_fixture();
    let s = service(&f, true);
    reject(&s, &m);
    let alias = f.directory.path().join("outside-original.png");
    fs::hard_link(&m.path, &alias).unwrap();
    assert!(s
        .review_rejected_cleanup(vec![m.id], jobs::now() + 600)
        .is_err());
    assert_eq!(fs::read(&m.path).unwrap(), fs::read(&alias).unwrap());
    fs::remove_file(&alias).unwrap(); // only the synthetic fixture alias
    let companion = m.path.with_extension("txt");
    fs::write(
        &companion,
        b"preserve this manually authored synthetic prompt",
    )
    .unwrap();
    assert!(s
        .review_rejected_cleanup(vec![m.id], jobs::now() + 600)
        .is_err());
    assert!(m.path.exists());
    fs::write(&companion, b"").unwrap();
    let other = second(&mut f);
    let grant = issue(&s, vec![m.id]);
    let cap = grant["capability"].as_str().unwrap();
    f.repo
        .connection
        .execute("INSERT INTO deletion_journal VALUES(?1, '{}')", [other.id])
        .unwrap();
    denied_code(
        &s,
        "approved_cleanup",
        access("advance", cap),
        "recovery_required",
    );
    assert_eq!(
        ok(&s, "approved_cleanup", access("status", cap))["items"][0]["phase"],
        "pending"
    );
    assert!(m.path.exists() && other.path.exists());
    let held: String = f
        .repo
        .connection
        .query_row(
            "SELECT metadata FROM deletion_journal WHERE media_id=?1",
            [other.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(held, "{}");
}

#[test]
fn interrupted_intent_or_changed_review_never_replay_or_imply_reclaimed_bytes() {
    let (f, m) = exclusive_fixture();
    let s = service(&f, true);
    reject(&s, &m);
    let grant = issue(&s, vec![m.id]);
    let id = grant["grant_id"].as_i64().unwrap();
    let cap = grant["capability"].as_str().unwrap();
    assert_eq!(
        f.repo
            .connection
            .execute(
                "UPDATE agent_cleanup_members SET phase='intent' WHERE grant_id=?1 AND media_id=?2",
                params![id, m.id]
            )
            .unwrap(),
        1
    );
    let reopened = host(&f, true);
    let held = ok(&reopened, "approved_cleanup", access("advance", cap));
    assert_eq!(held["state"], "held");
    assert_eq!(held["completed"], 0);
    assert_eq!(held["items"][0]["outcome"], "uncertain_prior_intent");
    assert!(held["items"][0]["receipt"].is_null() && m.path.exists());
    assert_eq!(
        ok(&reopened, "approved_cleanup", access("advance", cap)),
        held
    );
    let candidate = s
        .review_rejected_cleanup(vec![m.id], jobs::now() + 60)
        .unwrap();
    assert!(s.approve_rejected_cleanup(candidate).is_err()); // cannot mint around the held record

    let (mut f, m) = exclusive_fixture();
    let s = service(&f, true);
    reject(&s, &m);
    let grant = issue(&s, vec![m.id]);
    f.repo
        .clear_agent_rejections(&BTreeSet::from([m.id]))
        .unwrap();
    let cap = grant["capability"].as_str().unwrap();
    let blocked = ok(&s, "approved_cleanup", access("advance", cap));
    assert_eq!(blocked["state"], "held");
    assert_eq!(blocked["completed"], 0);
    assert!(blocked["items"][0]["receipt"].is_null() && m.path.exists());
    assert!(journal_empty(&f.repo.connection).unwrap());
}

/// A genuine post-COMMIT fault, not an injected response: rename a synthetic
/// managed directory using its writable parent, then the kernel rejects
/// unlink because the committed stage directory cannot be written.
#[cfg(unix)]
#[test]
fn post_commit_unlink_denial_is_held_across_restart_and_revoke_does_not_advance() {
    use std::os::unix::fs::PermissionsExt;
    let (mut f, first) = exclusive_fixture();
    let second = second(&mut f);
    let third = extra(&mut f, 2, [30, 63, 17]);
    let s = service(&f, true);
    for m in [&first, &second, &third] {
        reject(&s, m);
    }
    let a = issue(&s, vec![first.id, second.id, third.id]);
    let id = a["grant_id"].as_i64().unwrap();
    let cap = a["capability"].as_str().unwrap();
    assert_eq!(
        ok(&s, "approved_cleanup", access("advance", cap))["completed"],
        1
    );
    assert!(!first.path.exists() && third.path.exists());
    let old = second.path.parent().unwrap();
    let bytes = fs::read(&second.path).unwrap();
    let prior_mode = fs::metadata(old).unwrap().permissions();
    fs::set_permissions(old, fs::Permissions::from_mode(0o500)).unwrap();
    // Verify the test runs with ownership restrictions; euid=0 is not valid
    // evidence for this failure. The attempted probe is in this synthetic dir.
    let probe = old.join(".permission-probe");
    let probe_error = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&probe)
        .expect_err("a privileged runner cannot establish a physical unlink denial");
    assert_eq!(probe_error.kind(), std::io::ErrorKind::PermissionDenied);
    let failed = ok(&s, "approved_cleanup", access("advance", cap));
    let actual_stage = fs::read_dir(old.parent().unwrap())
        .unwrap()
        .map(|p| p.unwrap().path())
        .find(|p| {
            p.file_name()
                .and_then(|x| x.to_str())
                .is_some_and(|n| n.starts_with(".bdm-delete-"))
        })
        .expect("the isolated test must leave one staged directory");
    let staged = actual_stage.join(second.path.file_name().unwrap());
    // Restore permission only so TempDir can clean up the synthetic fixture.
    // Do not delete or move the actual residual before asserting restart.
    fs::set_permissions(&actual_stage, prior_mode).unwrap();
    assert!(f.repo.media_by_id(second.id).unwrap().is_none());
    assert!(!old.exists());
    assert_eq!(fs::read(&staged).unwrap(), bytes);
    assert!(journal_empty(&f.repo.connection).unwrap());
    assert_eq!(failed["state"], "held");
    assert_eq!(failed["completed"], 1);
    assert_eq!(failed["items"][1]["phase"], "held");
    assert!(failed["items"][1]["receipt"].is_null());
    assert_eq!(failed["items"][2]["phase"], "pending");
    let audit = || {
        let mut query = f
            .repo
            .connection
            .prepare(
                "SELECT action,metadata FROM audit_log
             WHERE action IN ('cleanup_catalog_commit','cleanup_outcome') ORDER BY id",
            )
            .unwrap();
        query
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .map(|r| {
                let (action, payload) = r.unwrap();
                (action, serde_json::from_str::<Value>(&payload).unwrap())
            })
            .collect::<Vec<_>>()
    };
    let events = audit();
    let first_receipt = failed["items"][0]["receipt"].clone();
    assert!(first_receipt["unlinked_file_entries"].as_u64().unwrap() > 0);
    assert_eq!(
        events,
        vec![
            (
                "cleanup_catalog_commit".into(),
                json!({"media_id":first.id,"image_sha256":first.sha256,
            "physical_cleanup":"pending_unlink"})
            ),
            (
                "cleanup_outcome".into(),
                json!({"grant_id":id,"media_id":first.id,"state":"completed",
            "code":"confirmed_unlink","physical_cleanup":"verified_unlink","receipt":first_receipt})
            ),
            (
                "cleanup_catalog_commit".into(),
                json!({"media_id":second.id,"image_sha256":second.sha256,
            "physical_cleanup":"pending_unlink"})
            ),
            (
                "cleanup_outcome".into(),
                json!({"grant_id":id,"media_id":second.id,"state":"held",
            "code":"journal_or_scope_reconciliation_only","physical_cleanup":"unconfirmed","receipt":null})
            ),
        ]
    );
    let legacy: i64 = f
        .repo
        .connection
        .query_row(
            "SELECT count(*) FROM audit_log WHERE action='delete'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        legacy, 0,
        "a scoped grant must never write the legacy removed= audit"
    );
    drop(s);
    let reopened = host(&f, true);
    assert_eq!(
        ok(&reopened, "approved_cleanup", access("advance", cap)),
        failed
    );
    let revoked = reopened.revoke_rejected_cleanup(id).unwrap();
    assert!(revoked["revoked_at_utc"].is_i64());
    assert_eq!(
        ok(&reopened, "approved_cleanup", access("advance", cap)),
        revoked
    );
    assert_eq!(revoked["items"][2]["phase"], "pending");
    assert!(third.path.exists() && staged.exists());
    // Reopen/hold/revoke must not add a claim of physical success or start the third.
    assert_eq!(audit(), events);
}

#[test]
fn a_local_import_with_new_provider_reference_cannot_reuse_its_old_review() {
    let (mut f, _) = exclusive_fixture();
    let s = service(&f, true);
    let external = f.directory.path().join("synthetic-local-source.png");
    image::RgbImage::from_pixel(800, 800, image::Rgb([111, 222, 55]))
        .save(&external)
        .unwrap();
    let raw = fs::read(&external).unwrap();
    let added = ok(
        &s,
        "import_local",
        json!({"paths":[&external],"collection_id":f.collection,
        "minimum_short_side":1,"reason":"fixture","model":"offline"}),
    );
    let id = added["items"][0]["id"].as_i64().unwrap();
    let m = f.repo.media_by_id(id).unwrap().unwrap();
    assert_eq!(m.post.id, 0);
    reject(&s, &m);
    // Corrupted legacy zero-ID variants are not the exact local sentinel.
    // Only alter this synthetic database; no fake reject/recovery outcome.
    let stored: String = f
        .repo
        .connection
        .query_row("SELECT metadata FROM media WHERE id=?1", [id], |r| r.get(0))
        .unwrap();
    let orig: StoredMedia = serde_json::from_str(&stored).unwrap();
    let mut another_provider = orig.clone();
    another_provider.post.provider = bdm_domain::sources::SourceProvider::Pixiv;
    let mut provenance_url = orig;
    provenance_url.post.file_url = Some("https://example.invalid/synthetic".into());
    for variant in [another_provider, provenance_url] {
        f.repo
            .connection
            .execute(
                "UPDATE media SET metadata=?2 WHERE id=?1",
                params![id, serde_json::to_string(&variant).unwrap()],
            )
            .unwrap();
        assert!(matches!(
            s.review_rejected_cleanup(vec![id], jobs::now() + 600),
            Err(IngestError::Feedback {
                code: "cleanup_protected",
                ..
            })
        ));
    }
    f.repo
        .connection
        .execute(
            "UPDATE media SET metadata=?2 WHERE id=?1",
            params![id, stored],
        )
        .unwrap();
    let review = s
        .review_rejected_cleanup(vec![id], jobs::now() + 600)
        .unwrap();

    let mut from_provider = f.post.clone();
    from_provider.id += 1234;
    from_provider.md5 = format!("{:x}", Md5::digest(&raw));
    from_provider.file_size = raw.len() as u64;
    f.provider.bytes = raw.clone();
    assert!(!f
        .repo
        .import(
            &from_provider,
            &f.directory.path().join("library"),
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider
        )
        .unwrap()); // same managed bytes
    assert_eq!(f.repo.media_by_id(id).unwrap().unwrap().post.id, 0);
    let links: i64 = f
        .repo
        .connection
        .query_row(
            "SELECT count(*) FROM media_sources WHERE media_id=?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(links, 1);
    assert!(s.approve_rejected_cleanup(review).is_err());
    assert!(s
        .review_rejected_cleanup(vec![id], jobs::now() + 600)
        .is_err());
    assert!(s.latest_rejected_cleanup().unwrap().is_none());
    assert_eq!(fs::read(&external).unwrap(), raw);
    assert!(m.path.exists());
}
