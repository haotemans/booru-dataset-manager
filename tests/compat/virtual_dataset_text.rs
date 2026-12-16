// Included in an archived A09 workflow_tests.rs. Old writers must not be
// able to remove a member (or its parent) while new local text exists.
#[test]
fn a09_and_member_text_cli_share_a_v7_catalog_without_losing_text() {
    use serde_json::{json, Value};
    let mut f = fixture();
    let dir = f.directory.path();
    let root = dir.join("library");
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
    let media = f.repo.list_media().unwrap().remove(0);
    let old = |db: &mut SqliteCatalog, input: Value| {
        db.dataset(&root, serde_json::from_value(input).unwrap())
    };
    let cli = |input: Value, write: bool| {
        let path = dir.join("request.json");
        std::fs::write(&path, input.to_string()).unwrap();
        let mut child = std::process::Command::new(std::env::var_os("BDM_V2_CLI").unwrap());
        child
            .arg("dataset")
            .arg("--catalog")
            .arg(dir.join("catalog.sqlite3"))
            .arg("--project-root")
            .arg(dir)
            .arg("--library-root")
            .arg(&root)
            .arg("--input")
            .arg(path);
        if write {
            child.arg("--allow-writes");
        }
        let out = child.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let created = old(
        &mut f.repo,
        json!({"action":"create","metadata":{"name":"旧版"}}),
    )
    .unwrap();
    let id = &created["dataset_id"];
    old(
        &mut f.repo,
        json!({"action":"members","dataset_id":id,"add":[media.id],"expected_revision":1}),
    )
    .unwrap();
    let read = json!({"action":"member_text","dataset_id":id,"media_id":media.id,"kind":"tags"});
    let before = cli(read.clone(), false);
    let set = |view: &Value, text: Value| {
        cli(
            json!({"action":"set_member_text","dataset_id":id,"media_id":media.id,"kind":"tags",
                   "expected_revision":view["revision"],"expected_text_revision":view["text_revision"],
                   "text":text}),
            true,
        )
    };
    let raw_path = media.path.with_extension("raw_tags.txt");
    let raw = std::fs::read(&raw_path).unwrap();
    let custom = set(&before, json!({"mode":"custom","content":"独立提示词"}));
    assert_eq!(custom["revision"], 3);
    let remove = |revision| json!({"action":"members","dataset_id":id,"remove":[media.id],"expected_revision":revision});
    assert!(old(&mut f.repo, remove(3)).is_err());
    assert!(old(
        &mut f.repo,
        json!({"action":"delete","dataset_id":id,"expected_revision":3})
    )
    .is_err());
    let after = cli(read.clone(), false);
    assert_eq!(after["revision"], 3);
    assert_eq!(after["effective_text"], "独立提示词");
    assert_eq!(set(&after, json!({"mode":"inherit"}))["revision"], 4);
    assert_eq!(cli(read, false)["effective_text"], before["effective_text"]);
    assert_eq!(old(&mut f.repo, remove(4)).unwrap()["revision"], 5);
    assert_eq!(std::fs::read(raw_path).unwrap(), raw);
    assert!(media.path.is_file());
}
