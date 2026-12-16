use serde_json::{json, Value};
use std::{fs, process::Command};

#[test]
fn recycle_schema_read_only_list_and_no_purge() {
    let exe = env!("CARGO_BIN_EXE_bdm");
    let schema = Command::new(exe)
        .args(["schema", "recycle"])
        .output()
        .unwrap();
    assert!(schema.status.success());
    let schema: Value = serde_json::from_slice(&schema.stdout).unwrap();
    assert_eq!(schema["input_schema"]["oneOf"].as_array().unwrap().len(), 3);
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let library = dir.join("library");
    fs::create_dir(&library).unwrap();
    let run = |operation: &str, input: Value, writes: bool, success: bool| {
        let request = dir.join("request.json");
        fs::write(&request, input.to_string()).unwrap();
        let mut command = Command::new(exe);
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
        let output = command.output().unwrap();
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.success(), success, "{reply}");
        reply
    };
    run("init", json!({}), true, true);
    assert_eq!(
        run("recycle", json!({"action":"list"}), false, true)["items"],
        json!([])
    );
    assert_eq!(
        run(
            "recycle",
            json!({"action":"purge","media_ids":[1]}),
            true,
            false
        )["code"],
        "invalid_arguments"
    );
}
