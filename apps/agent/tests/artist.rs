//! Drive the shipping executable and persisted v7 catalog, not a fake service.
use serde_json::{json, Value};
use std::{fs, process::Command};

#[test]
fn artist_cli_requires_host_permission_and_fences_stale_writes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let library = root.join("library");
    fs::create_dir(&library).unwrap();
    let run = |op: &str, input: Value, writes: bool, ok: bool| {
        let request = root.join("request.json");
        fs::write(&request, input.to_string()).unwrap();
        let mut p = Command::new(env!("CARGO_BIN_EXE_bdm"));
        p.arg(op)
            .arg("--catalog")
            .arg(root.join("db.sqlite3"))
            .arg("--project-root")
            .arg(root)
            .arg("--library-root")
            .arg(&library)
            .arg("--input")
            .arg(request);
        if writes {
            p.arg("--allow-writes");
        }
        let output = p.output().unwrap();
        let v: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.success(), ok, "{v}");
        v
    };
    run("init", json!({}), true, true);
    for op in ["artist", "artist_edit"] {
        let schema = run("describe", json!({"operation":op}), false, true);
        assert!(schema["input_schema"]["oneOf"].is_array());
    }
    let account = json!({"pixiv_uid":"123"});
    let create = json!({"action":"create","display_name":"手动登记","account":account});
    assert_eq!(
        run("artist_edit", create.clone(), false, false)["code"],
        "read_only"
    );
    let id = run("artist_edit", create, true, true)["artist_id"].clone();
    let set = json!({"action":"bind","artist_id":id,"expected_revision":1,"account":{"gelbooru_tag_id":"123"}});
    run("artist_edit", set.clone(), true, true);
    assert_eq!(
        run("artist_edit", set, true, false)["code"],
        "artist_conflict"
    );
    let bad = json!({"action":"unbind","artist_id":id,"expected_revision":2,"account":account,"approved":true});
    assert_eq!(
        run("artist_edit", bad, true, false)["code"],
        "invalid_arguments"
    );
    let state = run(
        "artist",
        json!({"action":"get","artist_id":id}),
        false,
        true,
    );
    assert_eq!(state["display_name"], "手动登记");
    assert_eq!(state["revision"], 2);
    assert_eq!(state["bindings"].as_array().unwrap().len(), 2);
    assert_eq!(fs::read_dir(&library).unwrap().count(), 0);
}
