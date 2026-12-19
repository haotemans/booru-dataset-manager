use super::*;
use crate::{
    agent::AgentService,
    workflow_tests::{fixture, Fixture},
};
use bdm_ports::IngestRepository;
use std::{
    fs,
    path::PathBuf,
    sync::{atomic::AtomicBool, Arc, Barrier},
};

fn with_member() -> (Fixture, PathBuf, StoredMedia) {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    f.repo
        .import(
            &f.post,
            &root,
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    let item = f.repo.list_media().unwrap().remove(0);
    (f, root, item)
}
fn host(f: &Fixture, root: &Path, writes: bool) -> AgentService {
    AgentService::open(
        &f.directory.path().join("catalog.sqlite3"),
        f.directory.path(),
        root,
        writes,
    )
    .unwrap()
}
fn ok(service: &AgentService, input: Value) -> Value {
    let reply = service.execute("dataset", input);
    assert!(!reply.is_error, "{}", reply.metadata);
    assert!(reply.image.is_none());
    reply.metadata
}
fn denied(service: &AgentService, input: Value, code: &str) {
    let reply = service.execute("dataset", input);
    assert!(reply.is_error, "{}", reply.metadata);
    assert_eq!(reply.metadata["code"], code);
}
fn files(root: &Path) -> BTreeSet<PathBuf> {
    let mut result = BTreeSet::new();
    for item in fs::read_dir(root).unwrap() {
        let path = item.unwrap().path();
        if path.is_dir() {
            result.extend(files(&path));
        } else {
            result.insert(path);
        }
    }
    result
}

#[test]
fn dataset_schema_fence_uses_current_catalog_version_and_rejects_future_changes() {
    let (mut f, root, item) = with_member();
    let writer = host(&f, &root, true);
    let created = ok(
        &writer,
        json!({"action":"create","metadata":{"name":"dataset before schema change"}}),
    );
    let id = created["dataset_id"].as_i64().unwrap();
    let edit = || Command::Members {
        dataset_id: id,
        expected_revision: 1,
        add: vec![item.id],
        remove: Vec::new(),
    };
    let version: i64 = f
        .repo
        .connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, crate::catalog::SCHEMA_VERSION);
    let path = f.directory.path().join("catalog.sqlite3");
    let later = Connection::open(path).unwrap();
    later
        .pragma_update(None, "user_version", version + 1)
        .unwrap();
    assert!(matches!(
        f.repo.dataset(&root, edit()),
        Err(IngestError::Feedback {
            code: "dataset_schema_mismatch",
            ..
        })
    ));
    later.pragma_update(None, "user_version", version).unwrap();
    assert_eq!(f.repo.dataset(&root, edit()).unwrap()["changed_count"], 1);
}

