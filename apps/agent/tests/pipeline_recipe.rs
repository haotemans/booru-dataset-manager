//! Offline process-boundary test. A queued download is never advanced here.
use serde_json::{json, Value};
use std::{fs, process::Command};

#[test]
fn portable_recipe_previews_without_writes_and_reopens_with_the_original_job() {
    let root = tempfile::tempdir().unwrap();
    let db = root.path().join("catalog.db");
    let library = root.path().join("library");
    fs::create_dir(&library).unwrap();
    let run = |op: &str, writable: bool, input: Option<Value>, ok: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bdm"));
        cmd.arg(op)
            .arg("--catalog")
            .arg(&db)
            .arg("--project-root")
            .arg(root.path())
            .arg("--library-root")
            .arg(&library);
        if writable {
            cmd.arg("--allow-writes");
        }
        if let Some(input) = input {
            let path = root.path().join("request.json");
            fs::write(&path, input.to_string()).unwrap();
            cmd.arg("--input").arg(path);
        }
        let result = cmd.output().unwrap();
        assert_eq!(
            result.status.success(),
            ok,
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        serde_json::from_slice::<Value>(&result.stdout).unwrap()
    };
    run("init", true, None, true);
    let before = fs::read(&db).unwrap();
    let default = run(
        "pipeline",
        false,
        Some(json!({"action":"preview_recipe"})),
        true,
    );
    assert_eq!(
        default["recipe"],
        json!({"version":1,"minimum_short_side":800,"illustration_minimum":7.0})
    );
    let custom = json!({"version":1,"minimum_short_side":1024,"illustration_minimum":8.5});
    let preview = |r: Value, ok| {
        run(
            "pipeline",
            false,
            Some(json!({"action":"preview_recipe","recipe":r})),
            ok,
        )
    };
    assert_eq!(preview(custom.clone(), true)["recipe"], custom);
    for (k, v) in [
        ("version", json!(2)),
        ("minimum_short_side", json!(0)),
        ("illustration_minimum", json!(11)),
        ("allow_google_upload", json!(true)),
        ("max_uploads", json!(30)),
        ("query", json!("other")),
    ] {
        let mut bad = custom.clone();
        bad[k] = v;
        preview(bad, false);
    }
    assert_eq!(fs::read(&db).unwrap(), before);
    let submit = json!({"action":"submit","query":"offline_fixture","request_id":"fixture-1","recipe":custom});
    run("pipeline", false, Some(submit.clone()), false);
    let enqueued = run("pipeline", true, Some(submit.clone()), true);
    let id = enqueued["download_id"].as_i64().unwrap();
    assert_eq!(enqueued["recipe"], custom);
    assert_eq!(enqueued["uploads_remaining"], 0);
    // Old clients can retry the identical effective settings under the same receipt.
    let legacy = json!({"action":"submit","query":"offline_fixture","request_id":"fixture-1","minimum_short_side":1024,"illustration_minimum":8.5});
    assert_eq!(run("pipeline", true, Some(legacy), true)["download_id"], id);
    let mut ambiguous = submit.clone();
    ambiguous["minimum_short_side"] = json!(1024);
    run("pipeline", true, Some(ambiguous), false);
    let mut changed = submit;
    changed["recipe"]["minimum_short_side"] = json!(512);
    run("pipeline", true, Some(changed.clone()), false);
    changed["request_id"] = json!("fixture-2");
    let other = run("pipeline", true, Some(changed), true);
    assert_ne!(other["download_id"], id);
    let reopened = run(
        "pipeline",
        false,
        Some(json!({"action":"status","download_id":id})),
        true,
    );
    assert_eq!(reopened["recipe"], custom);
    assert_eq!(reopened["stage"], "download");
    assert_eq!(reopened["uploads"], 0);
    assert_eq!(fs::read_dir(library).unwrap().count(), 0);
}
