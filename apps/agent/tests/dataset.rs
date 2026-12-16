use serde_json::{json, Value};
use std::{fs, process::Command};

#[test]
fn virtual_dataset_cli_persists_and_fences_across_processes() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let library = dir.join("library");
    fs::create_dir(&library).unwrap();
    let run = |operation: &str, input: Value, writes: bool, success: bool| {
        let request = dir.join("input.json");
        fs::write(&request, input.to_string()).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_bdm"));
        command
            .arg(operation)
            .arg("--catalog")
            .arg(dir.join("catalog.sqlite3"))
            .arg("--project-root")
            .arg(dir)
            .arg("--library-root")
            .arg(&library)
            .arg("--input")
            .arg(request);
        if writes {
            command.arg("--allow-writes");
        }
        let out = command.output().unwrap();
        let reply = serde_json::from_slice::<Value>(&out.stdout).unwrap();
        assert_eq!(out.status.success(), success, "{reply}");
        reply
    };
    run("init", json!({}), true, true);
    let schema = run("describe", json!({"operation":"dataset"}), false, true);
    assert!(schema["input_schema"]["oneOf"].is_array());
    let create = json!({"action":"create","metadata":{"name":"角色","trigger_word":"manual"}});
    assert_eq!(
        run("dataset", create.clone(), false, false)["code"],
        "read_only"
    );
    let id = run("dataset", create, true, true)["dataset_id"]
        .as_i64()
        .unwrap();
    run(
        "dataset",
        json!({"action":"update","dataset_id":id,"expected_revision":1,"metadata":{"description":"更新说明"}}),
        true,
        true,
    );
    let remove = json!({"action":"delete","dataset_id":id,"expected_revision":1});
    assert_eq!(
        run("dataset", remove, true, false)["code"],
        "dataset_conflict"
    );
    let state = run(
        "dataset",
        json!({"action":"get","dataset_id":id}),
        false,
        true,
    );
    assert_eq!(state["dataset"]["metadata"]["description"], "更新说明");
    assert_eq!(state["dataset"]["metadata"]["trigger_word"], "manual");
    assert_eq!(state["dataset"]["revision"], 2);
}