#[test]
fn one_original_in_a_hundred_sets_survives_copy_removal_and_delete() {
    let (mut f, root, item) = with_member();
    let originals = files(&root);
    let raw = item.path.with_extension("raw_tags.txt");
    let tag_bytes = fs::read(&raw).unwrap();
    let image = fs::read(&item.path).unwrap();
    let writer = host(&f, &root, true);
    let reader = host(&f, &root, false);
    let created = ok(
        &writer,
        json!({"action":"create","metadata":{"name":"角色","description":"角色训练","trigger_word":"first"}}),
    );
    let id = &created["dataset_id"];
    ok(
        &writer,
        json!({"action":"members","dataset_id":id,"expected_revision":1,"add":[item.id]}),
    );
    ok(
        &writer,
        json!({"action":"cover","dataset_id":id,"expected_revision":2,"media_id":item.id}),
    );
    let mut ids = Vec::new();
    for n in 1..100 {
        let copy = ok(
            &writer,
            json!({"action":"copy","dataset_id":id,"expected_revision":3,"name":format!("用途{n}")}),
        );
        assert_eq!(copy["changed_count"], 1);
        ids.push(copy["dataset_id"].as_i64().unwrap());
    }
    let mut cursor = 0;
    let mut count = 0;
    loop {
        let page = ok(&reader, json!({"action":"list","after_id":cursor}));
        for dataset in page["datasets"].as_array().unwrap() {
            assert_eq!(dataset["member_count"], 1);
            assert_eq!(dataset["cover_media_id"], item.id);
            count += 1;
        }
        let Some(next) = page["next_after_id"].as_i64() else {
            break;
        };
        assert!(next > cursor);
        cursor = next;
    }
    assert_eq!(count, 100);
    assert_eq!(files(&root), originals);
    assert_eq!(f.repo.list_media().unwrap().len(), 1);
    assert!(f
        .repo
        .delete_media(&BTreeSet::from([item.id]), None, "synthetic")
        .is_err());
    ok(
        &writer,
        json!({"action":"update","dataset_id":id,"expected_revision":3,"metadata":{"name":"修订","trigger_word":"second"}}),
    );
    ok(
        &writer,
        json!({"action":"members","dataset_id":id,"expected_revision":4,"remove":[item.id]}),
    );
    let empty = ok(&reader, json!({"action":"get","dataset_id":id}));
    assert!(empty["dataset"]["cover_media_id"].is_null());
    assert_eq!(empty["dataset"]["metadata"]["description"], "角色训练");
    assert_eq!(empty["dataset"]["metadata"]["trigger_word"], "second");
    assert_eq!(empty["dataset"]["member_count"], 0);
    let reopened = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
    assert_eq!(reopened.list_media().unwrap().len(), 1);
    let copy = ok(&reader, json!({"action":"get","dataset_id":ids[0]}));
    assert_eq!(copy["dataset"]["metadata"]["trigger_word"], "first");
    assert_eq!(copy["dataset"]["cover_media_id"], item.id);
    assert_eq!(copy["media_ids"], json!([item.id]));
    for copy_id in ids {
        assert_eq!(
            ok(
                &writer,
                json!({"action":"delete","dataset_id":copy_id,"expected_revision":1})
            )["changed_count"],
            1
        );
    }
    assert_eq!(
        ok(&reader, json!({"action":"list"}))["datasets"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(f.repo.list_media().unwrap().len(), 1);
    assert_eq!(files(&root), originals);
    assert_eq!(fs::read(&item.path).unwrap(), image);
    assert_eq!(fs::read(raw).unwrap(), tag_bytes);
}

#[test]
fn readonly_and_failed_changes_leave_no_ddl_or_event_and_preserve_revision() {
    let (f, root, item) = with_member();
    let reader = host(&f, &root, false);
    let writer = host(&f, &root, true);
    let create = json!({"action":"create","metadata":{"name":"A"}});
    denied(&reader, create.clone(), "read_only");
    denied(
        &writer,
        json!({"action":"create","metadata":{"name":" "}}),
        "invalid_arguments",
    );
    assert_eq!(ok(&reader, json!({"action":"list"}))["datasets"], json!([]));
    assert!(!initialized(&f.repo.connection, false).unwrap());
    let id = ok(&writer, create.clone())["dataset_id"].clone();
    denied(&writer, create, "dataset_name_taken");
    let patch =
        |add: Value| json!({"action":"members","dataset_id":id,"expected_revision":1,"add":add});
    denied(
        &writer,
        patch(json!([item.id, item.id + 42])),
        "media_unavailable",
    );
    denied(
        &writer,
        patch(json!([item.id, item.id])),
        "invalid_arguments",
    );
    denied(
        &writer,
        json!({"action":"cover","dataset_id":id,"expected_revision":1,"media_id":item.id}),
        "not_a_member",
    );
    let other = f.directory.path().join("other");
    fs::create_dir(&other).unwrap();
    denied(
        &host(&f, &other, true),
        patch(json!([item.id])),
        "media_unavailable",
    );
    let state = ok(&reader, json!({"action":"get","dataset_id":id}));
    assert_eq!(state["media_ids"], json!([]));
    assert_eq!(state["seq"], 1);
    let accepted = patch(json!([item.id]));
    let change = ok(&writer, accepted.clone());
    assert_eq!(change["revision"], 2);
    denied(&writer, accepted, "dataset_conflict");
    let same = ok(
        &writer,
        json!({"action":"members","dataset_id":id,"expected_revision":2,"add":[item.id]}),
    );
    assert_eq!(same["changed"], false);
    denied(
        &reader,
        json!({"action":"get","dataset_id":id,"after_media_id":item.id,"expected_revision":1}),
        "dataset_conflict",
    );
    denied(
        &reader,
        json!({"action":"get","dataset_id":id,"after_media_id":item.id}),
        "invalid_arguments",
    );
    let feed = ok(&reader, json!({"action":"changes","after_seq":1}));
    assert_eq!(
        feed["changes"],
        json!([{"seq":2,"dataset_id":id,"revision":2,"action":"members","changed_count":1}])
    );
    assert!(!feed.to_string().contains(root.to_str().unwrap()));
}
#[test]
fn concurrent_writers_do_not_overwrite_and_stale_delete_is_denied() {
    let (f, root, _) = with_member();
    let service = host(&f, &root, true);
    let id = ok(&service, json!({"action":"create","metadata":{"name":"A"}}))["dataset_id"]
        .as_i64()
        .unwrap();
    let start = Arc::new(Barrier::new(2));
    let handles=["B","C"].map(|name|{
        let service=service.clone();
        let start=start.clone();
        std::thread::spawn(move||{
            start.wait();
            service.execute("dataset",json!({"action":"update","dataset_id":id,"expected_revision":1,"metadata":{"name":name}}))
        })
    });
    let replies = handles.map(|h| h.join().unwrap());
    assert_eq!(replies.iter().filter(|r| !r.is_error).count(), 1);
    assert_eq!(
        replies.iter().find(|r| r.is_error).unwrap().metadata["code"],
        "dataset_conflict"
    );
    denied(
        &service,
        json!({"action":"delete","dataset_id":id,"expected_revision":1}),
        "dataset_conflict",
    );
    assert_eq!(
        ok(&service, json!({"action":"get","dataset_id":id}))["seq"],
        2
    );
}
#[test]
fn a_pending_legacy_deletion_fences_membership_even_on_a_preexisting_connection() {
    let (f, root, item) = with_member();
    let writer = host(&f, &root, true);
    let id = ok(&writer, json!({"action":"create","metadata":{"name":"A"}}))["dataset_id"].clone();
    let tx = f.repo.connection.unchecked_transaction().unwrap();
    tx.execute(
        "INSERT OR REPLACE INTO deletion_journal VALUES(?1,?2)",
        params![item.id, serde_json::to_string(&item).unwrap()],
    )
    .unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let handle = {
        let start = barrier.clone();
        let writer = writer.clone();
        std::thread::spawn(move || {
            start.wait();
            writer.execute(
                "dataset",
                json!({"action":"members","dataset_id":id,"expected_revision":1,"add":[item.id]}),
            )
        })
    };
    barrier.wait();
    tx.commit().unwrap();
    let result = handle.join().unwrap();
    assert_eq!(result.metadata["code"], "media_unavailable");
    assert_eq!(ok(&writer, json!({"action":"list"}))["seq"], 1);
    assert!(item.path.is_file());
}
#[test]
fn bounded_change_feed_requires_refresh_after_eviction_and_rejects_partial_extension() {
    let mut catalog = SqliteCatalog::in_memory().unwrap();
    let root = Path::new(".");
    for i in 0..520 {
        let cmd = Command::Create {
            metadata: Metadata {
                name: i.to_string(),
                description: String::new(),
                trigger_word: String::new(),
            },
        };
        catalog.dataset(root, cmd).unwrap();
    }
    let gap = catalog
        .dataset(root, Command::Changes { after_seq: 7 })
        .unwrap();
    assert_eq!(gap["refresh_required"], true);
    assert_eq!(gap["changes"], json!([]));
    let page = catalog
        .dataset(root, Command::Changes { after_seq: 8 })
        .unwrap();
    assert_eq!(page["refresh_required"], false);
    assert_eq!(page["changes"].as_array().unwrap().len(), 64);
    assert_eq!(page["next_after_seq"], 72);
    assert_eq!(page["head_seq"], 520);
    catalog
        .connection
        .execute_batch("DROP TRIGGER virtual_dataset_protect")
        .unwrap();
    assert_eq!(
        catalog.dataset(root, Command::List { after_id: 0 }),
        Err(incompatible())
    );
}

mod member_text;
