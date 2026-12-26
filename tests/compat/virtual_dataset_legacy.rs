// Test-only include for an archived v7 workflow_tests.rs. No new catalog code
// is linked into the legacy process. The external CLI is the V2 candidate.
#[test]
fn virtual_dataset_v7_legacy_reader_and_deletion_gate() {
    use serde_json::json;
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let db = f.directory.path().join("catalog.sqlite3");
    let cancel = AtomicBool::new(false);
    f.repo
        .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let first = f.repo.list_media().unwrap().remove(0);
    let mut post = f.post.clone();
    post.id += 1;
    let mut image = image::load_from_memory(&f.provider.bytes)
        .unwrap()
        .to_rgb8();
    image.put_pixel(0, 0, image::Rgb([255, 255, 255]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    f.provider.bytes = bytes.into_inner();
    post.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
    post.file_size = f.provider.bytes.len() as u64;
    f.repo
        .import(&post, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let second = f
        .repo
        .list_media()
        .unwrap()
        .into_iter()
        .find(|m| m.id != first.id)
        .unwrap();
    let pair = bdm_domain::dedup::DuplicateCandidate {
        first: first.id,
        second: second.id,
        phash_distance: Some(1),
        cosine: Some(0.999),
        category: None,
        model_version: Some("synthetic".into()),
        state: "pending".into(),
    };
    f.repo.save_candidate(&pair).unwrap();
    let cli = |input: serde_json::Value| {
        let fixture = f.directory.path().join("command.json");
        std::fs::write(&fixture, input.to_string()).unwrap();
        let o = std::process::Command::new(std::env::var_os("BDM_V2_CLI").unwrap())
            .arg("dataset")
            .arg("--catalog")
            .arg(&db)
            .arg("--project-root")
            .arg(f.directory.path())
            .arg("--library-root")
            .arg(&root)
            .arg("--allow-writes")
            .arg("--input")
            .arg(fixture)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap()
    };
    let before = std::fs::read(&first.path).unwrap();
    let raw = first.path.with_extension("raw_tags.txt");
    let raw_before = std::fs::read(&raw).unwrap();
    let created = cli(json!({"action":"create","metadata":{"name":"旧版本保护"}}));
    let id = &created["dataset_id"];
    let added =
        cli(json!({"action":"members","dataset_id":id,"expected_revision":1,"add":[first.id]}));
    assert_eq!(added["changed_count"], 1);
    // A connection that predates schema installation must still run the gate.
    assert!(f
        .repo
        .delete_media(&BTreeSet::from([first.id]), None, "synthetic")
        .is_err());
    assert!(f
        .repo
        .resolve_candidate(
            &pair,
            &[first.sha256.clone(), second.sha256.clone()],
            Some(second.id)
        )
        .is_err());
    // Same helper as automated duplicate processing, including source transfer.
    let lock = f.repo.media_lock.clone();
    let guard = lock.lock().unwrap();
    assert!(f
        .repo
        .delete_media_locked(&BTreeSet::from([first.id]), Some(second.id), "synthetic")
        .is_err());
    drop(guard);
    f.repo.recover_deletions().unwrap();
    assert_eq!(
        f.repo
            .connection
            .query_row("SELECT count(*) FROM deletion_journal", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        f.repo
            .connection
            .query_row(
                "SELECT count(*) FROM media_sources WHERE media_id=?1",
                [first.id],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    assert_eq!(std::fs::read(&first.path).unwrap(), before);
    assert_eq!(std::fs::read(raw).unwrap(), raw_before);
    let full = SqliteCatalog::open(&db).unwrap();
    assert_eq!(
        full.connection
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        7
    );
    assert_eq!(
        full.connection
            .query_row("SELECT count(*) FROM schema_migrations", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        7
    );
    let reader = SqliteCatalog::connect_existing(&db, true).unwrap();
    assert_eq!(reader.list_media().unwrap().len(), 2);
    assert_eq!(
        cli(json!({"action":"get","dataset_id":id}))["media_ids"],
        json!([first.id])
    );
    // An unrelated user-confirmed delete on the same open legacy connection
    // must still succeed. Neither the protected media nor its set may change.
    f.repo
        .delete_media(&BTreeSet::from([second.id]), None, "synthetic unreferenced")
        .unwrap();
    assert!(!second.path.exists());
    assert_eq!(std::fs::read(&first.path).unwrap(), before);
    assert_eq!(reader.list_media().unwrap().len(), 1);
    let state = cli(json!({"action":"get","dataset_id":id}));
    assert_eq!(state["media_ids"], json!([first.id]));
    assert_eq!(state["dataset"]["revision"], 2);
}
