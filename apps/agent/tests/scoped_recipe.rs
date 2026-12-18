use bdm_infrastructure::{agent::AgentService, catalog::SqliteCatalog};
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn scoped_cli_rejects_invalid_and_stale_requests_without_replaying_pending_original() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let db = root.join("catalog.sqlite3");
    let library = root.join("library");
    let output = root.join("output");
    fs::create_dir(&library).unwrap();
    fs::create_dir(&output).unwrap();
    let mut repo = SqliteCatalog::open(&db).unwrap();
    let host = AgentService::open(&db, root, &library, true).unwrap();
    let import = root.join("synthetic.jpg");
    image::RgbImage::from_pixel(800, 800, image::Rgb([10, 100, 200]))
        .save(&import)
        .unwrap();
    let read = |op, input| {
        let reply = host.execute(op, input);
        assert!(!reply.is_error, "{op}: {}", reply.metadata);
        reply.metadata
    };
    let added = read(
        "import_local",
        json!({
           "paths":[import],"collection":"scope-test","minimum_short_side":1,
           "reason":"fixture","model":"offline"
        }),
    );
    let id = added["items"][0]["id"].as_i64().unwrap();
    let media = repo.media_by_id(id).unwrap().unwrap();
    repo.set_media_keep(id, true).unwrap();
    repo.write_artifact(&media, "tags", "water, cloud", "fixture", "complete")
        .unwrap();
    repo.review_artifact(id, "tags").unwrap();
    let dataset = read(
        "dataset",
        json!({"action":"create","metadata":{"name":"Test safe startup"}}),
    )["dataset_id"]
        .as_i64()
        .unwrap();
    read(
        "dataset",
        json!({"action":"members","dataset_id":dataset,"expected_revision":1,"add":[id]}),
    );
    let mut request = json!({
        "action":"inspect","dataset":{"id":dataset,"expected_revision":2},"output":output,
        "recipe":{"schema":"bdm-dataset-recipe-v1","name":"Guarded","version":1,
        "seed":42,"validation_basis_points":0,"caption_basis_points":{"tags_only":10000}}
    });
    let invoke = |body: &Value| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_bdm"))
            .arg("gallery_recipe")
            .arg("--catalog")
            .arg(&db)
            .arg("--project-root")
            .arg(root)
            .arg("--library-root")
            .arg(&library)
            .args(["--allow-writes", "--input", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "{body}").unwrap();
        child.wait_with_output().unwrap()
    };
    let preview = invoke(&request);
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let preview: Value = serde_json::from_slice(&preview.stdout).unwrap();
    request["action"] = json!("export");
    request["expected_selection_sha256"] = preview["selection_sha256"].clone();
    request["dataset"]["expected_revision"] = json!(1); // stale
    let replacement = root.join("replacement.jpg");
    image::RgbImage::from_pixel(800, 800, image::Rgb([50, 90, 100]))
        .save(&replacement)
        .unwrap();
    fs::remove_file(&media.thumbnail).unwrap();
    fs::create_dir(&media.thumbnail).unwrap();
    // Real interruption after image promotion but before the thumbnail and receipt.
    assert!(repo
        .overwrite_media_from_file(id, &media.sha256, &replacement, 1, false)
        .is_err());
    fs::remove_dir(&media.thumbnail).unwrap();
    drop(repo);
    assert!(SqliteCatalog::connect_existing(&db, true).is_err());
    let on_disk = fs::read(&media.path).unwrap();
    let catalog = fs::read(&db).unwrap();
    assert!(!invoke(&request).status.success());
    let mcp = host.execute("gallery_recipe", request.clone());
    assert!(mcp.is_error && mcp.metadata["code"] != "dataset_conflict"); // connect before any data read
    request["dataset"] = Value::Null; // present invalid option must not use legacy writable boot
    assert!(!invoke(&request).status.success());
    assert!(!media.thumbnail.exists());
    assert_eq!(fs::read(&db).unwrap(), catalog);
    assert_eq!(fs::read(&media.path).unwrap(), on_disk);
    assert!(output.read_dir().unwrap().next().is_none());
    assert!(SqliteCatalog::connect_existing(&db, true).is_err());
}
