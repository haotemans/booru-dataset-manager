use super::*;

fn attach(service: &AgentService, media: i64, name: &str) -> i64 {
    let id = ok(service, json!({"action":"create","metadata":{"name":name}}))["dataset_id"]
        .as_i64()
        .unwrap();
    ok(
        service,
        json!({"action":"members","dataset_id":id,"expected_revision":1,"add":[media]}),
    );
    id
}
fn get(id: i64, media: i64, kind: &str) -> Value {
    json!({"action":"member_text","dataset_id":id,"media_id":media,"kind":kind})
}
fn update(view: &Value, text: Value) -> Value {
    json!({"action":"set_member_text","dataset_id":view["dataset_id"],"media_id":view["media_id"],
        "kind":view["kind"],"text":text,"expected_revision":view["revision"],
        "expected_text_revision":view["text_revision"]})
}

#[test]
fn four_datasets_independent_tags_and_caption_never_write_global_artifacts_or_sidecars() {
    let (mut f, root, media) = with_member();
    f.repo
        .write_artifact(&media, "caption", "A blue square.", "manual", "complete")
        .unwrap();
    // Simulate a newer manual edit outside BDM. The overlay is DB-only.
    fs::write(media.path.with_extension("txt"), "手工编辑，不能覆盖").unwrap();
    let before: Vec<_> = files(&root)
        .into_iter()
        .map(|p| (p.clone(), fs::read(p).unwrap()))
        .collect();
    let global = serde_json::to_value(f.repo.list_artifacts().unwrap()).unwrap();
    let writer = host(&f, &root, true);
    let names = ["角色", "画风", "概念", "基础"];
    let mut results = vec![];
    for name in names {
        let id = attach(&writer, media.id, name);
        let tags = get(id, media.id, "tags");
        let old = ok(&writer, tags.clone());
        assert_eq!(old["mode"], "inherit");
        assert_eq!(old["effective_text"], old["global"]["content"]);
        let text = format!("{name}, solo");
        ok(
            &writer,
            update(&old, json!({"mode":"custom","content":text})),
        );
        let caption = get(id, media.id, "caption");
        let source = ok(&writer, caption.clone());
        assert_eq!(source["effective_text"], "A blue square.");
        let content = format!("  {name}\n逐图说明  ");
        ok(
            &writer,
            update(&source, json!({"mode":"custom","content":content})),
        );
        results.push((tags, caption, text, content));
    }
    drop(writer);
    let reader = host(&f, &root, false);
    for (tags, caption, text, content) in results {
        let current = ok(&reader, tags);
        assert_eq!(current["effective_text"], text);
        assert_eq!(current["mode"], "custom");
        assert_eq!(ok(&reader, caption)["effective_text"], content);
    }
    let events = ok(&reader, json!({"action":"changes","after_seq":0}));
    assert_eq!(events["head_seq"], 16);
    assert!(!events.to_string().contains("逐图说明"));
    assert_eq!(
        serde_json::to_value(f.repo.list_artifacts().unwrap()).unwrap(),
        global
    );
    assert_eq!(files(&root).len(), before.len());
    for (path, bytes) in before {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
}

#[test]
fn blank_survives_global_changes_and_explicit_reset_follows_current_global_text() {
    let (mut f, root, media) = with_member();
    let writer = host(&f, &root, true);
    let id = attach(&writer, media.id, "角色");
    let read = get(id, media.id, "caption");
    let missing = ok(&writer, read.clone());
    assert!(missing["effective_text"].is_null());
    assert!(missing["global"].is_null());
    assert_eq!(missing["mode"], "inherit");
    let inherit = json!({"mode":"inherit"});
    assert_eq!(
        ok(&writer, update(&missing, inherit.clone()))["changed"],
        false
    );
    assert!(!text::installed(&f.repo.connection).unwrap());
    let blank = json!({"mode":"blank"});
    ok(&writer, update(&missing, blank.clone()));
    let old = ok(&writer, read.clone());
    assert_eq!(old["mode"], "blank");
    assert_eq!(old["effective_text"], "");
    let repeat = ok(&writer, update(&old, blank));
    assert_eq!(repeat["changed"], false);
    assert_eq!(repeat["seq"], 3);
    f.repo
        .write_artifact(
            &media,
            "caption",
            "A new global caption.",
            "manual",
            "complete",
        )
        .unwrap();
    denied(
        &writer,
        update(&old, inherit.clone()),
        "dataset_text_conflict",
    );
    let changed = ok(&writer, read.clone());
    assert_eq!(changed["revision"], old["revision"]);
    assert_eq!(changed["effective_text"], "");
    assert_eq!(changed["global"]["content"], "A new global caption.");
    assert_eq!(changed["source_changed"], true);
    f.repo.review_artifact(media.id, "caption").unwrap();
    denied(
        &writer,
        update(&changed, inherit.clone()),
        "dataset_text_conflict",
    );
    let latest = ok(&writer, read.clone());
    assert_eq!(latest["global"]["reviewed"], true);
    ok(&writer, update(&latest, inherit));
    let reset = ok(&writer, read);
    assert_eq!(reset["mode"], "inherit");
    assert_eq!(reset["effective_text"], "A new global caption.");
    assert_eq!(reset["source_changed"], false);
}

#[test]
fn reset_is_field_scoped_removal_is_fenced_and_copies_only_share_references() {
    let (f, root, media) = with_member();
    let writer = host(&f, &root, true);
    let id = attach(&writer, media.id, "原集合");
    let tags = get(id, media.id, "tags");
    let caption = get(id, media.id, "caption");
    let new = json!({"mode":"custom","content":"不应丢失"});
    for field in [&tags, &caption] {
        ok(&writer, update(&ok(&writer, field.clone()), new.clone()));
    }
    let copy = ok(
        &writer,
        json!({"action":"copy","dataset_id":id,"expected_revision":4,"name":"副本"}),
    )["dataset_id"]
        .as_i64()
        .unwrap();
    assert_eq!(ok(&writer, get(copy, media.id, "tags"))["mode"], "inherit");
    let remove = |revision| json!({"action":"members","dataset_id":id,"expected_revision":revision,"remove":[media.id]});
    denied(&writer, remove(4), "dataset_text_in_use");
    denied(
        &writer,
        json!({"action":"delete","dataset_id":id,"expected_revision":4}),
        "dataset_text_in_use",
    );
    // Simulate a v7 writer unaware of the new field, with foreign_keys ON.
    assert!(f
        .repo
        .connection
        .execute(
            "DELETE FROM virtual_dataset_members WHERE dataset_id=?1",
            [id]
        )
        .is_err());
    assert!(f
        .repo
        .connection
        .execute("DELETE FROM virtual_datasets WHERE id=?1", [id])
        .is_err());
    let reset = |read: Value| update(&ok(&writer, read), json!({"mode":"inherit"}));
    ok(&writer, reset(tags));
    denied(&writer, remove(5), "dataset_text_in_use");
    assert_eq!(ok(&writer, caption.clone())["effective_text"], "不应丢失");
    ok(&writer, reset(caption.clone()));
    ok(&writer, remove(6));
    denied(&writer, caption.clone(), "not_a_member");
    ok(
        &writer,
        json!({"action":"delete","dataset_id":id,"expected_revision":7}),
    );
    denied(&writer, caption, "dataset_not_found");
    assert!(media.path.is_file());
    assert_eq!(
        ok(&writer, get(copy, media.id, "caption"))["mode"],
        "inherit"
    );
    assert_eq!(
        f.repo
            .connection
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        7
    );
}

#[test]
fn concurrent_updates_are_atomic_and_cannot_rebind_a_token_or_revive_a_removed_member() {
    let (f, root, media) = with_member();
    let writer = host(&f, &root, true);
    let id = attach(&writer, media.id, "A");
    let other = attach(&writer, media.id, "B");
    let read = get(id, media.id, "tags");
    let view = ok(&writer, read.clone());
    let mut altered = update(&view, json!({"mode":"blank"}));
    altered["dataset_id"] = json!(other);
    denied(&writer, altered, "dataset_text_conflict");
    let mut swapped = update(&view, json!({"mode":"blank"}));
    swapped["kind"] = json!("caption");
    denied(&writer, swapped, "dataset_text_conflict");
    let start = Arc::new(Barrier::new(2));
    let handles = ["人工", "其他任务"].map(|value| {
        let request = update(&view, json!({"mode":"custom","content":value}));
        let start = start.clone();
        let service = writer.clone();
        std::thread::spawn(move || {
            start.wait();
            super::super::update_trace::capture(|| service.execute("dataset", request))
        })
    });
    let replies = handles.map(|h| h.join().unwrap());
    let report = |result: &(
        crate::agent::ServiceReply,
        _,
        super::super::update_trace::Trace,
    )| { format!("{} {}", dataset_update_probe(&result.0, result.1), result.2) };
    assert_eq!(
        replies
            .iter()
            .filter(|(reply, _, _)| !reply.is_error)
            .count(),
        1,
        "writer[0]: {}; writer[1]: {}",
        report(&replies[0]),
        report(&replies[1]),
    );
    let loser = replies.iter().find(|(reply, _, _)| reply.is_error).unwrap();
    assert_eq!(
        loser.0.metadata["code"],
        "dataset_conflict",
        "loser: {}",
        report(loser),
    );
    let state = ok(&writer, read.clone());
    assert_eq!(state["revision"], 3);
    assert_eq!(state["seq"], 5);
    let mut replay = update(&view, json!({"mode":"blank"}));
    replay["expected_revision"] = state["revision"].clone();
    denied(&writer, replay, "dataset_text_conflict");
    ok(&writer, update(&state, json!({"mode":"inherit"})));
    let before_remove = ok(&writer, read.clone());
    ok(
        &writer,
        json!({"action":"members","dataset_id":id,"expected_revision":4,"remove":[media.id]}),
    );
    ok(
        &writer,
        json!({"action":"members","dataset_id":id,"expected_revision":5,"add":[media.id]}),
    );
    denied(
        &writer,
        update(&before_remove, json!({"mode":"blank"})),
        "dataset_conflict",
    );
    let mut late = update(&before_remove, json!({"mode":"blank"}));
    late["expected_revision"] = json!(6);
    denied(&writer, late, "dataset_text_conflict");
    assert_eq!(ok(&writer, read)["mode"], "inherit");
}

#[test]
fn member_trace_reports_exhausted_writer_reservation_without_changing_caption() {
    let (f, root, media) = with_member();
    let writer = host(&f, &root, true);
    let id = attach(&writer, media.id, "A");
    let read = get(id, media.id, "caption");
    let before = ok(&writer, read.clone());
    let request = update(&before, json!({"mode":"custom","content":"never applied"}));
    // RESERVED allows ordinary reads at host open but holds the sole writer.
    f.repo.connection.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (reply, elapsed, trace) =
        super::super::update_trace::capture(|| writer.execute("dataset", request));
    f.repo.connection.execute_batch("ROLLBACK").unwrap();
    let report = format!("{} {trace}", dataset_update_probe(&reply, elapsed));
    eprintln!("{report}");
    assert!(reply.is_error, "{report}");
    assert_eq!(reply.metadata["code"], "tool_failed", "{report}");
    assert_eq!(reply.metadata["error_kind"], "database_busy", "{report}");
    assert!(
        report.contains("phase=transaction_begin sqlite_kind=DatabaseBusy sqlite_extended=5"),
        "{report}"
    );
    assert_eq!(ok(&writer, read), before);
    assert!(!text::installed(&f.repo.connection).unwrap());
}

#[test]
fn invalid_or_interrupted_updates_preserve_previous_state_and_never_install_incompatible_schema() {
    let (f, root, media) = with_member();
    let writer = host(&f, &root, true);
    let reader = host(&f, &root, false);
    let id = attach(&writer, media.id, "A");
    let read = get(id, media.id, "caption");
    let view = ok(&reader, read.clone());
    let write = update(&view, json!({"mode":"blank"}));
    denied(&reader, write.clone(), "read_only");
    denied(&writer, get(id, media.id, "raw_tags"), "invalid_arguments");
    let outside = f.directory.path().join("elsewhere");
    fs::create_dir(&outside).unwrap();
    denied(
        &host(&f, &outside, false),
        read.clone(),
        "media_unavailable",
    );
    denied(
        &host(&f, &outside, true),
        write.clone(),
        "media_unavailable",
    );
    for input in [
        json!({"mode":"custom","content":""}),
        json!({"mode":"custom","content":" \n "}),
        json!({"mode":"custom","content":"abc\0xyz"}),
        json!({"mode":"custom","content":"字".repeat(21846)}),
        json!({"mode":"blank","content":"ambiguous"}),
        json!({"mode":"inherit","content":"ambiguous"}),
        json!({"mode":"custom","content":null}),
        Value::Null,
    ] {
        denied(&writer, update(&view, input), "invalid_arguments");
    }
    assert!(!text::installed(&f.repo.connection).unwrap());
    f.repo.connection.execute_batch(
        "CREATE TRIGGER fail_event BEFORE INSERT ON virtual_dataset_changes BEGIN SELECT RAISE(ABORT,'simulated_error'); END;"
    ).unwrap();
    assert!(writer.execute("dataset", write.clone()).is_error);
    assert!(!text::installed(&f.repo.connection).unwrap());
    assert_eq!(ok(&reader, read.clone()), view);
    f.repo
        .connection
        .execute_batch(
            "DROP TRIGGER fail_event; CREATE TABLE virtual_dataset_text(incompatible INTEGER);",
        )
        .unwrap();
    denied(&reader, read, "dataset_schema_mismatch");
    denied(&writer, write, "dataset_schema_mismatch");
    denied(
        &writer,
        json!({"action":"delete","dataset_id":id,"expected_revision":2}),
        "dataset_schema_mismatch",
    );
}

#[cfg(unix)]
#[test]
fn local_member_caption_rolls_back_when_catalog_identity_changes_before_commit() {
    // The synthetic alias is the selected path. SQLite pins its original file;
    // changing the alias does not touch that file or another actual catalog.
    let (f, root, media) = with_member();
    let id = attach(&host(&f, &root, true), media.id, "最初图库");
    let path = f.directory.path().join("catalog.sqlite3");
    let second = f.directory.path().join("second.sqlite3");
    drop(SqliteCatalog::open(&second).unwrap());
    let alias = f.directory.path().join("selected.sqlite3");
    std::os::unix::fs::symlink(&path, &alias).unwrap();
    let identity = crate::agent::CatalogObserver::file_identity(&alias).unwrap();
    let target = Command::MemberText {
        dataset_id: id,
        media_id: media.id,
        kind: TextKind::Caption,
    };
    let preview =
        SqliteCatalog::dataset_member_text_action(&alias, identity, &root, target.clone()).unwrap();
    let cmd = Command::SetMemberText {
        dataset_id: id,
        media_id: media.id,
        kind: TextKind::Caption,
        expected_revision: preview["revision"].as_i64().unwrap(),
        expected_text_revision: preview["text_revision"].as_str().unwrap().to_owned(),
        text: TextOverride::Custom {
            content: "不得跨图库提交".into(),
        },
    };
    let image = fs::read(&media.path).unwrap();
    let mut pinned = SqliteCatalog::connect_existing_metadata(&alias, false).unwrap();
    let calls = std::cell::Cell::new(0);
    let problem = pinned.dataset_transaction(
        &root,
        cmd,
        || {
            calls.set(calls.get() + 1);
            if calls.get() == 2 {
                let switched = f.directory.path().join("switched.sqlite3");
                std::os::unix::fs::symlink(&second, &switched).unwrap();
                fs::rename(switched, &alias).unwrap();
            }
            member_catalog_fence(&alias, identity)
        },
        true,
    );
    assert_eq!(calls.get(), 2, "test must reach the pre-commit fence");
    assert!(matches!(
        problem,
        Err(IngestError::Feedback {
            code: "catalog_identity_changed",
            ..
        })
    ));
    assert_eq!(pinned.dataset(&root, target).unwrap()["mode"], "inherit");
    assert!(!text::installed(&pinned.connection).unwrap());
    assert_eq!(fs::read(&media.path).unwrap(), image);
    let mut other = SqliteCatalog::connect_existing_metadata(&second, true).unwrap();
    assert_eq!(
        other.dataset(&root, Command::List { after_id: 0 }).unwrap()["datasets"],
        json!([])
    );
}
